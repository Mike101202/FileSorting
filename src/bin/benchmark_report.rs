use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{BufRead, BufReader},
    path::PathBuf,
};

#[derive(Debug, Deserialize)]
struct Event {
    event_type: String,
    venue: Option<String>,
    market: Option<String>,
    exchange_ts_ms: Option<i64>,
    received_ts_ms: i64,
}

#[derive(Default, Serialize)]
struct VenueStats {
    snapshots: u64,
    deltas: u64,
    heartbeats: u64,
    faults: u64,
    other_events: u64,
    latency_samples: u64,
    negative_latency_samples: u64,
    latency_min_ms: Option<i64>,
    latency_max_ms: Option<i64>,
    latency_mean_ms: Option<f64>,
    latency_p50_ms: Option<i64>,
    latency_p95_ms: Option<i64>,
    latency_p99_ms: Option<i64>,
    latency_quantile_sample_count: usize,
    last_event_ms: Option<i64>,
    first_book_ms: Option<i64>,
    last_book_ms: Option<i64>,
    book_intervals: u64,
    mean_book_interval_ms: Option<f64>,
    max_book_gap_ms: Option<i64>,
    interval_quantile_sample_count: usize,
    #[serde(skip)]
    latency_values: Vec<i64>,
    #[serde(skip)]
    latency_sum: i128,
    #[serde(skip)]
    latency_seen: u64,
    #[serde(skip)]
    previous_book_ms: Option<i64>,
    #[serde(skip)]
    interval_sum: i128,
    #[serde(skip)]
    interval_seen: u64,
    #[serde(skip)]
    interval_values: Vec<i64>,
}

fn percentile(sorted: &[i64], p: f64) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let index = ((sorted.len() - 1) as f64 * p).ceil() as usize;
    sorted.get(index).copied()
}

const MAX_QUANTILE_SAMPLES_PER_VENUE: usize = 100_000;

// Keep percentile memory bounded for multi-day journals. Counts and means
// still include every observation; quantiles use deterministic reservoir samples.
fn reservoir_push(values: &mut Vec<i64>, seen: &mut u64, value: i64) {
    *seen = seen.saturating_add(1);
    if values.len() < MAX_QUANTILE_SAMPLES_PER_VENUE {
        values.push(value);
        return;
    }
    let mut x = *seen ^ 0x9E37_79B9_7F4A_7C15;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    let slot = x % *seen;
    if slot < MAX_QUANTILE_SAMPLES_PER_VENUE as u64 {
        values[slot as usize] = value;
    }
}

