use anyhow::{Context, Result};
use chrono::Utc;
use reqwest::Client;
use serde::Serialize;
use serde_json::{Map, Value};
use std::fs;

struct Source {
    exchange: &'static str,
    endpoint: Option<&'static str>,
    access: &'static str,
    note: &'static str,
}

#[derive(Serialize)]
struct AssetRecord {
    exchange: String,
    source_endpoint: String,
    collected_at: String,
    record_path: String,
    asset_code: Option<String>,
    name: Option<String>,
    network: Option<String>,
    contract_address: Option<String>,
    chain_id: Option<String>,
    deposit_enabled: Option<String>,
    withdraw_enabled: Option<String>,
    raw_record: Value,
}

#[derive(Serialize)]
struct SourceReport {
    exchange: String,
    endpoint: Option<String>,
    access: String,
    status: String,
    http_status: Option<u16>,
    records_extracted: usize,
    raw_file: Option<String>,
    error: Option<String>,
    note: String,
}

fn sources() -> Vec<Source> {
    vec![
        Source {
            exchange: "Binance",
            endpoint: None,
            access: "authenticated",
            note: "Detailed capital configuration endpoint requires signed API access.",
        },
        Source {
            exchange: "Bybit",
            endpoint: None,
            access: "authenticated",
            note: "Coin information and chain contracts require authenticated API access.",
        },
        Source {
            exchange: "Bitstamp",
            endpoint: Some("https://www.bitstamp.net/api/v2/currencies/"),
            access: "public",
            note: "Public currency list.",
        },
        Source {
            exchange: "CoinJar",
            endpoint: Some("https://api.exchange.coinjar.com/products"),
            access: "public",
            note: "Public products include nested base and counter currency metadata.",
        },
        Source {
            exchange: "Bitget",
            endpoint: Some("https://api.bitget.com/api/v2/spot/public/coins"),
            access: "public",
            note: "Public spot coin metadata endpoint; response availability will be tested.",
        },
        Source {
            exchange: "Coinbase",
            endpoint: Some("https://api.exchange.coinbase.com/currencies"),
            access: "public",
            note: "Public Exchange currency list.",
        },
        Source {
            exchange: "OKX",
            endpoint: None,
            access: "authenticated",
            note: "Detailed asset currency/network endpoint requires authenticated access.",
        },
        Source {
            exchange: "Kraken",
            endpoint: Some("https://api.kraken.com/0/public/Assets"),
            access: "public",
            note: "Public asset metadata and aliases.",
        },
        Source {
            exchange: "MEXC",
            endpoint: Some("https://api.mexc.com/api/v3/exchangeInfo"),
            access: "public",
            note: "Public spot exchangeInfo includes base assets, fullName where supplied, and contract metadata fields; it does not expose withdrawal network configuration.",
        },
        Source {
            exchange: "Gate.io",
            endpoint: Some("https://api.gateio.ws/api/v4/spot/currencies"),
            access: "public",
            note: "Public spot currency metadata.",
        },
        Source {
            exchange: "KuCoin",
            endpoint: Some("https://api.kucoin.com/api/v3/currencies"),
            access: "public",
            note: "Public all-currencies endpoint.",
        },
        Source {
            exchange: "Crypto.com",
            endpoint: Some("https://api.crypto.com/exchange/v1/public/get-instruments"),
            access: "public",
            note: "Public instrument catalogue; normalizer extracts spot base/quote currencies only. Wallet network and deposit/withdraw metadata remain private.",
        },
        Source {
            exchange: "BTC Markets",
            endpoint: Some("https://api.btcmarkets.net/v3/assets"),
            access: "public",
            note: "Public asset metadata endpoint; response availability will be tested.",
        },
    ]
}

