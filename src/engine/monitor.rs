use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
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
        // EventJournal::clear() truncates this same file in place between
        // Explorer intervals. If the file has shrunk, the saved tail offset
        // belongs to the previous interval; restart at byte zero rather than
        // seeking into the middle of a new JSONL record.
        let current_len = self.file.metadata()?.len();
        if current_len < self.offset {
            self.offset = 0;
        }
        self.file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        self.file.read_to_end(&mut bytes)?;
        let complete = bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        if complete == 0 {
            return Ok(Vec::new());
        }
        let text = std::str::from_utf8(&bytes[..complete])?;
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            out.push(
                serde_json::from_str(line)
                    .with_context(|| format!("decode appended JSONL record {}", i + 1))?,
            );
        }
        self.offset += complete as u64;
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

    #[derive(Debug, Deserialize, PartialEq)]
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
}
