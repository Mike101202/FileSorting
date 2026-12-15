use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs::{File, OpenOptions}, io::{BufRead, BufReader, Read, Seek, SeekFrom, Write}, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalEvent {
    pub schema: u16,
    pub event_id: String,
    pub event_type: String,
    pub venue: Option<String>,
    pub market: Option<String>,
    pub exchange_ts_ms: Option<i64>,
    pub received_ts_ms: i64,
    #[serde(default)]
    pub ingest_monotonic_ns: u64,
    pub sequence: Option<u64>,
    pub payload: Value,
}

pub struct EventJournal { file: File }
impl EventJournal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() { std::fs::create_dir_all(parent)?; }
        let mut file = OpenOptions::new().create(true).append(true).read(true).open(path)?;
        // A process crash can leave one incomplete trailing JSONL record. Drop
        // only that partial tail before appending; all newline-terminated events
        // remain immutable and replayable.
        let mut position = file.metadata()?.len();
        if position > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0u8; 1];
            file.read_exact(&mut last)?;
            if last[0] != 10 {
                let mut truncate_to = 0u64;
                while position > 0 {
                    let start = position.saturating_sub(8192);
                    file.seek(SeekFrom::Start(start))?;
                    let mut chunk = vec![0u8; (position - start) as usize];
                    file.read_exact(&mut chunk)?;
                    if let Some(index) = chunk.iter().rposition(|byte| *byte == 10) {
                        truncate_to = start + index as u64 + 1;
                        break;
                    }
                    position = start;
                }
                file.set_len(truncate_to)?;
            }
        }
        Ok(Self { file })
    }
    pub fn append(&mut self, event: &JournalEvent) -> Result<()> {
        self.append_batch(std::slice::from_ref(event))
    }
    pub fn append_batch(&mut self, events: &[JournalEvent]) -> Result<()> {
        let mut buffer = Vec::new();
        for event in events {
            serde_json::to_writer(&mut buffer, event)?;
            buffer.push(b'\n');
        }
        if !buffer.is_empty() {
            self.file.write_all(&buffer)?;
            self.file.flush()?;
        }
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
