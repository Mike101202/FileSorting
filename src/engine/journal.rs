use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs::{File, OpenOptions}, io::{BufRead, BufReader, Write}, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalEvent {
    pub schema: u16,
    pub event_id: String,
    pub event_type: String,
    pub venue: Option<String>,
    pub market: Option<String>,
    pub exchange_ts_ms: Option<i64>,
    pub received_ts_ms: i64,
    pub sequence: Option<u64>,
    pub payload: Value,
}

pub struct EventJournal { file: File }
impl EventJournal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() { std::fs::create_dir_all(parent)?; }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self { file })
    }
    pub fn append(&mut self, event: &JournalEvent) -> Result<()> {
        serde_json::to_writer(&mut self.file, event)?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        Ok(())
    }
}
pub fn replay(path: impl AsRef<Path>, mut apply: impl FnMut(JournalEvent) -> Result<()>) -> Result<u64> {
    let file = File::open(path.as_ref()).with_context(|| format!("open journal {}", path.as_ref().display()))?;
    let mut count = 0u64;
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() { continue; }
        let event: JournalEvent = serde_json::from_str(&line)
            .with_context(|| format!("decode journal line {}", i + 1))?;
        apply(event)?; count += 1;
    }
    Ok(count)
}
