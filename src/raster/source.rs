//! A [`TiffSource`] that reads a GeoTIFF over HTTP(S) with range requests,
//! through a block cache.
//!
//! TIFF parsing makes many small reads: the header, each IFD, each tag value
//! that doesn't fit in its entry (tile offsets, GeoKeys, ...). Sent as they
//! come that would be hundreds of requests to open a COG. Here reads are
//! rounded out to fixed-size blocks that are kept, and the first request
//! fetches a generous prefix, so a COG (which keeps its IFDs at the start)
//! opens in one request or a few. Requests block, like
//! [`crate::http_source::HttpSource`]: callers read from their own threads.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use tiff_reader::TiffError;
use tiff_reader::source::TiffSource;

use super::{OpenOptions, RasterError};

pub struct HttpRangeSource {
    url: String,
    agent: ureq::Agent,
    len: u64,
    block_size: u64,
    cache: Mutex<BlockCache>,
}

impl HttpRangeSource {
    /// Fetches the file's first `options.first_read` bytes, which also says
    /// how long it is.
    pub fn open(url: &str, options: &OpenOptions) -> Result<Self, RasterError> {
        let block_size = options.block_size.max(1) as u64;
        let agent = ureq::Agent::new_with_defaults();
        let first_blocks = (options.first_read.max(1) as u64).div_ceil(block_size);
        let (bytes, len) = get_range(&agent, url, 0, first_blocks * block_size, None)?;
        let source = Self {
            url: url.to_owned(),
            agent,
            len,
            block_size,
            cache: Mutex::new(BlockCache::new(
                (options.cache_bytes as u64 / block_size).max(first_blocks) as usize,
            )),
        };
        source.keep(0, &bytes);
        Ok(source)
    }

    /// Stores `bytes`, read from block `first` on, in the cache, and returns
    /// them split into blocks.
    fn keep(&self, first: u64, bytes: &[u8]) -> Vec<Arc<[u8]>> {
        let blocks: Vec<Arc<[u8]>> = bytes
            .chunks(self.block_size as usize)
            .map(Arc::from)
            .collect();
        let mut cache = self.cache.lock().unwrap();
        for (index, block) in (first..).zip(&blocks) {
            cache.insert(index, block.clone());
        }
        blocks
    }

    fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>, RasterError> {
        let end = offset + len as u64;
        if end > self.len {
            return Err(RasterError::PastEnd {
                offset,
                len,
                file_len: self.len,
            });
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let first = offset / self.block_size;
        let last = (end - 1) / self.block_size;
        let mut blocks: Vec<Option<Arc<[u8]>>> = {
            let mut cache = self.cache.lock().unwrap();
            (first..=last).map(|index| cache.get(index)).collect()
        };
        // Fetch each run of missing blocks in one request.
        let mut index = first;
        while index <= last {
            if blocks[(index - first) as usize].is_some() {
                index += 1;
                continue;
            }
            let run_start = index;
            while index <= last && blocks[(index - first) as usize].is_none() {
                index += 1;
            }
            let start = run_start * self.block_size;
            let run_end = (index * self.block_size).min(self.len);
            let (bytes, _) = get_range(
                &self.agent,
                &self.url,
                start,
                run_end - start,
                Some(self.len),
            )?;
            for (at, block) in (run_start..).zip(self.keep(run_start, &bytes)) {
                blocks[(at - first) as usize] = Some(block);
            }
        }
        let mut out = Vec::with_capacity(len);
        for (at, block) in (first..).zip(blocks) {
            let block = block.expect("every block was fetched");
            let block_start = at * self.block_size;
            let from = offset.saturating_sub(block_start) as usize;
            let to = ((end - block_start) as usize).min(block.len());
            out.extend_from_slice(&block[from..to]);
        }
        Ok(out)
    }
}

impl TiffSource for HttpRangeSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, TiffError> {
        self.read(offset, len)
            .map_err(|error| TiffError::Io(io::Error::other(error), self.url.clone()))
    }
}

/// GETs `length` bytes from `offset`. Returns them and the file's length,
/// from `Content-Range`. The server may send fewer bytes than asked for only
/// when the file ends first; `known_len` is the length if already known.
fn get_range(
    agent: &ureq::Agent,
    url: &str,
    offset: u64,
    length: u64,
    known_len: Option<u64>,
) -> Result<(Vec<u8>, u64), RasterError> {
    let last_byte = offset + length - 1;
    let mut response = agent
        .get(url)
        .header("Range", format!("bytes={offset}-{last_byte}"))
        .call()?;
    // A server that ignores Range sends the whole file with 200, which for
    // a big orthomosaic means downloading all of it. Bail out instead.
    let status = response.status().as_u16();
    if status != 206 {
        return Err(RasterError::RangeNotSupported { status });
    }
    let total = response
        .headers()
        .get("content-range")
        .and_then(|value| value.to_str().ok())
        .and_then(content_range_total)
        .or(known_len)
        .ok_or(RasterError::UnknownLength)?;
    let expected = length.min(total.saturating_sub(offset));
    // ureq errors once the body *reaches* the limit, so allow one byte of
    // slack; the length check below still rejects anything oversized.
    let bytes = response
        .body_mut()
        .with_config()
        .limit(expected + 1)
        .read_to_vec()?;
    if bytes.len() as u64 != expected {
        return Err(RasterError::ShortRead {
            offset,
            expected,
            received: bytes.len(),
        });
    }
    Ok((bytes, total))
}

/// The complete length from a `Content-Range: bytes a-b/total` header.
fn content_range_total(header: &str) -> Option<u64> {
    let (_, total) = header.trim().strip_prefix("bytes")?.rsplit_once('/')?;
    total.trim().parse().ok()
}

/// Blocks by index, forgetting the least recently used past `capacity`.
struct BlockCache {
    blocks: HashMap<u64, (Arc<[u8]>, u64)>,
    capacity: usize,
    clock: u64,
}

impl BlockCache {
    fn new(capacity: usize) -> Self {
        Self {
            blocks: HashMap::new(),
            capacity: capacity.max(1),
            clock: 0,
        }
    }

    fn get(&mut self, index: u64) -> Option<Arc<[u8]>> {
        self.clock += 1;
        let (block, used) = self.blocks.get_mut(&index)?;
        *used = self.clock;
        Some(block.clone())
    }

    fn insert(&mut self, index: u64, block: Arc<[u8]>) {
        self.clock += 1;
        self.blocks.insert(index, (block, self.clock));
        if self.blocks.len() > self.capacity {
            // Linear, but only on insert past capacity, and capacities are a
            // few thousand blocks.
            let oldest = self
                .blocks
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(index, _)| *index);
            if let Some(oldest) = oldest {
                self.blocks.remove(&oldest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_total_should_read_the_complete_length() {
        assert_eq!(content_range_total("bytes 0-99/12345"), Some(12345));
        assert_eq!(content_range_total("bytes 0-99/*"), None);
        assert_eq!(content_range_total("items 0-99/5"), None);
    }

    #[test]
    fn block_cache_should_forget_the_least_recently_used_block() {
        let mut cache = BlockCache::new(2);
        cache.insert(1, Arc::from(&b"a"[..]));
        cache.insert(2, Arc::from(&b"b"[..]));
        assert!(cache.get(1).is_some());
        cache.insert(3, Arc::from(&b"c"[..]));
        assert!(cache.get(2).is_none(), "2 was used least recently");
        assert!(cache.get(1).is_some() && cache.get(3).is_some());
    }
}