fn string_value(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn find_field(object: &Map<String, Value>, names: &[&str]) -> Option<String> {
    for wanted in names {
        for (key, value) in object {
            if key.eq_ignore_ascii_case(wanted) {
                if let Some(s) = string_value(value) {
                    return Some(s);
                }
            }
        }
    }
    None
}

fn walk_records(
    value: &Value,
    path: &str,
    inherited_code: Option<String>,
    exchange: &str,
    endpoint: &str,
    collected_at: &str,
    output: &mut Vec<AssetRecord>,
) {
    match value {
        Value::Object(object) => {
            let local_code = find_field(
                object,
                &[
                    "currency",
                    "assetName",
                    "coin",
                    "asset",
                    "iso_code",
                    "symbol",
                    "baseCoin",
                    "baseAsset",
                    "code",
                ],
            );

            let code = local_code.or(inherited_code);

            let name = find_field(
                object,
                &[
                    "fullName",
                    "assetFullName",
                    "full_name",
                    "base_name",
                    "currency_name",
                    "name",
                    "Name",
                ],
            );

            let network = find_field(
                object,
                &["network", "chain", "chainName", "chainType", "netWork"],
            );

            let contract = find_field(
                object,
                &["contractAddress", "contract_address", "contract", "address"],
            );

            let chain_id = find_field(object, &["chainId", "chain_id", "networkId", "network_id"]);

            let deposit = find_field(
                object,
                &["depositEnable", "deposit_enabled", "depositStatus"],
            );

            let withdraw = find_field(
                object,
                &["withdrawEnable", "withdraw_enabled", "withdrawStatus"],
            );

            // Some APIs, notably Kraken, use the asset code as an object key.
            let path_code = path.rsplit('.').next().and_then(|part| {
                if part.chars().all(|c| c.is_ascii_digit()) {
                    None
                } else {
                    Some(part.to_string())
                }
            });

            let code = code.or_else(|| {
                if name.is_some()
                    || network.is_some()
                    || contract.is_some()
                    || object.contains_key("status")
                {
                    path_code
                } else {
                    None
                }
            });

            // Preserve currency-level and network-level objects.
            if code.is_some()
                && (name.is_some()
                    || network.is_some()
                    || contract.is_some()
                    || deposit.is_some()
                    || withdraw.is_some()
                    || object.contains_key("status"))
            {
                output.push(AssetRecord {
                    exchange: exchange.to_string(),
                    source_endpoint: endpoint.to_string(),
                    collected_at: collected_at.to_string(),
                    record_path: path.to_string(),
                    asset_code: code.clone(),
                    name,
                    network,
                    contract_address: contract,
                    chain_id,
                    deposit_enabled: deposit,
                    withdraw_enabled: withdraw,
                    raw_record: value.clone(),
                });
            }

            for (key, child) in object {
                let child_path = format!("{}.{}", path, key);
                walk_records(
                    child,
                    &child_path,
                    code.clone(),
                    exchange,
                    endpoint,
                    collected_at,
                    output,
                );
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                let child_path = format!("{}[{}]", path, index);
                walk_records(
                    child,
                    &child_path,
                    inherited_code.clone(),
                    exchange,
                    endpoint,
                    collected_at,
                    output,
                );
            }
        }
        _ => {}
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let timestamp = Utc::now().format("%Y%m%d_%H%M%S").to_string();
    let collected_at = Utc::now().to_rfc3339();

    fs::create_dir_all("asset_metadata/raw")?;

    let client = Client::builder()
        .user_agent("arb14-asset-metadata-collector/0.1")
        .timeout(std::time::Duration::from_secs(25))
        .build()?;

    let mut all_records: Vec<AssetRecord> = Vec::new();
    let mut reports: Vec<SourceReport> = Vec::new();

    println!();
    println!("ARBITRAGE ASSET METADATA COLLECTOR");
    println!("=================================");
    println!();

    for source in sources() {
        println!("{:<18} ", source.exchange);

        let Some(endpoint) = source.endpoint else {
            println!("  DEFERRED: {}", source.access);

            reports.push(SourceReport {
                exchange: source.exchange.to_string(),
                endpoint: None,
                access: source.access.to_string(),
                status: "deferred".to_string(),
                http_status: None,
                records_extracted: 0,
                raw_file: None,
                error: None,
                note: source.note.to_string(),
            });

            continue;
        };

        match client.get(endpoint).send().await {
            Ok(response) => {
                let status = response.status();
                let status_code = status.as_u16();

                match response.bytes().await {
                    Ok(body) => {
                        let slug = source
                            .exchange
                            .to_lowercase()
                            .replace(' ', "_")
                            .replace('.', "");

                        let raw_path = format!("asset_metadata/raw/{}_{}.json", slug, timestamp);

                        fs::write(&raw_path, &body)
                            .with_context(|| format!("Writing {}", raw_path))?;

                        if !status.is_success() {
                            println!("  HTTP ERROR: {}", status_code);

                            reports.push(SourceReport {
                                exchange: source.exchange.to_string(),
                                endpoint: Some(endpoint.to_string()),
                                access: source.access.to_string(),
                                status: "http_error".to_string(),
                                http_status: Some(status_code),
                                records_extracted: 0,
                                raw_file: Some(raw_path),
                                error: Some(
                                    String::from_utf8_lossy(&body).chars().take(500).collect(),
                                ),
                                note: source.note.to_string(),
                            });

                            continue;
                        }

                        match serde_json::from_slice::<Value>(&body) {
                            Ok(json) => {
                                let mut records = Vec::new();

                                walk_records(
                                    &json,
                                    "$",
                                    None,
                                    source.exchange,
                                    endpoint,
                                    &collected_at,
                                    &mut records,
                                );

                                let count = records.len();
                                all_records.extend(records);

                                println!("  OK: HTTP {} | {} records", status_code, count);

                                reports.push(SourceReport {
                                    exchange: source.exchange.to_string(),
                                    endpoint: Some(endpoint.to_string()),
                                    access: source.access.to_string(),
                                    status: "success".to_string(),
                                    http_status: Some(status_code),
                                    records_extracted: count,
                                    raw_file: Some(raw_path),
                                    error: None,
                                    note: source.note.to_string(),
                                });
                            }
                            Err(error) => {
                                println!("  JSON ERROR: {}", error);

                                reports.push(SourceReport {
                                    exchange: source.exchange.to_string(),
                                    endpoint: Some(endpoint.to_string()),
                                    access: source.access.to_string(),
                                    status: "json_error".to_string(),
                                    http_status: Some(status_code),
                                    records_extracted: 0,
                                    raw_file: Some(raw_path),
                                    error: Some(error.to_string()),
                                    note: source.note.to_string(),
                                });
                            }
                        }
                    }
                    Err(error) => {
                        println!("  BODY ERROR: {}", error);

                        reports.push(SourceReport {
                            exchange: source.exchange.to_string(),
                            endpoint: Some(endpoint.to_string()),
                            access: source.access.to_string(),
                            status: "body_error".to_string(),
                            http_status: Some(status_code),
                            records_extracted: 0,
                            raw_file: None,
                            error: Some(error.to_string()),
                            note: source.note.to_string(),
                        });
                    }
                }
            }
            Err(error) => {
                println!("  REQUEST ERROR: {}", error);

                reports.push(SourceReport {
                    exchange: source.exchange.to_string(),
                    endpoint: Some(endpoint.to_string()),
                    access: source.access.to_string(),
                    status: "request_error".to_string(),
                    http_status: None,
                    records_extracted: 0,
                    raw_file: None,
                    error: Some(error.to_string()),
                    note: source.note.to_string(),
                });
            }
        }

        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    }

    let records_path = format!("asset_metadata/asset_metadata_{}.jsonl", timestamp);

    let mut output = String::new();

    for record in &all_records {
        output.push_str(&serde_json::to_string(record)?);
        output.push('\n');
    }

    fs::write(&records_path, output)?;

    let report_path = format!("asset_metadata/collection_report_{}.json", timestamp);

    fs::write(&report_path, serde_json::to_vec_pretty(&reports)?)?;

    let successful = reports.iter().filter(|r| r.status == "success").count();
    let deferred = reports.iter().filter(|r| r.status == "deferred").count();
    let failed = reports
        .iter()
        .filter(|r| {
            r.status == "http_error"
                || r.status == "json_error"
                || r.status == "request_error"
                || r.status == "body_error"
        })
        .count();

    println!();
    println!("COLLECTION SUMMARY");
    println!("------------------");
    println!("Exchanges configured:  {}", reports.len());
    println!("Successful sources:    {}", successful);
    println!("Deferred sources:      {}", deferred);
    println!("Failed sources:        {}", failed);
    println!("Records extracted:     {}", all_records.len());
    println!();
    println!("Records: {}", records_path);
    println!("Report:  {}", report_path);
    println!();

    Ok(())
}
