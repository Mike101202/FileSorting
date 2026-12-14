use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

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
    let external = Path::new("market_catalogues/external");
    let normalized = Path::new("normalized_market_data");

    let coins_path = external.join("coinpaprika_coins_20261213_203454.json");
    let contracts_path = external.join("coinpaprika_contracts_all_20261213_203708.jsonl");
    let matches_path = normalized.join("cross_exchange_ticker_matches.jsonl");

    let output_path = normalized.join("coinpaprika_ticker_reference_matches.jsonl");
    let summary_path = normalized.join("coinpaprika_matching_report.json");

    println!("Loading CoinPaprika coin catalogue...");
    let coins: Vec<Value> = serde_json::from_reader(File::open(&coins_path)?)?;

    println!("Loading contract registry...");
    let contract_records = read_jsonl(&contracts_path)?;

    println!("Loading exchange ticker matches...");
    let exchange_matches = read_jsonl(&matches_path)?;

    // Group CoinPaprika records by uppercase ticker.
    let mut coins_by_symbol: BTreeMap<String, Vec<Value>> = BTreeMap::new();

    for coin in &coins {
        let symbol = coin["symbol"].as_str().unwrap_or("").trim().to_uppercase();

        if !symbol.is_empty() {
            coins_by_symbol
                .entry(symbol)
                .or_default()
                .push(coin.clone());
        }
    }

    // Attach contract records to their CoinPaprika coin IDs.
    let mut contracts_by_coin: BTreeMap<String, Vec<Value>> = BTreeMap::new();

    for contract in &contract_records {
        let id = contract["id"].as_str().unwrap_or("");
        if !id.is_empty() {
            contracts_by_coin
                .entry(id.to_string())
                .or_default()
                .push(contract.clone());
        }
    }

    let mut output = File::create(&output_path)?;

    let mut unique_reference = 0usize;
    let mut ambiguous_reference = 0usize;
    let mut no_active_reference = 0usize;
    let mut inactive_only = 0usize;
    let mut active_contracts_attached = 0usize;

    for exchange_match in &exchange_matches {
        let symbol = exchange_match["candidate_ticker"]
            .as_str()
            .unwrap_or("")
            .to_uppercase();

        let exchange_count = exchange_match["exchange_count"].as_u64().unwrap_or(0);

        let candidates = coins_by_symbol.get(&symbol).cloned().unwrap_or_default();

        let active: Vec<Value> = candidates
            .iter()
            .filter(|coin| coin["is_active"].as_bool() == Some(true))
            .cloned()
            .collect();

        let inactive_count = candidates.len() - active.len();

        let status = match active.len() {
            0 if inactive_count > 0 => {
                inactive_only += 1;
                "inactive_reference_only"
            }
            0 => {
                no_active_reference += 1;
                "no_active_reference"
            }
            1 => {
                unique_reference += 1;
                "unique_active_reference_candidate"
            }
            _ => {
                ambiguous_reference += 1;
                "ambiguous_active_symbol"
            }
        };

        let mut reference_candidates = Vec::new();

        for coin in &active {
            let id = coin["id"].as_str().unwrap_or("");
            let contracts = contracts_by_coin.get(id).cloned().unwrap_or_default();

            let active_contracts: Vec<Value> = contracts
                .iter()
                .filter(|c| c["active"].as_bool() == Some(true))
                .map(|c| {
                    json!({
                        "platform_id": c["platform_id"],
                        "address": c["address"],
                        "contract_type": c["type"]
                    })
                })
                .collect();

            active_contracts_attached += active_contracts.len();

            reference_candidates.push(json!({
                "coinpaprika_id": id,
                "name": coin["name"],
                "symbol": coin["symbol"],
                "type": coin["type"],
                "rank": coin["rank"],
                "active_contract_count": active_contracts.len(),
                "active_contracts": active_contracts,
                "identity_confidence":
                    "reference_candidate_not_exchange_verified"
            }));
        }

        let record = json!({
            "candidate_ticker": symbol,
            "exchange_count": exchange_count,
            "exchange_asset_codes": exchange_match["exchange_asset_codes"],
            "coinpaprika_record_count": candidates.len(),
            "active_coinpaprika_record_count": active.len(),
            "inactive_coinpaprika_record_count": inactive_count,
            "reference_match_status": status,
            "reference_candidates": reference_candidates,
            "exchange_identity_verified": false,
            "warning":
                "Ticker/reference matching does not prove that exchange-listed assets use the same underlying contract."
        });

        writeln!(output, "{}", serde_json::to_string(&record)?)?;
    }

    let summary = json!({
        "exchange_ticker_groups_processed": exchange_matches.len(),
        "unique_active_reference_candidates": unique_reference,
        "ambiguous_active_symbols": ambiguous_reference,
        "no_active_reference": no_active_reference,
        "inactive_reference_only": inactive_only,
        "active_contract_records_attached": active_contracts_attached,
        "contract_registry_records_loaded": contract_records.len(),
        "identity_verification_completed": false,
        "important_note":
            "A unique active CoinPaprika symbol is a reference candidate only. Exchange contract identity has not been proven.",
        "output": output_path.display().to_string()
    });

    std::fs::write(&summary_path, serde_json::to_string_pretty(&summary)?)?;

    println!();
    println!("COINPAPRIKA ASSET MATCHING REPORT");
    println!("=================================");
    println!(
        "Exchange ticker groups:          {}",
        exchange_matches.len()
    );
    println!("Unique active reference:         {}", unique_reference);
    println!("Ambiguous active symbols:        {}", ambiguous_reference);
    println!("No active reference:             {}", no_active_reference);
    println!("Inactive reference only:         {}", inactive_only);
    println!(
        "Active contracts attached:       {}",
        active_contracts_attached
    );
    println!(
        "Contract records loaded:         {}",
        contract_records.len()
    );

    println!();
    println!("Files written:");
    println!("  {}", output_path.display());
    println!("  {}", summary_path.display());

    Ok(())
}
