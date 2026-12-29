use std::io::{Read, Write};
use std::path::Path;

use data_encoding::BASE64URL_NOPAD;
use memchr::{memchr, memchr2_iter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use uv_fs::Simplified;

use crate::Error;
use crate::wheel::DistInfoName;

/// Line in a RECORD file
/// <https://www.python.org/dev/peps/pep-0376/#record>
///
/// ```csv
/// tqdm/cli.py,sha256=x_c8nmc4Huc-lKEsAXj78ZiyqSJ9hJ71j7vltY67icw,10509
/// tqdm-4.62.3.dist-info/RECORD,,
/// ```
#[derive(Deserialize, Serialize, PartialOrd, PartialEq, Ord, Eq)]
pub struct RecordEntry {
    pub path: String,
    pub hash: Option<String>,
    #[allow(dead_code)]
    pub size: Option<u64>,
}

impl RecordEntry {
    pub(crate) fn from_bytes(relative_path: &Path, content: &[u8]) -> Self {
        let hash = Sha256::digest(content);
        let encoded_hash = format!("sha256={}", BASE64URL_NOPAD.encode(&hash));
        Self {
            path: relative_path.portable_display().to_string(),
            hash: Some(encoded_hash),
            size: Some(content.len() as u64),
        }
    }
}

/// Read a wheel's `RECORD` entries, normalizing archive paths.
pub fn read_record_into_iter(
    record: impl Read,
) -> impl Iterator<Item = Result<RecordEntry, Error>> {
    record_entries(record).map(|entry| {
        let entry = entry?;
        Ok(RecordEntry {
            // Some wheels list the archive member `pkg/file.py` as `/pkg/file.py` in `RECORD`.
            path: entry.path.trim_start_matches('/').to_string(),
            ..entry
        })
    })
}

/// Read entries as written, preserving absolute paths in installed `RECORD` files.
pub(crate) fn record_entries(
    record: impl Read,
) -> impl Iterator<Item = Result<RecordEntry, csv::Error>> {
    csv::ReaderBuilder::new()
        .has_headers(false)
        .escape(Some(b'"'))
        .from_reader(record)
        .into_deserialize()
}

// Limit the extra memory per concurrent install. Larger files use the streaming CSV reader.
const MAX_BUFFERED_RECORD_SIZE: u64 = 1024 * 1024;

/// Read a wheel's complete `RECORD`, normalizing archive paths.
pub fn read_record(mut record: impl Read) -> Result<Vec<RecordEntry>, Error> {
    let mut buffer = Vec::new();
    let mut prefix = record.by_ref().take(MAX_BUFFERED_RECORD_SIZE);
    prefix.read_to_end(&mut buffer).map_err(csv::Error::from)?;
    if prefix.limit() > 0
        && let Ok(text) = str::from_utf8(&buffer)
        && let Some(entries) = read_unquoted_record(text)
    {
        return Ok(entries);
    }

    // Replay the prefix from byte zero so CSV quoting, field counts and error positions
    // are determined over the entire input, even when the buffer ends inside a field.
    read_record_into_iter(buffer.as_slice().chain(record)).collect()
}

/// Scan for ASCII separators in bulk when every row is an unquoted three-field record.
/// Leave BOM handling, quoted fields and malformed rows to `csv`.
fn read_unquoted_record(text: &str) -> Option<Vec<RecordEntry>> {
    if text.starts_with('\u{feff}') || memchr(b'"', text.as_bytes()).is_some() {
        return None;
    }

    let mut entries = Vec::new();
    let mut start = 0;
    // CSV accepts CR, LF and CRLF and skips empty records. Skip the empty span
    // between CR and LF, and include a final row without a line ending.
    for end in memchr2_iter(b'\r', b'\n', text.as_bytes()).chain([text.len()]) {
        let line = &text[start..end];
        start = end + 1;
        if line.is_empty() {
            continue;
        }
        let (path, rest) = split_record_field(line)?;
        let (hash, size) = split_record_field(rest)?;
        let size = if size.is_empty() {
            None
        } else {
            Some(size.parse::<u64>().ok()?)
        };
        entries.push(RecordEntry {
            path: path.trim_start_matches('/').to_owned(),
            hash: (!hash.is_empty()).then(|| hash.to_owned()),
            size,
        });
    }
    Some(entries)
}

fn split_record_field(fields: &str) -> Option<(&str, &str)> {
    let index = memchr(b',', fields.as_bytes())?;
    Some((&fields[..index], &fields[index + 1..]))
}

pub(crate) fn write_record(
    site_packages: &Path,
    dist_info_name: &DistInfoName,
    record: Vec<RecordEntry>,
) -> Result<(), Error> {
    // A file relocated from `.data` can link the installed RECORD back to the wheel cache.
    // Write a new file in the same directory so we can replace the link atomically.
    let dist_info = site_packages.join(dist_info_name.as_path());
    let mut temp_file = uv_fs::tempfile_in(&dist_info)?;
    write_record_entries(&mut temp_file, record)?;
    uv_fs::persist_with_retry_sync(temp_file, dist_info.join("RECORD"))?;
    Ok(())
}

pub(crate) fn write_record_entries(
    file: impl Write,
    mut record: Vec<RecordEntry>,
) -> Result<(), Error> {
    let mut record_writer = csv::WriterBuilder::new()
        .has_headers(false)
        .escape(b'"')
        .from_writer(file);
    record.sort();
    for entry in record {
        record_writer.serialize(entry)?;
    }
    record_writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};

    use indoc::indoc;

    use super::{MAX_BUFFERED_RECORD_SIZE, read_record};
    use crate::Error;

    #[test]
    fn record_io_error_is_unexpected() {
        let error = csv::Error::from(io::Error::from(ErrorKind::PermissionDenied));
        assert!(!Error::RecordCsv(error).is_user_failure());
    }

    #[test]
    fn record_with_mixed_line_endings() -> Result<(), Error> {
        let record = "café.py,sha256=abc,0\r\nempty.py,,42\rdemo.dist-info/RECORD,,";
        let entries = read_record(record.as_bytes())?;
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, "café.py");
        assert_eq!(entries[0].hash.as_deref(), Some("sha256=abc"));
        assert_eq!(entries[0].size, Some(0));
        assert_eq!(entries[1].hash, None);
        assert_eq!(entries[1].size, Some(42));
        assert_eq!(entries[2].hash, None);
        assert_eq!(entries[2].size, None);
        Ok(())
    }

    /// The buffer boundary falls inside the second path, between the two bytes of é.
    #[test]
    fn record_larger_than_buffer() -> anyhow::Result<()> {
        let prefix = "first.py,,1\n";
        let padding = "a".repeat(usize::try_from(MAX_BUFFERED_RECORD_SIZE)? - prefix.len() - 1);
        let record = format!("{prefix}{padding}é.py,,2\n");
        let entries = read_record(record.as_bytes())?;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "first.py");
        assert_eq!(entries[1].path, format!("{padding}é.py"));
        assert_eq!(entries[1].size, Some(2));
        Ok(())
    }

    #[test]
    fn record_with_absolute_paths() {
        let record: &str = indoc! {"
            /selenium/__init__.py,sha256=l8nEsTP4D2dZVula_p4ZuCe8AGnxOq7MxMeAWNvR0Qc,811
            /selenium/common/exceptions.py,sha256=oZx2PS-g1gYLqJA_oqzE4Rq4ngplqlwwRBZDofiqni0,9309
            selenium-4.1.0.dist-info/METADATA,sha256=jqvBEwtJJ2zh6CljTfTXmpF1aiFs-gvOVikxGbVyX40,6468
            selenium-4.1.0.dist-info/RECORD,,
        "};

        let entries = read_record(&mut record.as_bytes()).unwrap();
        let expected = [
            "selenium/__init__.py",
            "selenium/common/exceptions.py",
            "selenium-4.1.0.dist-info/METADATA",
            "selenium-4.1.0.dist-info/RECORD",
        ]
        .map(ToString::to_string)
        .to_vec();
        let actual = entries
            .into_iter()
            .map(|entry| entry.path)
            .collect::<Vec<String>>();
        assert_eq!(expected, actual);
    }
}
