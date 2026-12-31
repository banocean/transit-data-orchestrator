use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use csv::ByteRecord;
use zip::ZipArchive;

use crate::error::{MatcherError, MatcherResult};

/// Wraps a reader and strips a leading UTF-8 BOM (`0xEF 0xBB 0xBF`) if present.
pub(crate) struct BomStrippingReader<R: Read> {
    inner: R,
    prefix: [u8; 3],
    prefix_position: usize,
    prefix_length: usize,
    checked: bool,
}

impl<R: Read> BomStrippingReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            prefix: [0; 3],
            prefix_position: 0,
            prefix_length: 0,
            checked: false,
        }
    }
}

impl<R: Read> Read for BomStrippingReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !self.checked {
            self.checked = true;
            let mut bytes_read = 0;
            while bytes_read < 3 {
                let count = self.inner.read(&mut self.prefix[bytes_read..])?;
                if count == 0 {
                    break;
                }
                bytes_read += count;
            }
            if bytes_read == 3 && self.prefix == [0xEF, 0xBB, 0xBF] {
                self.prefix_position = 3;
                self.prefix_length = 3;
            } else {
                self.prefix_position = 0;
                self.prefix_length = bytes_read;
            }
        }
        if self.prefix_position < self.prefix_length {
            let available = self.prefix_length - self.prefix_position;
            let to_copy = available.min(buffer.len());
            buffer[..to_copy].copy_from_slice(
                &self.prefix[self.prefix_position..self.prefix_position + to_copy],
            );
            self.prefix_position += to_copy;
            return Ok(to_copy);
        }
        self.inner.read(buffer)
    }
}

/// Finds a GTFS file entry inside a ZIP archive (root-level or inside a single subfolder).
pub(crate) fn find_zip_entry_name(
    archive: &mut ZipArchive<BufReader<File>>,
    filename: &str,
) -> Option<String> {
    if archive.by_name(filename).is_ok() {
        return Some(filename.to_string());
    }
    let suffix = format!("/{filename}");
    for index in 0..archive.len() {
        if let Ok(entry) = archive.by_index(index) {
            let name = entry.name();
            if name.eq_ignore_ascii_case(filename) || name.ends_with(&suffix) {
                return Some(name.to_string());
            }
        }
    }
    None
}

pub(crate) type GtfsCsvReader<'a> =
    csv::Reader<BufReader<BomStrippingReader<zip::read::ZipFile<'a, BufReader<File>>>>>;

pub(crate) fn open_csv_reader<'a>(
    archive: &'a mut ZipArchive<BufReader<File>>,
    entry_name: &str,
    feed_id: &str,
    zip_path: &Path,
) -> MatcherResult<GtfsCsvReader<'a>> {
    let entry = archive
        .by_name(entry_name)
        .map_err(|error| MatcherError::gtfs(feed_id, zip_path, entry_name, error.to_string()))?;
    let reader = csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(BufReader::with_capacity(256 * 1024, BomStrippingReader::new(entry)));
    Ok(reader)
}

pub(crate) fn header_index_map(headers: &ByteRecord) -> HashMap<String, usize> {
    let mut columns = HashMap::with_capacity(headers.len());
    for (index, field) in headers.iter().enumerate() {
        let name = String::from_utf8_lossy(field)
            .trim()
            .trim_start_matches('\u{feff}')
            .to_ascii_lowercase();
        columns.entry(name).or_insert(index);
    }
    columns
}

#[inline]
pub(crate) fn field_bytes(record: &ByteRecord, column: Option<usize>) -> &[u8] {
    column.and_then(|index| record.get(index)).unwrap_or(b"")
}

#[inline]
pub(crate) fn field_str(record: &ByteRecord, column: Option<usize>) -> String {
    String::from_utf8_lossy(field_bytes(record, column))
        .trim()
        .to_string()
}

#[inline]
pub(crate) fn parse_u32_bytes(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((byte - b'0') as u32)?;
    }
    Some(value)
}

#[inline]
pub(crate) fn parse_f64_bytes(bytes: &[u8]) -> Option<f64> {
    std::str::from_utf8(bytes).ok()?.trim().parse::<f64>().ok()
}
