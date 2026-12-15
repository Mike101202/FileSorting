use anyhow::{bail, Context, Result};
use chrono::Utc;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, path::PathBuf};

#[derive(Debug, Deserialize)]
struct Snapshot {
    schema_version: u32,
    balances: Vec<BalanceRow>,
}
#[derive(Debug, Deserialize)]
struct BalanceRow {
    exchange: String,
    asset: String,
    total: Decimal,
    available: Decimal,
    #[serde(default)]
    reserved: Decimal,
    #[serde(default)]
    in_flight: Decimal,
    #[serde(default = "default_class")]
    classification: String,
}
fn default_class() -> String {
    "trading".into()
}
#[derive(Debug, Serialize)]
struct RowReport {
    exchange: String,
    asset: String,
    total: Decimal,
    available: Decimal,
    reserved: Decimal,
    in_flight: Decimal,
    classification: String,
}
#[derive(Debug, Serialize)]
struct Report {
    generated_at_utc: String,
    source: String,
    account_count: usize,
    asset_count: usize,
    trading_available_by_exchange: BTreeMap<String, BTreeMap<String, Decimal>>,
    excluded_assets: Vec<String>,
    balances: Vec<RowReport>,
    notes: Vec<String>,
}
fn venue(s: &str) -> String {
    match s.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        x => x.replace(' ', "").replace('.', ""),
    }
}
fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_| ".".into()));
    let input = root.join("config/inventory_import.json");
    let snapshot: Snapshot = serde_json::from_slice(
        &fs::read(&input).with_context(|| format!("read {}", input.display()))?,
    )?;
    if snapshot.schema_version != 1 {
        bail!("unsupported inventory snapshot schema");
    }
    if snapshot.balances.is_empty() {
        bail!("inventory snapshot contains no balances");
    }
    let mut treasury = arb14_exchange_sweep::engine::treasury::Treasury::default();
    let mut report=Report{generated_at_utc:Utc::now().to_rfc3339(),source:input.display().to_string(),
  account_count:0,asset_count:0,trading_available_by_exchange:BTreeMap::new(),excluded_assets:Vec::new(),balances:Vec::new(),
  notes:vec!["Balances are only as current as the supplied exchange snapshot.".into(),
   "This importer does not call authenticated exchange APIs; use read-only API export/adapters before live trading.".into()]};
    let mut exchanges = std::collections::BTreeSet::new();
    let mut assets = std::collections::BTreeSet::new();
    for row in snapshot.balances {
        if row.asset.trim().is_empty()
            || row.total < Decimal::ZERO
            || row.available < Decimal::ZERO
            || row.reserved < Decimal::ZERO
            || row.in_flight < Decimal::ZERO
            || row.available + row.reserved + row.in_flight > row.total
        {
            bail!("invalid balance for {} {}", row.exchange, row.asset);
        }
        if !matches!(
            row.classification.as_str(),
            "trading" | "reserved" | "excluded"
        ) {
            bail!(
                "invalid classification {} for {} {}",
                row.classification,
                row.exchange,
                row.asset
            );
        }
        let ex = venue(&row.exchange);
        let asset = row.asset.to_ascii_uppercase();
        let usable = if row.classification == "trading" {
            row.available
        } else {
            Decimal::ZERO
        };
        if row.classification == "excluded" {
            report.excluded_assets.push(format!("{ex}|{asset}"));
        }
        report
            .trading_available_by_exchange
            .entry(ex.clone())
            .or_default()
            .insert(asset.clone(), usable);
        treasury.balances.insert(
            format!("{ex}|{asset}"),
            arb14_exchange_sweep::engine::treasury::Balance {
                total: row.total,
                available: usable,
                reserved: row.reserved,
                in_flight: row.in_flight,
                updated_at_ms: Utc::now().timestamp_millis(),
            },
        );
        report.balances.push(RowReport {
            exchange: ex.clone(),
            asset: asset.clone(),
            total: row.total,
            available: usable,
            reserved: row.reserved,
            in_flight: row.in_flight,
            classification: row.classification,
        });
        exchanges.insert(ex);
        assets.insert(asset);
    }
    report.account_count = exchanges.len();
    report.asset_count = assets.len();
    let data = root.join("data/inventory");
    fs::create_dir_all(&data)?;
    fs::write(
        data.join("treasury.json"),
        serde_json::to_vec_pretty(&treasury)?,
    )?;
    fs::write(
        data.join("inventory_report.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!(
        "Inventory assessment: {} exchanges, {} assets",
        report.account_count, report.asset_count
    );
    for (ex, balances) in &report.trading_available_by_exchange {
        let summary = balances
            .iter()
            .filter(|(_, v)| **v > Decimal::ZERO)
            .map(|(a, v)| format!("{a}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!("  {ex}: {summary}");
    }
    println!("Wrote data/inventory/treasury.json and inventory_report.json");
    Ok(())
}
