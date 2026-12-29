//! `upload_memory` and `source_memory`: encoded images that are uploaded, and
//! those that are read for a variant.

use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::{Error, Result};

/// Permits are counted in `u32`, so bytes would end at 4 GiB.
const UNIT: u64 = 1024;
/// How the memory grows if the size is not known.
const SEGMENT: usize = 256 * 1024;

/// Whoever holds a part of it never waits for more, otherwise several of them
/// could wait for each other forever.
#[derive(Clone, Debug)]
pub struct Memory {
    /// The setting, for errors and for the log.
    pub name: &'static str,
    semaphore: Arc<Semaphore>,
    units: u32,
}

impl Memory {
    /// `name` is the setting, such as `limits.upload_memory`.
    pub fn new(name: &'static str, bytes: u64) -> Result<Self> {
        let units = u32::try_from(bytes / UNIT)
            .ok()
            .filter(|&units| units as usize <= Semaphore::MAX_PERMITS)
            .ok_or_else(|| Error::InvalidConfig(format!("`{name}` is too large")))?;
        Ok(Self {
            name,
            semaphore: Arc::new(Semaphore::new(units as usize)),
            units,
        })
    }

    /// Whether this many bytes fit if nothing else is there.
    pub fn can_hold(&self, bytes: u64) -> bool {
        bytes.div_ceil(UNIT) <= self.units.into()
    }

    /// Whether two of this size do not fit at the same time.
    pub fn is_large(&self, bytes: u64) -> bool {
        bytes.div_ceil(UNIT) > u64::from(self.units / 2)
    }

    /// `TooLarge` if there can never be enough.
    fn units(&self, bytes: u64) -> Result<u32> {
        if !self.can_hold(bytes) {
            return Err(Error::TooLarge);
        }
        u32::try_from(bytes.div_ceil(UNIT)).map_err(|_| Error::TooLarge)
    }

    /// `TooLarge` if trying again could never help, otherwise `Busy`.
    fn take(&self, bytes: u64) -> Result<OwnedSemaphorePermit> {
        let units = self.units(bytes)?;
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
                return Err(Error::busy(self.name));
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
        let permit = self.take(size).map_err(|err| match err {
            Error::Busy => Error::busy(self.name),
            err => err,
        })?;
        self.buffer_with(permit, size)
    }

    /// Waits until there is enough for all of `size`, first come, first served.
    /// Only for callers that hold nothing of this memory.
    pub async fn wait_for_buffer(&self, size: u64) -> Result<Buffer> {
        let units = self.units(size)?;
        // The semaphore is never closed.
        let permit = self.semaphore.clone().acquire_many_owned(units).await;
        self.buffer_with(permit.map_err(|_| Error::Busy)?, size)
    }

    fn buffer_with(&self, permit: OwnedSemaphorePermit, size: u64) -> Result<Buffer> {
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
        let memory = Memory::new("m", 100 * KIB).unwrap();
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

    #[tokio::test]
    async fn waiting_for_a_known_size() {
        let memory = Memory::new("m", 100 * KIB).unwrap();
        let result = memory.wait_for_buffer(101 * KIB).await;
        assert!(matches!(result, Err(Error::TooLarge)));
        let first = memory.buffer(Some(60 * KIB)).unwrap();
        let wait = memory.wait_for_buffer(41 * KIB);
        let mut wait = std::pin::pin!(wait);
        let short = std::time::Duration::from_millis(20);
        assert!(tokio::time::timeout(short, &mut wait).await.is_err());
        drop(first);
        drop(wait.await.unwrap());
        assert!(memory.is_free());
    }

    #[test]
    fn an_unknown_size_grows() {
        let segment = SEGMENT as u64;
        let memory = Memory::new("m", 3 * segment).unwrap();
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