fn finish(stats: &mut VenueStats) {
    stats.latency_values.sort_unstable();
    stats.interval_values.sort_unstable();
    if stats.latency_samples > 0 {
        stats.latency_mean_ms = Some(stats.latency_sum as f64 / stats.latency_samples as f64);
    }
    stats.latency_p50_ms = percentile(&stats.latency_values, 0.50);
    stats.latency_p95_ms = percentile(&stats.latency_values, 0.95);
    stats.latency_p99_ms = percentile(&stats.latency_values, 0.99);
    stats.latency_quantile_sample_count = stats.latency_values.len();
    stats.interval_quantile_sample_count = stats.interval_values.len();
    if stats.book_intervals > 0 {
        stats.mean_book_interval_ms = Some(stats.interval_sum as f64 / stats.book_intervals as f64);
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let input = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data/live_events.jsonl"));
    let output = args
        .get(2)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data/benchmark_report.json"));

    let file =
        File::open(&input).with_context(|| format!("open event journal {}", input.display()))?;
    let mut reader = BufReader::new(file);
    let mut venues: BTreeMap<String, VenueStats> = BTreeMap::new();
    let mut previous_market_book: HashMap<(String, String), i64> = HashMap::new();
    let mut first_event_ms: Option<i64> = None;
    let mut last_event_ms: Option<i64> = None;
    let mut total_events = 0u64;
    let mut malformed_lines = 0u64;

    let mut line_number = 0usize;
    loop {
        let mut bytes = Vec::new();
        let read = reader.read_until(b'\n', &mut bytes)?;
        if read == 0 {
            break;
        }
        line_number += 1;
        let complete_record = bytes.last() == Some(&b'\\n');
        if !complete_record {
            malformed_lines += 1;
            continue;
        }
        let line = std::str::from_utf8(&bytes)
            .context("journal line is not UTF-8")?
            .trim();
        if line.is_empty() {
            continue;
        }
        let event: Event = serde_json::from_str(line)
            .with_context(|| format!("decode journal line {line_number}"))?;
        total_events += 1;
        first_event_ms =
            Some(first_event_ms.map_or(event.received_ts_ms, |v| v.min(event.received_ts_ms)));
        last_event_ms =
            Some(last_event_ms.map_or(event.received_ts_ms, |v| v.max(event.received_ts_ms)));

        let venue_name = event.venue.unwrap_or_else(|| "unknown".to_string());
        let stats = venues.entry(venue_name.clone()).or_default();
        stats.last_event_ms = Some(
            stats
                .last_event_ms
                .map_or(event.received_ts_ms, |v| v.max(event.received_ts_ms)),
        );

        match event.event_type.as_str() {
            "book_snapshot" | "snapshot" => stats.snapshots += 1,
            "book_delta" | "delta" => stats.deltas += 1,
            "heartbeat" => stats.heartbeats += 1,
            "feed_fault" | "fault" => stats.faults += 1,
            _ => stats.other_events += 1,
        }

        if matches!(
            event.event_type.as_str(),
            "book_snapshot" | "snapshot" | "book_delta" | "delta"
        ) {
            stats.first_book_ms = Some(
                stats
                    .first_book_ms
                    .map_or(event.received_ts_ms, |v| v.min(event.received_ts_ms)),
            );
            stats.last_book_ms = Some(
                stats
                    .last_book_ms
                    .map_or(event.received_ts_ms, |v| v.max(event.received_ts_ms)),
            );
            if let Some(market) = event.market {
                let key = (venue_name.clone(), market);
                if let Some(previous) = previous_market_book.insert(key, event.received_ts_ms) {
                    let interval = event.received_ts_ms.saturating_sub(previous);
                    if interval >= 0 {
                        stats.book_intervals += 1;
                        stats.interval_sum += interval as i128;
                        stats.max_book_gap_ms =
                            Some(stats.max_book_gap_ms.map_or(interval, |v| v.max(interval)));
                        reservoir_push(
                            &mut stats.interval_values,
                            &mut stats.interval_seen,
                            interval,
                        );
                    }
                }
            }
        }

        if let Some(exchange_ts) = event.exchange_ts_ms {
            let latency = event.received_ts_ms.saturating_sub(exchange_ts);
            if latency < 0 {
                stats.negative_latency_samples += 1;
            } else {
                stats.latency_samples += 1;
                stats.latency_sum += latency as i128;
                stats.latency_min_ms =
                    Some(stats.latency_min_ms.map_or(latency, |v| v.min(latency)));
                stats.latency_max_ms =
                    Some(stats.latency_max_ms.map_or(latency, |v| v.max(latency)));
                reservoir_push(&mut stats.latency_values, &mut stats.latency_seen, latency);
            }
        }
    }

    for stats in venues.values_mut() {
        finish(stats);
    }

    let span_ms = first_event_ms
        .zip(last_event_ms)
        .map(|(first, last)| last.saturating_sub(first));
    let venue_count = venues.len();
    let report = serde_json::json!({
        "schema": 1,
        "input": input,
        "generated_at": chrono::Utc::now(),
        "total_events": total_events,
        "malformed_trailing_lines_ignored": malformed_lines,
        "first_event_ms": first_event_ms,
        "last_event_ms": last_event_ms,
        "observed_span_ms": span_ms,
        "venues": venues
    });
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output, serde_json::to_vec_pretty(&report)?)?;
    println!("Benchmark report written to {}", output.display());
    println!(
        "Events: {total_events}; observed span: {} seconds; venues: {}",
        span_ms.unwrap_or_default() / 1000,
        venue_count
    );
    println!("Latency is exchange timestamp to local receipt; negative clock-skew samples are excluded from percentiles.");
    println!("Percentiles use up to 100000 deterministic samples per venue; counts and means use every observation.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{percentile, reservoir_push, MAX_QUANTILE_SAMPLES_PER_VENUE};

    #[test]
    fn percentile_uses_nearest_rank_ceiling() {
        assert_eq!(percentile(&[1, 2, 3, 4, 5], 0.50), Some(3));
        assert_eq!(percentile(&[1, 2, 3, 4, 5], 0.95), Some(5));
        assert_eq!(percentile(&[], 0.95), None);
    }

    #[test]
    fn percentile_reservoir_is_bounded_and_counts_all_observations() {
        let mut values = Vec::new();
        let mut seen = 0;
        for value in 0..(MAX_QUANTILE_SAMPLES_PER_VENUE as u64 + 5_000) {
            reservoir_push(&mut values, &mut seen, value as i64);
        }
        assert_eq!(values.len(), MAX_QUANTILE_SAMPLES_PER_VENUE);
        assert_eq!(seen, MAX_QUANTILE_SAMPLES_PER_VENUE as u64 + 5_000);
    }
}
