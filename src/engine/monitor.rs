use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use std::{
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::Path,
};

/// Reads only complete newline-terminated JSONL records and retains a byte offset.
/// A partial trailing record is left for the next poll.
pub struct JsonlTail {
    file: File,
    offset: u64,
}
impl JsonlTail {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path.as_ref())
            .with_context(|| format!("open {}", path.as_ref().display()))?;
        Ok(Self { file, offset: 0 })
    }
    pub fn open_from_end(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path.as_ref())
            .with_context(|| format!("open {}", path.as_ref().display()))?;
        let offset = file.metadata()?.len();
        Ok(Self { file, offset })
    }
    pub fn read_new<T: DeserializeOwned>(&mut self) -> Result<Vec<T>> {
        self.read_new_limit(usize::MAX)
    }

    /// Read at most `max_records` complete records so live consumers can bound
    /// their temporary decoded-event batches when they fall behind the writer.
    pub fn read_new_limit<T: DeserializeOwned>(&mut self, max_records: usize) -> Result<Vec<T>> {
        // Decode complete records incrementally and stop at a bounded batch size.
        // This prevents a delayed live monitor from materialising the entire
        // unread rolling journal as a Vec of full-depth market events.
        let current_len = self.file.metadata()?.len();
        if current_len < self.offset {
            self.offset = 0;
        }
        self.file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(&mut self.file);
        let mut out = Vec::new();
        let mut line = Vec::new();
        let mut consumed = 0u64;
        while out.len() < max_records {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                break;
            }
            consumed = consumed.saturating_add(line.len() as u64);
            if line.len() <= 1 {
                continue;
            }
            out.push(
                serde_json::from_slice(&line[..line.len() - 1])
                    .with_context(|| format!("decode appended JSONL record {}", out.len() + 1))?,
            );
        }
        drop(reader);
        self.offset = self.offset.saturating_add(consumed);
        Ok(out)
    }
    pub fn offset(&self) -> u64 {
        self.offset
    }
}
 
#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, serde::Serialize, PartialEq)]
    struct Row { value: u64 }

    #[test]
    fn tail_restarts_after_in_place_truncation() {
        let path = std::env::temp_dir().join(format!(
            "arb-jsonl-tail-reset-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::write(&path, b"{\"value\":1}\n{\"value\":2}\n").unwrap();
        let mut tail = JsonlTail::open_from_end(&path).unwrap();

        // Simulate EventJournal::clear() followed by the first new event.
        std::fs::write(&path, b"{\"value\":3}\n").unwrap();
        let rows: Vec<Row> = tail.read_new().unwrap();
        assert_eq!(rows, vec![Row { value: 3 }]);

        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn bounded_tail_reads_resume_without_skipping_records() {
        let path = std::env::temp_dir().join(format!(
            "arb-jsonl-tail-batch-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let mut bytes = Vec::new();
        for value in 0..300u64 {
            serde_json::to_writer(&mut bytes, &Row { value }).unwrap();
            bytes.push(b'\n');
        }
        std::fs::write(&path, bytes).unwrap();
        let mut tail = JsonlTail::open(&path).unwrap();
        let first: Vec<Row> = tail.read_new_limit(128).unwrap();
        let second: Vec<Row> = tail.read_new_limit(128).unwrap();
        let third: Vec<Row> = tail.read_new_limit(128).unwrap();
        assert_eq!(first.len(), 128);
        assert_eq!(second.len(), 128);
        assert_eq!(third.len(), 44);
        assert_eq!(first[0].value, 0);
        assert_eq!(second[0].value, 128);
        assert_eq!(third[0].value, 256);
        std::fs::remove_file(path).unwrap();
    }

}
