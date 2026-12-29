//! One tile of a file that has all tiles of an image.

use std::ops::Range;

use bytes::{Bytes, BytesMut};
use futures::{TryStreamExt, stream::BoxStream};
use moxyd_image::{Tile, TileIndex};
use moxyd_storage::ObjectKey;

use crate::{
    error::{Error, Result},
    generate::Encoded,
    store::Store,
};

/// Has the whole index of up to 16 000 tiles, and often the first tiles.
const START_LEN: u64 = 64 * 1024;
/// How often to start again if the file is replaced in between.
const ATTEMPTS: usize = 3;

/// A tile and its size.
pub type StoredTile = (u64, BoxStream<'static, Result<Bytes>>);

impl Store {
    /// `None` if there is no such file, and `NotFound` if the image has no such
    /// tile. Takes one or two requests, more only for a very large index.
    pub async fn read_tile(&self, key: &ObjectKey, tile: Tile) -> Result<Option<StoredTile>> {
        for _ in 0..ATTEMPTS {
            let file = match self.read(key, ..START_LEN).await {
                Ok(file) => file,
                Err(Error::NotFound) => return Ok(None),
                // Of an empty file. The client has not asked for a range.
                Err(Error::RangeNotSatisfiable { .. }) => {
                    return Err(self.failed(key, "the file with tiles is empty"));
                }
                Err(err) => return Err(err),
            };
            let (size, version) = (file.size, file.version);
            let mut start = BytesMut::new();
            append(&mut start, file.body).await?;

            let damaged = |err: moxyd_image::Error| self.failed(key, err);
            let index_len = TileIndex::len_in(&start, size).map_err(damaged)?;
            let read = start.len() as u64;
            if index_len > read {
                let Some(rest) = self.read_part(key, &version, read..index_len).await? else {
                    continue;
                };
                append(&mut start, rest.body).await?;
            }

            let index = TileIndex::read(&start, size).map_err(damaged)?;
            let range = index.find(tile).ok_or(Error::NotFound)?;
            if let Some(bytes) = slice(&start, &range) {
                let bytes = Bytes::copy_from_slice(bytes);
                return Ok(Some(in_memory(bytes)));
            }
            if let Some(part) = self.read_part(key, &version, range.clone()).await? {
                return Ok(Some((range.end - range.start, part.body)));
            }
        }
        Err(self.failed(key, "the file with tiles is replaced again and again"))
    }
}

impl Encoded {
    /// From a file that was just made. `NotFound` if the image has no such tile.
    pub fn tile(&self, tile: Tile) -> Result<StoredTile> {
        let start = self.copy(0..START_LEN);
        let len = TileIndex::len_in(&start, self.size)?;
        let start = match len > START_LEN {
            true => self.copy(0..len),
            false => start,
        };
        let index = TileIndex::read(&start, self.size)?;
        let range = index.find(tile).ok_or(Error::NotFound)?;
        // A copy, so that a slow client does not keep the memory of all tiles.
        Ok(in_memory(self.copy(range).into()))
    }

    /// Shorter if the file ends earlier.
    fn copy(&self, range: Range<u64>) -> Vec<u8> {
        let mut copy = Vec::new();
        let mut start = 0;
        for chunk in &self.chunks {
            let len = chunk.len() as u64;
            // Within this chunk.
            let from = range.start.saturating_sub(start).min(len);
            let to = range.end.saturating_sub(start).min(len);
            copy.extend_from_slice(&chunk[from as usize..to as usize]);
            start += len;
        }
        copy
    }
}

fn in_memory(bytes: Bytes) -> StoredTile {
    let size = bytes.len() as u64;
    (size, Box::pin(futures::stream::iter([Ok(bytes)])))
}

fn slice<'a>(bytes: &'a [u8], range: &Range<u64>) -> Option<&'a [u8]> {
    bytes.get(usize::try_from(range.start).ok()?..usize::try_from(range.end).ok()?)
}

async fn append(buffer: &mut BytesMut, mut body: BoxStream<'static, Result<Bytes>>) -> Result<()> {
    while let Some(bytes) = body.try_next().await? {
        buffer.extend_from_slice(&bytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_across_chunks() {
        let encoded = Encoded {
            size: 6,
            chunks: [&b"ab"[..], b"", b"cde", b"f"]
                .map(Bytes::from_static)
                .into(),
        };
        for (range, expected) in [
            (0..6, "abcdef"),
            (0..1, "a"),
            (1..3, "bc"),
            (2..5, "cde"),
            (3..4, "d"),
            (4..100, "ef"),
            (6..7, ""),
        ] {
            assert_eq!(
                encoded.copy(range.clone()),
                expected.as_bytes(),
                "{range:?}"
            );
        }
    }
}
