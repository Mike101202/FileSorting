use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

#[derive(Default)]
struct AssetStats {
    base_markets: usize,
    quote_markets: usize,
    candidate_markets: usize,
}

fn read_jsonl(path: &Path) -> Result<Vec<Value>> {
    let file = File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;

    let reader = BufReader::new(file);
    let mut records = Vec::new();

    for line in reader.lines() {
        let line = line?;
        if !line.trim().is_empty() {
            records.push(serde_json::from_str(&line)?);
        }
    }

    Ok(records)
}

fn main() -> Result<()> {
    let data_dir = Path::new("normalized_market_data");

    let eligibility_path = data_dir.join("market_eligibility.jsonl");
    let aliases_path = data_dir.join("kraken_asset_aliases.jsonl");

    let inventory_path = data_dir.join("asset_identity_inventory.jsonl");
    let matches_path = data_dir.join("cross_exchange_ticker_matches.jsonl");
    let report_path = data_dir.join("asset_identity_report.json");

    // Load Kraken exchange-code -> display-code aliases.
    // Only accept a single display code explicitly marked unambiguous.
    let alias_records = read_jsonl(&aliases_path)?;

    let mut kraken_aliases: BTreeMap<String, String> = BTreeMap::new();

    for alias in &alias_records {
        let code = alias["exchange_asset_code"].as_str().unwrap_or("");

        let status = alias["mapping_status"].as_str().unwrap_or("");

        let display_codes = alias["exchange_display_codes"].as_array();

        if status == "unambiguous" {
            if let Some(codes) = display_codes {
                if codes.len() == 1 {
                    if let Some(display_code) = codes[0].as_str() {
                        if !code.is_empty() && !display_code.is_empty() {
                            kraken_aliases.insert(code.to_string(), display_code.to_string());
                        }
                    }
                }
            }
        }
    }

    // Key: (exchange, original exchange asset code).
    let mut assets: BTreeMap<(String, String), AssetStats> = BTreeMap::new();

    // Key: candidate display ticker.
    // Values preserve each exchange's original codes.
    let mut ticker_groups: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();

    let mut eligible_markets = 0usize;
    let mut rejected_markets = 0usize;

    let eligibility_records = read_jsonl(&eligibility_path)?;

    for market in &eligibility_records {
        let eligible = market["eligible_candidate"].as_bool().unwrap_or(false);

        if !eligible {
            rejected_markets += 1;
            continue;
        }

        eligible_markets += 1;

        let exchange = market["exchange"].as_str().unwrap_or("UNKNOWN").to_string();

        let base = market["base_asset_code"].as_str().unwrap_or("");

        let quote = market["quote_asset_code"].as_str().unwrap_or("");

        for (code, is_base) in [(base, true), (quote, false)] {
            if code.is_empty() {
                continue;
            }

            let key = (exchange.clone(), code.to_string());
            let stats = assets.entry(key).or_default();

            stats.candidate_markets += 1;

            if is_base {
                stats.base_markets += 1;
            } else {
                stats.quote_markets += 1;
            }

            // Kraken aliases are display-code normalization only.
            // They do not establish canonical asset identity.
            let candidate_symbol = if exchange == "Kraken" {
                kraken_aliases
                    .get(code)
                    .cloned()
                    .unwrap_or_else(|| code.to_string())
            } else {
                code.to_string()
            };

            ticker_groups
                .entry(candidate_symbol)
                .or_default()
                .entry(exchange.clone())
                .or_default()
                .insert(code.to_string());
        }
    }

    // Write one record per exchange-specific asset code.
    let mut inventory_file = File::create(&inventory_path)?;

    for ((exchange, code), stats) in &assets {
        let alias_applied = exchange == "Kraken" && kraken_aliases.contains_key(code);

        let candidate_symbol = if alias_applied {
            kraken_aliases.get(code).unwrap().clone()
        } else {
            code.clone()
        };

        let record = json!({
            "exchange": exchange,
            "exchange_asset_code": code,
            "candidate_ticker": candidate_symbol,
            "kraken_display_alias_applied": alias_applied,
            "base_market_count": stats.base_markets,
            "quote_market_count": stats.quote_markets,
            "candidate_market_count": stats.candidate_markets,
            "canonical_asset_id": null,
            "classification": "ticker_candidate_unverified",
            "identity_confidence": "unverified"
        });

        writeln!(inventory_file, "{}", serde_json::to_string(&record)?)?;
    }

    // Write ticker groups occurring on multiple exchanges.
    let mut matches_file = File::create(&matches_path)?;

    let mut multi_exchange_symbols = 0usize;
    let mut multi_exchange_asset_codes = 0usize;

    for (symbol, exchanges) in &ticker_groups {
        if exchanges.len() < 2 {
            continue;
        }

        multi_exchange_symbols += 1;

        for codes in exchanges.values() {
            multi_exchange_asset_codes += codes.len();
        }

        let exchange_count = exchanges.len();

        let record = json!({
            "candidate_ticker": symbol,
            "exchange_count": exchange_count,
            "exchange_asset_codes": exchanges,
            "match_status": "ticker_match_unverified",
            "canonical_asset_id": null,
            "identity_confidence": "unverified",
            "warning":
                "Matching ticker does not prove identical underlying asset"
        });

        writeln!(matches_file, "{}", serde_json::to_string(&record)?)?;
    }

    let unique_candidate_symbols = ticker_groups.len();

    let summary = json!({
        "input": "market_eligibility.jsonl",
        "eligible_markets_processed": eligible_markets,
        "ineligible_markets_skipped": rejected_markets,
        "exchange_asset_records": assets.len(),
        "unique_candidate_tickers": unique_candidate_symbols,
        "tickers_on_multiple_exchanges": multi_exchange_symbols,
        "exchange_asset_codes_in_multi_exchange_groups":
            multi_exchange_asset_codes,
        "kraken_aliases_loaded": kraken_aliases.len(),
        "identity_verification_completed": false,
        "classification_note":
            "All matches are discovery candidates only. No ticker match is treated as verified asset identity.",
        "files": {
            "inventory": inventory_path.display().to_string(),
            "cross_exchange_matches": matches_path.display().to_string()
        }
    });

    std::fs::write(&report_path, serde_json::to_string_pretty(&summary)?)?;

    println!();
    println!("CROSS-EXCHANGE ASSET IDENTITY REPORT");
    println!("===================================");
    println!("Eligible markets processed:       {}", eligible_markets);
    println!("Ineligible markets skipped:       {}", rejected_markets);
    println!("Exchange asset records:           {}", assets.len());
    println!(
        "Unique candidate tickers:         {}",
        unique_candidate_symbols
    );
    println!(
        "Tickers on multiple exchanges:    {}",
        multi_exchange_symbols
    );
    println!(
        "Codes in multi-exchange groups:   {}",
        multi_exchange_asset_codes
    );
    println!("Kraken aliases loaded:            {}", kraken_aliases.len());

    println!();
    println!("Files written:");
    println!("  {}", inventory_path.display());
    println!("  {}", matches_path.display());
    println!("  {}", report_path.display());

    println!();
    println!("IMPORTANT: Ticker matches are NOT verified asset identities.");

    Ok(())
}
