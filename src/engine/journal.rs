use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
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
    path: PathBuf,
}
impl EventJournal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let path = path.as_ref().to_path_buf();
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)?;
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
        Ok(Self { file, path })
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

    /// Retain complete records inside the live window, with a hard byte ceiling.
    /// If the window exceeds the ceiling, the oldest eligible records are dropped
    /// first so the newest market state remains available to live consumers.
    pub fn retain_since(&mut self, cutoff_ms: i64) -> Result<u64> {
        self.retain_since_with_limit(cutoff_ms, u64::MAX)
    }

    pub fn retain_since_with_limit(&mut self, cutoff_ms: i64, max_bytes: u64) -> Result<u64> {
        self.file.flush()?;
        let original_len = self.file.metadata()?.len();

        // First pass measures the eligible complete records without retaining them
        // in memory. This lets the second pass keep the newest records under the cap.
        let mut reader = BufReader::new(File::open(&self.path)?);
        let mut line = Vec::new();
        let mut eligible_bytes = 0u64;
        loop {
            line.clear();
            if reader.read_until(b'\\n', &mut line)? == 0 { break; }
            if line.last() != Some(&b'\\n') || line.len() <= 1 { continue; }
            let recent = serde_json::from_slice::<JournalEvent>(&line)
                .ok()
                .is_some_and(|event| event.received_ts_ms >= cutoff_ms);
            if recent { eligible_bytes = eligible_bytes.saturating_add(line.len() as u64); }
        }

        let mut skip_bytes = eligible_bytes.saturating_sub(max_bytes);
        let mut reader = BufReader::new(File::open(&self.path)?);
        let mut line = Vec::new();
        let mut write_pos = 0u64;
        loop {
            line.clear();
            if reader.read_until(b'\\n', &mut line)? == 0 { break; }
            if line.last() != Some(&b'\\n') || line.len() <= 1 { continue; }
            let recent = serde_json::from_slice::<JournalEvent>(&line)
                .ok()
                .is_some_and(|event| event.received_ts_ms >= cutoff_ms);
            if !recent { continue; }
            if skip_bytes > 0 {
                skip_bytes = skip_bytes.saturating_sub(line.len() as u64);
                continue;
            }
            self.file.seek(SeekFrom::Start(write_pos))?;
            self.file.write_all(&line)?;
            write_pos = write_pos.saturating_add(line.len() as u64);
        }
        self.file.set_len(write_pos)?;
        self.file.seek(SeekFrom::End(0))?;
        self.file.flush()?;
        Ok(original_len.saturating_sub(write_pos))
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
            // Retention is timestamp-based in the owning collector/engine loop.
            // Do not clear a whole journal at an arbitrary fixed byte threshold.
            self.file.seek(SeekFrom::End(0))?;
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
    fn byte_limited_retention_keeps_newest_complete_records() {
        let path = std::env::temp_dir().join(format!(
            "arb-engine-journal-limit-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let make_event = |id: &str, at: i64| JournalEvent {
            schema: 1, event_id: id.into(), event_type: "snapshot".into(),
            venue: Some("venue_a".into()), market: Some("BTC/USDT".into()),
            exchange_ts_ms: Some(at), received_ts_ms: at, ingest_monotonic_ns: 1,
            sequence: None, payload: json!({"book":"a moderately sized payload"}),
        };
        let events = vec![make_event("old", 100), make_event("middle", 200), make_event("new", 300)];
        let encoded_len = |event: &JournalEvent| {
            let mut bytes = serde_json::to_vec(event).unwrap();
            bytes.push(b'\\n');
            bytes.len() as u64
        };
        let limit = encoded_len(&events[1]) + encoded_len(&events[2]);
        let mut journal = EventJournal::open(&path).unwrap();
        journal.append_batch(&events).unwrap();
        let removed = journal.retain_since_with_limit(0, limit).unwrap();
        assert!(removed > 0);
        assert!(journal.file_size().unwrap() <= limit);
        drop(journal);
        let mut ids = Vec::new();
        replay(&path, |event| { ids.push(event.event_id); Ok(()) }).unwrap();
        assert_eq!(ids, vec!["middle".to_string(), "new".to_string()]);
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
