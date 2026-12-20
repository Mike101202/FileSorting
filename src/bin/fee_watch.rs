use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

#[derive(Debug, Deserialize)]
struct Registry {
    venues: BTreeMap<String, Venue>,
}
#[derive(Debug, Deserialize)]
struct Venue {
    source: Option<String>,
}
#[derive(Debug, Default, Serialize, Deserialize)]
struct CheckState {
    venues: BTreeMap<String, VenueState>,
}
#[derive(Debug, Serialize, Deserialize)]
struct VenueState {
    source: String,
    last_checked_utc: String,
    content_sha256: String,
    status: String,
    previous_sha256: Option<String>,
    review_required: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let registry_path = PathBuf::from(args.next().unwrap_or_else(|| "config/fees.json".into()));
    let state_path = PathBuf::from(args.next().unwrap_or_else(|| "config/fee_source_checks.json".into()));

    let raw = fs::read_to_string(&registry_path)
        .with_context(|| format!("read {}", registry_path.display()))?;
    let registry: Registry = serde_json::from_str(&raw).context("parse fee registry")?;
    let mut state: CheckState = if state_path.exists() {
        serde_json::from_str(&fs::read_to_string(&state_path)?)?
    } else {
        CheckState::default()
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("arb14-fee-schedule-change-monitor/1.0")
        .build()?;

    let mut changed = 0usize;
    let mut errors = 0usize;
    for (venue, record) in registry.venues {
        let Some(source) = record.source.filter(|s| s.starts_with("https://") || s.starts_with("http://")) else {
            println!("SKIP {venue}: no source URL");
            continue;
        };

        let checked = Utc::now().to_rfc3339();
        match client.get(&source).send().await {
            Ok(response) if response.status().is_success() => {
                let body = response.bytes().await?;
                let digest = format!("{:x}", Sha256::digest(&body));
                let previous = state.venues.get(&venue).map(|v| v.content_sha256.clone());
                let is_changed = previous.as_deref().is_some_and(|old| old != digest);
                let status = if previous.is_none() {
                    "baseline_recorded"
                } else if is_changed {
                    changed += 1;
                    "source_page_changed_review_required"
                } else {
                    "unchanged"
                };
                state.venues.insert(venue.clone(), VenueState {
                    source: source.clone(),
                    last_checked_utc: checked,
                    content_sha256: digest,
                    status: status.into(),
                    previous_sha256: if is_changed { previous } else { None },
                    review_required: is_changed,
                });
                println!("{status}: {venue}");
            }
            Ok(response) => {
                errors += 1;
                println!("ERROR {venue}: HTTP {}", response.status());
            }
            Err(error) => {
                errors += 1;
                println!("ERROR {venue}: {error}");
            }
        }
    }

    let output = serde_json::to_string_pretty(&state)?;
    if let Some(parent) = state_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let temp = state_path.with_extension("json.tmp");
    fs::write(&temp, output)?;
    fs::rename(&temp, &state_path)?;

    println!("\nChanged source pages requiring manual fee review: {changed}");
    println!("Source fetch errors: {errors}");
    println!("Fee rates were NOT modified. Review flags are recorded in {}.", state_path.display());
    Ok(())
}
