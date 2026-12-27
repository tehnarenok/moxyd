//! `source_memory`: encoded images that are uploaded or read for a variant.

use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::{Error, Result};

/// Permits are counted in `u32`, so bytes would end at 4 GiB.
const UNIT: u64 = 1024;
/// How the memory grows if the size is not known.
const SEGMENT: usize = 256 * 1024;

/// Nobody waits for it: uploads that hold a part and wait for more could never
/// finish.
#[derive(Clone, Debug)]
pub struct Memory {
    semaphore: Arc<Semaphore>,
    units: u32,
}

impl Memory {
    pub fn new(bytes: u64) -> Result<Self> {
        let units = u32::try_from(bytes / UNIT)
            .ok()
            .filter(|&units| units as usize <= Semaphore::MAX_PERMITS)
            .ok_or_else(|| Error::InvalidConfig("`source_memory` is too large".into()))?;
        Ok(Self {
            semaphore: Arc::new(Semaphore::new(units as usize)),
            units,
        })
    }

    /// Whether this many bytes fit if nothing else is there.
    pub fn can_hold(&self, bytes: u64) -> bool {
        bytes.div_ceil(UNIT) <= self.units.into()
    }

    /// `TooLarge` if trying again could never help, otherwise `Busy`.
    fn take(&self, bytes: u64) -> Result<OwnedSemaphorePermit> {
        if !self.can_hold(bytes) {
            return Err(Error::TooLarge);
        }
        let units = u32::try_from(bytes.div_ceil(UNIT)).map_err(|_| Error::TooLarge)?;
        let semaphore = self.semaphore.clone();
        semaphore
            .try_acquire_many_owned(units)
            .map_err(|_| Error::Busy)
    }

    /// A whole segment, or what is left if that is enough for the bytes at hand.
    /// Otherwise an image could fail that `can_hold` allows.
    fn take_segment(&self, needed: usize) -> Result<(OwnedSemaphorePermit, usize)> {
        let unit = UNIT as usize;
        loop {
            let units = self.semaphore.available_permits().min(SEGMENT / unit);
            if units * unit < needed.min(SEGMENT) {
                return Err(Error::Busy);
            }
            // Fails if somebody else was faster. Then there is less to take.
            if let Ok(permit) = self.take((units * unit) as u64) {
                return Ok((permit, units * unit));
            }
        }
    }

    /// Takes all of `size` at once if it is known.
    pub fn buffer(&self, size: Option<u64>) -> Result<Buffer> {
        let size = size.unwrap_or(0);
        let permit = self.take(size)?;
        Ok(Buffer {
            memory: self.clone(),
            segments: vec![Vec::with_capacity(
                usize::try_from(size).map_err(|_| Error::TooLarge)?,
            )],
            permit,
        })
    }

    #[cfg(test)]
    pub fn is_free(&self) -> bool {
        self.semaphore.available_permits() == self.units as usize
    }
}

/// Collects an image. Everything it allocates is covered by the permit.
pub struct Buffer {
    memory: Memory,
    /// Never empty.
    segments: Vec<Vec<u8>>,
    permit: OwnedSemaphorePermit,
}

impl Buffer {
    /// Copies the bytes: they can be a small part of a large buffer, which the
    /// permit would not cover.
    pub fn push(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            let free = self
                .segments
                .last()
                .map_or(0, |last| last.capacity() - last.len());
            if free == 0 {
                let (permit, size) = self.memory.take_segment(bytes.len())?;
                self.permit.merge(permit);
                self.segments.push(Vec::with_capacity(size));
                continue;
            }
            let (now, later) = bytes.split_at(bytes.len().min(free));
            if let Some(last) = self.segments.last_mut() {
                last.extend_from_slice(now);
            }
            bytes = later;
        }
        Ok(())
    }

    /// In one piece. The permit is returned when the last copy is dropped.
    pub fn finish(mut self) -> Bytes {
        self.segments.retain(|segment| !segment.is_empty());
        let data = match self.segments.len() {
            0 => return Bytes::new(),
            1 => self.segments.remove(0),
            _ => {
                // Every segment is freed as soon as it is copied, and the system
                // provides the pages of `data` only when they are written. So
                // the image does not take its size twice.
                let mut data = Vec::with_capacity(self.segments.iter().map(Vec::len).sum());
                for segment in self.segments {
                    data.extend_from_slice(&segment);
                }
                data
            }
        };
        Bytes::from_owner(Held {
            data,
            _permit: self.permit,
        })
    }
}

/// Fields are dropped in this order, so the permit is never released before the
/// memory.
struct Held {
    data: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;

    #[test]
    fn a_known_size_is_taken_at_once() {
        let memory = Memory::new(100 * KIB).unwrap();
        let mut first = memory.buffer(Some(60 * KIB)).unwrap();
        assert!(matches!(memory.buffer(Some(41 * KIB)), Err(Error::Busy)));
        assert!(matches!(
            memory.buffer(Some(101 * KIB)),
            Err(Error::TooLarge)
        ));
        let second = memory.buffer(Some(40 * KIB)).unwrap();
        assert!(matches!(memory.buffer(Some(1)), Err(Error::Busy)));

        first.push(&[1; 60 * 1024]).unwrap();
        let data = first.finish();
        let copy = data.slice(5..6);
        drop((data, second));
        assert!(!memory.is_free());
        assert_eq!(copy[..], [1]);
        drop(copy);
        assert!(memory.is_free());
    }

    #[test]
    fn an_unknown_size_grows() {
        let segment = SEGMENT as u64;
        let memory = Memory::new(3 * segment).unwrap();
        let mut buffer = memory.buffer(None).unwrap();
        let data: Vec<u8> = (0..SEGMENT * 2 + 1).map(|i| (i % 251) as u8).collect();
        for part in data.chunks(1000) {
            buffer.push(part).unwrap();
        }
        assert!(matches!(memory.buffer(Some(1)), Err(Error::Busy)));

        let result = buffer.finish();
        assert_eq!(result, data);
        drop(result);
        assert!(memory.is_free());

        let mut buffer = memory.buffer(None).unwrap();
        let result = buffer.push(&vec![0; SEGMENT * 3 + 1]);
        assert!(matches!(result, Err(Error::Busy)));
        drop(buffer);
        assert!(memory.is_free());
        assert!(memory.buffer(None).unwrap().finish().is_empty());
        assert!(memory.is_free());
    }
}
