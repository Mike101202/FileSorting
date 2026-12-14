use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

const FIAT: &[&str] = &[
    "USD", "AUD", "NZD", "EUR", "GBP", "CAD", "CHF", "JPY", "SGD", "HKD", "KRW", "TRY", "BRL",
    "PLN", "MXN", "ZAR", "AED", "SAR", "RUB", "UAH", "VND", "IDR", "PHP", "NGN", "ARS", "COP",
    "CZK", "HUF", "RON", "BGN", "DKK", "NOK", "SEK", "THB", "ILS", "TWD", "INR", "PKR", "KZT",
    "GEL", "MAD", "CLP", "PEN", "UYU", "BDT", "LKR", "KES", "EGP",
];

const KRAKEN_FIAT: &[&str] = &["ZUSD", "ZEUR", "ZAUD", "ZGBP", "ZCAD", "ZJPY", "ZCHF"];

const STABLECOINS: &[&str] = &[
    "USDT", "USDC", "USDE", "USDS", "USDD", "DAI", "FDUSD", "TUSD", "BUSD", "USDP", "GUSD",
    "PYUSD", "EURC", "RLUSD", "USD1", "LUSD", "FRAX", "CRVUSD", "USDG", "USTC", "USDT0", "USDC.E",
    "USDT.E", "USDCET", "USDTET",
];

fn is_fiat(exchange: &str, code: &str) -> bool {
    FIAT.contains(&code) || (exchange == "Kraken" && KRAKEN_FIAT.contains(&code))
}

fn is_stablecoin(code: &str) -> bool {
    STABLECOINS.contains(&code)
}

fn main() -> Result<()> {
    let input = Path::new("normalized_market_data/markets.jsonl");
    let output = Path::new("normalized_market_data/market_eligibility.jsonl");
    let report = Path::new("normalized_market_data/market_eligibility_report.json");

    let reader = BufReader::new(File::open(input).context("Cannot open markets.jsonl")?);

    let mut out = File::create(output)?;
    let mut counts: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();

    let mut totals: BTreeMap<String, usize> = BTreeMap::new();

    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }

        let market: Value = serde_json::from_str(&line)?;
        let exchange = market["exchange"].as_str().unwrap_or("UNKNOWN");
        let base = market["base_asset_code"].as_str().unwrap_or("");
        let quote = market["quote_asset_code"].as_str().unwrap_or("");
        let market_type = market["market_type"].as_str().unwrap_or("");
        let tradable = market["tradable"].as_bool();

        let category;
        let eligible;
        let reason;

        if market_type != "spot" {
            category = "non_spot_or_non_tradable";
            eligible = false;
            reason = "Not a spot market";
        } else if tradable != Some(true) {
            category = if tradable.is_none() {
                "unknown_status"
            } else {
                "non_spot_or_non_tradable"
            };
            eligible = false;
            reason = "Market is not confirmed tradable";
        } else if is_fiat(exchange, base) || is_fiat(exchange, quote) {
            category = "fiat_involved";
            eligible = false;
            reason = "At least one asset is classified as fiat";
        } else if is_stablecoin(base) || is_stablecoin(quote) {
            category = "stablecoin_involved";
            eligible = true;
            reason = "Non-fiat candidate involving a recognised stablecoin";
        } else {
            category = "non_fiat_candidate_unverified";
            eligible = true;
            reason = "Neither asset is on the fiat list; identity not independently verified";
        }

        *totals.entry("all_markets".into()).or_default() += 1;
        *counts
            .entry(exchange.into())
            .or_default()
            .entry(category.into())
            .or_default() += 1;
        *totals.entry(category.into()).or_default() += 1;

        let record = json!({
            "exchange": exchange,
            "native_symbol": market["native_symbol"],
            "base_asset_code": base,
            "quote_asset_code": quote,
            "market_type": market_type,
            "tradable": tradable,
            "category": category,
            "eligible_candidate": eligible,
            "reason": reason
        });

        writeln!(out, "{}", serde_json::to_string(&record)?)?;
    }

    let result = json!({
        "classification_note":
            "Candidate classification only. Non-fiat assets are not independently identity-verified.",
        "totals": totals,
        "by_exchange": counts
    });

    fs::write(report, serde_json::to_string_pretty(&result)?)?;

    println!("MARKET ELIGIBILITY REPORT");
    println!("=========================");
    for (category, count) in &totals {
        println!("{:38} {}", category, count);
    }

    println!("\nBY EXCHANGE");
    for (exchange, categories) in &counts {
        let total: usize = categories.values().sum();
        let eligible: usize = categories
            .iter()
            .filter(|(k, _)| *k == "stablecoin_involved" || *k == "non_fiat_candidate_unverified")
            .map(|(_, v)| *v)
            .sum();

        println!(
            "{:16} total {:5}  candidate {:5}",
            exchange, total, eligible
        );

        for (category, count) in categories {
            println!("    {:36} {}", category, count);
        }
    }

    println!("\nFiles written:");
    println!("  {}", output.display());
    println!("  {}", report.display());

    Ok(())
}
