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
