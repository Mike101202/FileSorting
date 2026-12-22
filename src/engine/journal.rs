use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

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

pub struct EventJournal {
    file: File,
}
impl EventJournal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(path)?;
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
    /// Current on-disk size of this live journal.
    pub fn file_size(&self) -> Result<u64> {
        Ok(self.file.metadata()?.len())
    }
    /// Remove the completed Explorer interval while keeping the journal handle open.
    pub fn clear(&mut self) -> Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.flush()?;
        Ok(())
    }

    /// Retain only records whose receive timestamp falls within the live window.
    pub fn retain_since(&mut self, cutoff_ms: i64) -> Result<u64> {
        self.file.flush()?;
        self.file.seek(SeekFrom::Start(0))?;
        let mut input = Vec::new();
        self.file.read_to_end(&mut input)?;
        let original_len = input.len() as u64;
        let mut retained = Vec::with_capacity(input.len());
        for line in input.split(|byte| *byte == b'\\n') {
            if line.is_empty() { continue; }
            let recent = serde_json::from_slice::<JournalEvent>(line)
                .ok()
                .is_some_and(|event| event.received_ts_ms >= cutoff_ms);
            if recent {
                retained.extend_from_slice(line);
                retained.push(b'\\n');
            }
        }
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&retained)?;
        self.file.flush()?;
        Ok(original_len.saturating_sub(retained.len() as u64))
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
            // These journals are rolling runtime telemetry, not permanent trade
            // history. Enforce a hard disk bound even if interval cleanup fails.
            const MAX_JOURNAL_BYTES: u64 = 1024 * 1024 * 1024;
            if self.file.metadata()?.len().saturating_add(buffer.len() as u64) > MAX_JOURNAL_BYTES {
                self.clear()?;
            }
            // A single oversized batch must not defeat the cap.
            if buffer.len() as u64 > MAX_JOURNAL_BYTES {
                anyhow::bail!("journal batch exceeds the 1 GiB safety limit");
            }
            self.file.write_all(&buffer)?;
            self.file.flush()?;
        }
        Ok(())
    }
}
pub fn replay(
    path: impl AsRef<Path>,
    mut apply: impl FnMut(JournalEvent) -> Result<()>,
) -> Result<u64> {
    let mut file = File::open(path.as_ref())
        .with_context(|| format!("open journal {}", path.as_ref().display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;

    // A JSONL record is committed only by its terminating newline. Ignore an
    // incomplete final tail during replay; do not hide corruption in any
    // newline-terminated record.
    let complete_len = bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut count = 0u64;
    for (i, raw) in bytes[..complete_len].split(|b| *b == b'\n').enumerate() {
        if raw.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(raw)
            .with_context(|| format!("journal line {} is not UTF-8", i + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        let event: JournalEvent =
            serde_json::from_str(line).with_context(|| format!("decode journal line {}", i + 1))?;
        apply(event)?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clear_removes_completed_interval_records_and_allows_new_appends() {
        let path = std::env::temp_dir().join(format!(
            "arb-engine-journal-clear-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let event = JournalEvent {
            schema: 1,
            event_id: "interval-1".into(),
            event_type: "snapshot".into(),
            venue: Some("venue_a".into()),
            market: Some("BTC/USDT".into()),
            exchange_ts_ms: Some(100),
            received_ts_ms: 101,
            ingest_monotonic_ns: 1,
            sequence: Some(1),
            payload: json!({"bids":[["99","1"]]}),
        };
        let mut journal = EventJournal::open(&path).unwrap();
        journal.append(&event).unwrap();
        journal.clear().unwrap();
        journal.append(&JournalEvent { event_id: "interval-2".into(), ..event }).unwrap();
        drop(journal);
        let mut ids = Vec::new();
        let count = replay(&path, |row| {
            ids.push(row.event_id);
            Ok(())
        }).unwrap();
        assert_eq!(count, 1);
        assert_eq!(ids, vec!["interval-2".to_string()]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn batch_append_writes_replayable_complete_records() {
        let path = std::env::temp_dir().join(format!(
            "arb-engine-journal-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let events = vec![
            JournalEvent {
                schema: 2,
                event_id: "1".into(),
                event_type: "snapshot".into(),
                venue: Some("venue_a".into()),
                market: Some("BTC/USDT".into()),
                exchange_ts_ms: Some(100),
                received_ts_ms: 101,
                ingest_monotonic_ns: 1,
                sequence: Some(1),
                payload: json!({"bids":[["99","1"]]}),
            },
            JournalEvent {
                schema: 2,
                event_id: "2".into(),
                event_type: "delta".into(),
                venue: Some("venue_a".into()),
                market: Some("BTC/USDT".into()),
                exchange_ts_ms: Some(102),
                received_ts_ms: 103,
                ingest_monotonic_ns: 2,
                sequence: Some(2),
                payload: json!({"bids":[["99","2"]]}),
            },
        ];
        let mut journal = EventJournal::open(&path).unwrap();
        journal.append_batch(&events).unwrap();
        drop(journal);
        let mut ids = Vec::new();
        let count = replay(&path, |event| {
            ids.push(event.event_id);
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(ids, vec!["1".to_string(), "2".to_string()]);
        std::fs::remove_file(path).unwrap();
    }
}
