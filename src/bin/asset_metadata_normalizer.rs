use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, path::{Path, PathBuf}};

fn default_evidence_records() -> usize {
    1
}

fn default_source_file() -> String {
    "legacy_snapshot".to_string()
}

#[derive(Serialize, serde::Deserialize)]
struct Asset {
    exchange: String,
    asset_code: String,
    name: Option<String>,
    status: Option<String>,
    #[serde(default = "default_evidence_records")]
    evidence_records: usize,
    #[serde(default = "default_source_file")]
    source_file: String,
}

#[derive(Serialize, serde::Deserialize)]
struct Network {
    exchange: String,
    asset_code: String,
    network_code: Option<String>,
    network_name: Option<String>,
    contract_address: Option<String>,
    deposit_enabled: Option<String>,
    withdraw_enabled: Option<String>,
    #[serde(default = "default_source_file")]
    source_file: String,
    raw_record: Value,
}

fn get(v: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(x) = v.get(*key) {
            let s = match x {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                Value::Bool(b) => Some(b.to_string()),
                _ => None,
            };
            if s.as_ref().is_some_and(|s| !s.trim().is_empty()) {
                return s;
            }
        }
    }
    None
}

fn latest_raw(root: &Path, prefix: &str) -> Result<Option<String>> {
    let directory = root.join("asset_metadata/raw");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut files: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            (name.starts_with(prefix) && name.ends_with(".json")).then_some(name)
        })
        .collect();

    files.sort();
    Ok(files
        .pop()
        .map(|name| format!("asset_metadata/raw/{name}")))
}

fn load(root: &Path, path: &str) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(root.join(path))?)?)
}

fn records(root: &Value) -> Vec<Value> {
    if let Some(a) = root.as_array() {
        return a.clone();
    }
    if let Some(a) = root.get("data").and_then(Value::as_array) {
        return a.clone();
    }
    if let Some(a) = root
        .get("result")
        .and_then(|v| v.get("data"))
        .and_then(Value::as_array)
    {
        return a.clone();
    }
    // MEXC exchangeInfo is a root object with a "symbols" array.
    if let Some(a) = root.get("symbols").and_then(Value::as_array) {
        return a.clone();
    }
    Vec::new()
}

fn add_asset(
    assets: &mut BTreeMap<(String, String), Asset>,
    exchange: &str,
    code: Option<String>,
    name: Option<String>,
    status: Option<String>,
    source: &str,
) -> Option<String> {
    let code = code?.trim().to_uppercase();
    if code.is_empty() {
        return None;
    }

    let key = (exchange.to_string(), code.clone());

    assets
        .entry(key)
        .and_modify(|a| {
            a.evidence_records += 1;
            if a.name.is_none() {
                a.name = name.clone();
            }
            if a.status.is_none() {
                a.status = status.clone();
            }
        })
        .or_insert(Asset {
            exchange: exchange.to_string(),
            asset_code: code.clone(),
            name,
            status,
            evidence_records: 1,
            source_file: source.to_string(),
        });

    Some(code)
}

fn add_network(
    networks: &mut BTreeMap<String, Network>,
    exchange: &str,
    code: &str,
    row: &Value,
    source: &str,
) {
    let network_code = get(
        row,
        &[
            "chain",
            "chainId",
            "chain_id",
            "chainName",
            "network",
            "network_id",
            "id",
        ],
    );
    let network_name = get(row, &["chainName", "networkName", "network_name", "name"]);
    let contract = get(
        row,
        &["contractAddress", "contract_address", "addr", "contract"],
    );

    if network_code.is_none() && network_name.is_none() && contract.is_none() {
        return;
    }

    let key = format!(
        "{}|{}|{}|{}",
        exchange,
        code,
        network_code.as_deref().unwrap_or(""),
        contract.as_deref().unwrap_or("")
    );

    networks.entry(key).or_insert(Network {
        exchange: exchange.to_string(),
        asset_code: code.to_string(),
        network_code,
        network_name,
        contract_address: contract,
        deposit_enabled: get(
            row,
            &[
                "deposit_enabled",
                "isDepositEnabled",
                "rechargeable",
                "deposit_disabled",
            ],
        ),
        withdraw_enabled: get(
            row,
            &[
                "withdraw_enabled",
                "isWithdrawEnabled",
                "withdrawable",
                "withdraw_disabled",
            ],
        ),
        source_file: source.to_string(),
        raw_record: row.clone(),
    });
}

fn process_rows(
    exchange: &str,
    source: &str,
    rows: &[Value],
    code_keys: &[&str],
    name_keys: &[&str],
    status_keys: &[&str],
    network_keys: &[&str],
    direct_network: bool,
    assets: &mut BTreeMap<(String, String), Asset>,
    networks: &mut BTreeMap<String, Network>,
) -> (usize, usize) {
    let mut accepted = 0;
    let mut rejected = 0;

    for row in rows {
        let code = add_asset(
            assets,
            exchange,
            get(row, code_keys),
            get(row, name_keys),
            get(row, status_keys),
            source,
        );

        let Some(code) = code else {
            rejected += 1;
            continue;
        };
        accepted += 1;

        for key in network_keys {
            if let Some(list) = row.get(*key).and_then(Value::as_array) {
                for network in list {
                    add_network(networks, exchange, &code, network, source);
                }
            }
        }

        if direct_network {
            add_network(networks, exchange, &code, row, source);
        }
    }

    (accepted, rejected)
}


fn normalised_files(root: &Path, prefix: &str) -> Result<Vec<String>> {
    let directory = root.join("asset_metadata/normalised");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            (name.starts_with(prefix) && name.ends_with(".jsonl")).then_some(name)
        })
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    Ok(files.into_iter()
        .map(|name| format!("asset_metadata/normalised/{name}"))
        .collect())
}

fn merge_previous_for_skipped(
    root: &Path,
    skipped: &BTreeSet<String>,
    assets: &mut BTreeMap<(String, String), Asset>,
    networks: &mut BTreeMap<String, Network>,
) -> Result<()> {
    if skipped.is_empty() { return Ok(()); }
    for path in normalised_files(root, "exchange_assets_")? {
        let content = fs::read_to_string(root.join(&path))?;
        for (index, line) in content.lines().enumerate() {
            if line.trim().is_empty() { continue; }
            let row: Asset = serde_json::from_str(line)
                .with_context(|| format!("{} line {} is invalid", path, index + 1))?;
            if skipped.contains(&row.exchange) {
                assets.entry((row.exchange.clone(), row.asset_code.clone())).or_insert(row);
            }
        }
    }
    for path in normalised_files(root, "exchange_networks_")? {
        let content = fs::read_to_string(root.join(&path))?;
        for (index, line) in content.lines().enumerate() {
            if line.trim().is_empty() { continue; }
            let row: Network = serde_json::from_str(line)
                .with_context(|| format!("{} line {} is invalid", path, index + 1))?;
            if skipped.contains(&row.exchange) {
                let key = format!("{}|{}|{}|{}", row.exchange, row.asset_code,
                    row.network_code.as_deref().unwrap_or(""),
                    row.contract_address.as_deref().unwrap_or(""));
                networks.entry(key).or_insert(row);
            }
        }
    }
    Ok(())
}


fn v2_catalogue_files(root: &Path) -> Result<Vec<String>> {
    let directory = root.join("asset_metadata_v2/output");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            (name.starts_with("exchange_catalogue_") && name.ends_with(".jsonl"))
                .then_some(name)
        })
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    Ok(files.into_iter()
        .map(|name| format!("asset_metadata_v2/output/{name}"))
        .collect())
}

fn latest_v2_successful_datasets(
    root: &Path,
    latest_catalogue: &str,
) -> Result<BTreeSet<(String, String)>> {
    let filename = Path::new(latest_catalogue)
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid v2 catalogue filename")?;
    let stamp = filename
        .strip_prefix("exchange_catalogue_")
        .and_then(|name| name.strip_suffix(".jsonl"))
        .context("invalid v2 catalogue timestamp")?;
    let report_path = root.join(format!(
        "asset_metadata_v2/output/collection_report_{stamp}.json"
    ));
    let report = match fs::read_to_string(&report_path) {
        Ok(content) => serde_json::from_str::<Value>(&content)
            .with_context(|| format!("parse v2 collection report {}", report_path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeSet::new());
        }
        Err(error) => return Err(error.into()),
    };
    let mut successful = BTreeSet::new();
    if let Some(rows) = report.as_array() {
        for row in rows {
            if get(row, &["status"]).as_deref() == Some("success")
                && get(row, &["records"])
                    .and_then(|value| value.parse::<usize>().ok())
                    .is_some_and(|count| count > 0)
            {
                if let (Some(exchange), Some(dataset)) =
                    (get(row, &["exchange"]), get(row, &["dataset"]))
                {
                    successful.insert((exchange, dataset.to_ascii_lowercase()));
                }
            }
        }
    }
    Ok(successful)
}

fn add_v2_network(
    networks: &mut BTreeMap<String, Network>,
    exchange: &str,
    code: &str,
    raw: &Value,
    source: &str,
) {
    let chain_id = get(raw, &["chainId", "chain_id"]);
    let network_code = chain_id.clone().or_else(|| {
        get(raw, &["chain", "network", "chainName", "networkName", "network_name"])
    });
    let network_name = get(
        raw,
        &["chainName", "networkName", "network_name", "network", "chain", "name"],
    );
    let contract = get(raw, &["contractAddress", "contract_address", "contract"]);
    if network_code.is_none() && network_name.is_none() && contract.is_none() {
        return;
    }
    let normalised = json!({
        "chain": network_code,
        "chainId": chain_id,
        "chainName": network_name,
        "contractAddress": contract,
        "raw_record": raw
    });
    add_network(networks, exchange, code, &normalised, source);
}

fn add_v2_networks_for_asset(
    networks: &mut BTreeMap<String, Network>,
    exchange: &str,
    code: &str,
    raw: &Value,
    source: &str,
) {
    add_v2_network(networks, exchange, code, raw, source);
    for key in [
        "networks",
        "chains",
        "networkList",
        "chainList",
        "supported_networks",
        "supportedNetworks",
    ] {
        if let Some(array) = raw.get(key).and_then(Value::as_array) {
            for network in array {
                add_v2_network(networks, exchange, code, network, source);
            }
        } else if let Some(object) = raw.get(key).and_then(Value::as_object) {
            for network in object.values() {
                add_v2_network(networks, exchange, code, network, source);
            }
        }
    }
    if let Some(network) = raw.get("network").filter(|value| value.is_object()) {
        add_v2_network(networks, exchange, code, network, source);
    }
}

fn process_v2_catalogue_row(
    row: &Value,
    source: &str,
    assets: &mut BTreeMap<(String, String), Asset>,
    networks: &mut BTreeMap<String, Network>,
) -> (usize, usize) {
    let Some(exchange) = get(row, &["exchange"]) else {
        return (0, 1);
    };
    let dataset = get(row, &["dataset"]).unwrap_or_default().to_ascii_lowercase();
    let raw = row.get("raw_record").unwrap_or(row);
    let source_file = source.to_string();
    let status = get(row, &["status"]);
    // The collector uses plural endpoint names such as "currencies" and
    // "assets". Match the stable stems, not singular whole words.
    let is_asset_dataset = ["asset", "currenc", "coin", "token"]
        .iter()
        .any(|part| dataset.contains(part));

    let mut accepted = 0usize;
    let mut rejected = 0usize;
    let mut seen_codes = BTreeSet::new();
    let asset_code = get(row, &["asset_code"])
        .or_else(|| get(raw, &["asset", "currency", "currencyCode", "coin", "code"]));
    let base_asset = get(row, &["base_asset"]).or_else(|| {
        get(raw, &["baseAsset", "baseCurrency", "baseCcy", "baseCoin", "base_coin", "base"])
    });
    let quote_asset = get(row, &["quote_asset"]).or_else(|| {
        get(raw, &["quoteAsset", "quoteCurrency", "quoteCcy", "quoteCoin", "quote_coin", "quote"])
    });

    if is_asset_dataset {
        if let Some(code) = asset_code
            .as_deref()
            .map(|value| value.trim().to_ascii_uppercase())
            .filter(|value| !value.is_empty())
        {
            seen_codes.insert(code.clone());
            if add_asset(
                assets,
                &exchange,
                Some(code.clone()),
                get(row, &["asset_name"]),
                status.clone(),
                &source_file,
            ).is_some() {
                accepted += 1;
            } else {
                rejected += 1;
            }
            add_v2_networks_for_asset(networks, &exchange, &code, raw, &source_file);
        } else {
            rejected += 1;
        }
    }

    for code in [base_asset, quote_asset].into_iter().flatten() {
        let code = code.trim().to_ascii_uppercase();
        if code.is_empty() || !seen_codes.insert(code.clone()) {
            continue;
        }
        if add_asset(
            assets,
            &exchange,
            Some(code),
            None,
            None,
            &source_file,
        ).is_some() {
            accepted += 1;
        } else {
            rejected += 1;
        }
    }

    // Product APIs such as CoinJar nest currency metadata rather than exposing
    // flat asset rows. Extract those explicit currency objects without treating
    // the product symbol itself as an asset identity.
    for key in [
        "base_currency",
        "counter_currency",
        "baseCurrency",
        "counterCurrency",
    ] {
        if let Some(currency) = raw.get(key).filter(|value| value.is_object()) {
            let code = get(currency, &["iso_code", "code", "symbol", "currency", "id"])
                .map(|value| value.trim().to_ascii_uppercase())
                .filter(|value| !value.is_empty());
            let name = get(currency, &["name", "full_name", "fullName"]);
            if let Some(code) = code {
                if seen_codes.insert(code.clone()) {
                    if add_asset(
                        assets,
                        &exchange,
                        Some(code.clone()),
                        name,
                        None,
                        &source_file,
                    ).is_some() {
                        accepted += 1;
                    }
                }
                add_v2_networks_for_asset(networks, &exchange, &code, currency, &source_file);
            }
        }
    }

    (accepted, rejected)
}

fn process_v2_catalogue(
    root: &Path,
    assets: &mut BTreeMap<(String, String), Asset>,
    networks: &mut BTreeMap<String, Network>,
) -> Result<Value> {
    let files = v2_catalogue_files(root)?;
    let Some(latest_path) = files.first() else {
        return Ok(json!({"status": "skipped_no_v2_catalogue"}));
    };
    let successful_datasets = latest_v2_successful_datasets(root, latest_path)?;
    let mut seen = BTreeSet::new();
    let mut accepted = 0usize;
    let mut rejected = 0usize;
    let mut rows = 0usize;
    for (file_index, path) in files.iter().enumerate() {
        let content = fs::read_to_string(root.join(path))
            .with_context(|| format!("read v2 asset catalogue {}", path))?;
        for (index, line) in content.lines().enumerate() {
            if line.trim().is_empty() { continue; }
            let row: Value = serde_json::from_str(line)
                .with_context(|| format!("{} line {} is invalid JSON", path, index + 1))?;
            let exchange = get(&row, &["exchange"]).unwrap_or_default();
            let dataset = get(&row, &["dataset"]).unwrap_or_default().to_ascii_lowercase();
            // A successful non-empty endpoint in the latest report supersedes
            // older snapshots for that exchange/dataset. Failed or empty
            // endpoints fall back to their most recent prior records.
            if file_index > 0
                && successful_datasets.contains(&(exchange.clone(), dataset.clone()))
            {
                continue;
            }
            let record_key = get(&row, &["record_key"]).unwrap_or_else(|| index.to_string());
            if !seen.insert(format!("{exchange}|{dataset}|{record_key}")) {
                continue;
            }
            let (a, r) = process_v2_catalogue_row(&row, path, assets, networks);
            accepted += a;
            rejected += r;
            rows += 1;
        }
    }
    Ok(json!({
        "latest_source_file": latest_path,
        "historical_files_checked": files.len(),
        "successful_latest_datasets": successful_datasets.len(),
        "source_records_used": rows,
        "asset_references_added": accepted,
        "records_without_asset_code": rejected,
        "status": if rows == 0 { "empty_catalogue" } else { "loaded" }
    }))
}

fn process_ccxt_currency_snapshots(
    root: &Path,
    assets: &mut BTreeMap<(String, String), Asset>,
    networks: &mut BTreeMap<String, Network>,
) -> Result<Value> {
    let directory = root.join("market_catalogues");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"status": "skipped_no_market_catalogues", "files_checked": 0,
                "currency_records": 0, "asset_references_added": 0}));
        }
        Err(error) => return Err(error).context("read market_catalogues for CCXT currency metadata"),
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name().and_then(|name| name.to_str()).is_some_and(|name|
                name.ends_with("_ccxt.json") || name.ends_with("_currencies.json"))
        })
        .collect();
    files.sort();
    let mut rows_seen = 0usize;
    let mut accepted = 0usize;
    let mut venues = BTreeSet::new();
    for path in &files {
        let content = fs::read_to_string(path)
            .with_context(|| format!("read CCXT currency snapshot {}", path.display()))?;
        let payload: Value = serde_json::from_str(&content)
            .with_context(|| format!("parse CCXT currency snapshot {}", path.display()))?;
        let exchange = get(&payload, &["exchange"]).unwrap_or_default();
        if exchange.is_empty() { continue; }
        let Some(currencies) = payload.get("currencies").and_then(Value::as_array) else {
            continue;
        };
        let source = path.to_string_lossy().to_string();
        for currency in currencies {
            rows_seen += 1;
            let code = get(currency, &["code"])
                .or_else(|| get(currency, &["id"]))
                .filter(|code| !code.trim().is_empty());
            let Some(code) = code else { continue; };
            let name = get(currency, &["name"]).filter(|name| !name.trim().is_empty());
            let raw = currency.get("raw_record").unwrap_or(currency);
            if add_asset(assets, &exchange, Some(code.clone()), name, None, &source).is_some() {
                accepted += 1;
            }
            add_v2_networks_for_asset(networks, &exchange, &code, raw, &source);
            venues.insert(exchange.clone());
        }
    }
    Ok(json!({
        "status": "loaded",
        "files_checked": files.len(),
        "venues_with_currency_metadata": venues,
        "currency_records": rows_seen,
        "asset_references_added": accepted
    }))
}

pub fn run(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("asset_metadata/normalised"))?;

    let mut assets = BTreeMap::new();
    let mut networks = BTreeMap::new();
    let mut audit = Vec::new();
    let mut skipped = BTreeSet::new();

    // Exchange-specific field maps.
    let configs: Vec<(&str, &str, &[&str], &[&str], &[&str], &[&str], bool)> = vec![
        (
            "Bitstamp",
            "bitstamp_",
            &["currency"],
            &["name"],
            &["status"],
            &["networks"],
            false,
        ),
        (
            "Bitget",
            "bitget_",
            &["coin", "coinName", "currency"],
            &["name", "fullName"],
            &["status"],
            &["chains"],
            false,
        ),
        (
            "Coinbase",
            "coinbase_",
            &["id"],
            &["name"],
            &["status"],
            &["supported_networks", "networks"],
            false,
        ),
        (
            "Gate.io",
            "gateio_",
            &["currency"],
            &["name"],
            &["delisted"],
            &["chains"],
            true,
        ),
        (
            "KuCoin",
            "kucoin_",
            &["currency"],
            &["fullName", "name"],
            &["isActive"],
            &["chains"],
            false,
        ),
        (
            "MEXC",
            "mexc_",
            &["baseAsset"],
            &["fullName"],
            &["status"],
            &[],
            false,
        ),
    ];

    for (exchange, prefix, codes, names, statuses, network_keys, direct) in configs {
        let Some(source) = latest_raw(root, prefix)? else {
            skipped.insert(exchange.to_string());
            audit.push(json!({"exchange": exchange, "status": "skipped_no_raw_snapshot"}));
            continue;
        };
        let payload = load(root, &source)?;
        let rows = records(&payload);
        if rows.is_empty() { bail!("{} metadata snapshot {} has no recognised rows; refusing to replace prior metadata", exchange, source); }

        let (accepted, rejected) = process_rows(
            exchange,
            &source,
            &rows,
            codes,
            names,
            statuses,
            network_keys,
            direct,
            &mut assets,
            &mut networks,
        );

        audit.push(json!({
            "exchange": exchange,
            "source_file": source,
            "source_records": rows.len(),
            "records_with_asset_code": accepted,
            "records_without_asset_code": rejected
        }));
    }

    // Crypto.com public instrument metadata contains spot base/quote currency codes.
    // It does not expose wallet network or withdrawal configuration.
    'cryptocom: {
        let Some(source) = latest_raw(root, "cryptocom_")? else {
            skipped.insert("Crypto.com".to_string());
            audit.push(json!({"exchange": "Crypto.com", "status": "skipped_no_raw_snapshot"}));
            break 'cryptocom;
        };
        let payload = load(root, &source)?;
        let rows = records(&payload);
        if rows.is_empty() { bail!("Crypto.com snapshot {} has no recognised rows", source); }
        let mut accepted = 0;
        let mut rejected = 0;

        for row in &rows {
            if get(row, &["inst_type"]).is_some_and(|kind| kind.to_uppercase() != "SPOT") {
                continue;
            }

            let mut row_accepted = false;
            for field in ["base_ccy", "quote_ccy"] {
                if add_asset(
                    &mut assets,
                    "Crypto.com",
                    get(row, &[field]),
                    None,
                    None,
                    &source,
                )
                .is_some()
                {
                    accepted += 1;
                    row_accepted = true;
                }
            }
            if !row_accepted {
                rejected += 1;
            }
        }

        audit.push(json!({
            "exchange": "Crypto.com",
            "source_file": source,
            "spot_instrument_records": rows.len(),
            "currency_references_extracted": accepted,
            "instrument_records_without_currency_codes": rejected,
            "network_metadata_available": false
        }));
    }

    // CoinJar: product rows contain two currency objects, not asset rows.
    'coinjar: {
        let Some(source) = latest_raw(root, "coinjar_")? else {
            skipped.insert("CoinJar".to_string());
            audit.push(json!({"exchange": "CoinJar", "status": "skipped_no_raw_snapshot"}));
            break 'coinjar;
        };
        let payload = load(root, &source)?;
        let rows = records(&payload);
        if rows.is_empty() { bail!("CoinJar snapshot {} has no recognised rows", source); }
        let mut accepted = 0;

        for product in &rows {
            for side in ["base_currency", "counter_currency"] {
                let currency = &product[side];
                if currency.is_null() {
                    continue;
                }

                if add_asset(
                    &mut assets,
                    "CoinJar",
                    get(currency, &["iso_code", "code", "symbol"]),
                    get(currency, &["name", "full_name"]),
                    None,
                    &source,
                )
                .is_some()
                {
                    accepted += 1;
                }
            }
        }

        audit.push(json!({
            "exchange": "CoinJar",
            "source_file": source,
            "product_records": rows.len(),
            "currency_references_extracted": accepted
        }));
    }

    // Kraken: currency codes are object keys inside result.
    'kraken: {
        let Some(source) = latest_raw(root, "kraken_")? else {
            skipped.insert("Kraken".to_string());
            audit.push(json!({"exchange": "Kraken", "status": "skipped_no_raw_snapshot"}));
            break 'kraken;
        };
        let payload = load(root, &source)?;
        let result = payload
            .get("result")
            .and_then(Value::as_object)
            .context("Kraken response has no result object")?;
        if result.is_empty() { bail!("Kraken snapshot {} contains no asset records", source); }

        for (code, row) in result {
            add_asset(
                &mut assets,
                "Kraken",
                Some(code.clone()),
                get(row, &["altname"]),
                get(row, &["status"]),
                &source,
            );
        }

        audit.push(json!({
            "exchange": "Kraken",
            "source_file": source,
            "source_records": result.len(),
            "records_with_asset_code": result.len()
        }));
    }

    // BTC Markets
    'btc_markets: {
        let Some(source) = latest_raw(root, "btc_markets_")? else {
            skipped.insert("BTC Markets".to_string());
            audit.push(json!({"exchange": "BTC Markets", "status": "skipped_no_raw_snapshot"}));
            break 'btc_markets;
        };
        let payload = load(root, &source)?;
        let rows = records(&payload);
        if rows.is_empty() { bail!("BTC Markets snapshot {} has no recognised rows", source); }

        let (accepted, rejected) = process_rows(
            "BTC Markets",
            &source,
            &rows,
            &["assetName"],
            &["assetFullName"],
            &["status"],
            &[],
            false,
            &mut assets,
            &mut networks,
        );

        audit.push(json!({
            "exchange": "BTC Markets",
            "source_file": source,
            "source_records": rows.len(),
            "records_with_asset_code": accepted,
            "records_without_asset_code": rejected
        }));
    }

    merge_previous_for_skipped(root, &skipped, &mut assets, &mut networks)?;
    let v2_audit = process_v2_catalogue(root, &mut assets, &mut networks)?;
    audit.push(json!({"exchange": "asset_metadata_v2", "catalogue": v2_audit}));
    let ccxt_currency_audit = process_ccxt_currency_snapshots(root, &mut assets, &mut networks)?;
    audit.push(json!({"exchange": "ccxt_currency_metadata", "catalogue": ccxt_currency_audit}));
    if assets.is_empty() { bail!("no asset metadata was collected or preserved; refusing to write empty snapshots"); }
    write_outputs(root, assets, networks, audit)
}

fn write_outputs(
    root: &Path,
    assets: BTreeMap<(String, String), Asset>,
    networks: BTreeMap<String, Network>,
    audit: Vec<Value>,
) -> Result<()> {
    let asset_list: Vec<&Asset> = assets.values().collect();
    let network_list: Vec<&Network> = networks.values().collect();

    let stamp = Utc::now().format("%Y%m%d_%H%M%S");
    let asset_path = format!("asset_metadata/normalised/exchange_assets_{stamp}.jsonl");
    let network_path = format!("asset_metadata/normalised/exchange_networks_{stamp}.jsonl");
    let audit_path = format!("asset_metadata/normalised/asset_metadata_audit_{stamp}.json");

    let mut output = String::new();
    for item in &asset_list {
        output.push_str(&serde_json::to_string(item)?);
        output.push('\n');
    }
    fs::write(root.join(&asset_path), output)?;

    let mut output = String::new();
    for item in &network_list {
        output.push_str(&serde_json::to_string(item)?);
        output.push('\n');
    }
    fs::write(root.join(&network_path), output)?;

    let report = json!({
        "created_at": Utc::now().to_rfc3339(),
        "exchanges": audit,
        "unique_exchange_assets": asset_list.len(),
        "unique_exchange_networks": network_list.len(),
        "asset_file": asset_path,
        "network_file": network_path
    });

    fs::write(root.join(&audit_path), serde_json::to_vec_pretty(&report)?)?;

    println!("ASSET METADATA NORMALISER");
    println!("Unique assets:   {}", asset_list.len());
    println!("Unique networks: {}", network_list.len());
    println!("Audit: {}", root.join(audit_path).display());

    Ok(())
}

#[allow(dead_code)]
fn main() -> Result<()> {
    run(Path::new("."))
}




#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_venue_assets_and_networks_are_preserved_from_last_snapshot() {
        let root = std::env::temp_dir().join(format!(
            "asset-normalizer-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let directory = root.join("asset_metadata/normalised");
        fs::create_dir_all(&directory).unwrap();

        let asset = Asset {
            exchange: "Bitstamp".into(),
            asset_code: "BTC".into(),
            name: Some("Bitcoin".into()),
            status: Some("enabled".into()),
            evidence_records: 1,
            source_file: "prior.json".into(),
        };
        fs::write(
            directory.join("exchange_assets_20261217_000000.jsonl"),
            format!("{}\n", serde_json::to_string(&asset).unwrap()),
        ).unwrap();
        let older_asset = Asset {
            exchange: "Bitstamp".into(),
            asset_code: "ETH".into(),
            name: Some("Ethereum".into()),
            status: Some("enabled".into()),
            evidence_records: 1,
            source_file: "older-prior.json".into(),
        };
        fs::write(
            directory.join("exchange_assets_20261216_000000.jsonl"),
            format!("{}\n", serde_json::to_string(&older_asset).unwrap()),
        ).unwrap();

        let network = Network {
            exchange: "Bitstamp".into(),
            asset_code: "BTC".into(),
            network_code: Some("BTC".into()),
            network_name: Some("Bitcoin".into()),
            contract_address: None,
            deposit_enabled: Some("true".into()),
            withdraw_enabled: Some("true".into()),
            source_file: "prior.json".into(),
            raw_record: serde_json::json!({"network":"BTC"}),
        };
        fs::write(
            directory.join("exchange_networks_20261217_000000.jsonl"),
            format!("{}\n", serde_json::to_string(&network).unwrap()),
        ).unwrap();

        let skipped = BTreeSet::from(["Bitstamp".to_string()]);
        let mut assets = BTreeMap::new();
        let mut networks = BTreeMap::new();
        merge_previous_for_skipped(&root, &skipped, &mut assets, &mut networks).unwrap();

        assert!(assets.contains_key(&("Bitstamp".into(), "BTC".into())));
        assert!(assets.contains_key(&("Bitstamp".into(), "ETH".into())));
        assert_eq!(assets.len(), 2);
        assert_eq!(networks.len(), 1);
        assert_eq!(networks.values().next().unwrap().network_name.as_deref(), Some("Bitcoin"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_asset_snapshot_without_evidence_records_or_source_file_remains_readable() {
        let legacy = r#"{"exchange":"Bitstamp","asset_code":"BTC","name":"Bitcoin","status":"enabled"}"#;
        let asset: Asset = serde_json::from_str(legacy).unwrap();
        assert_eq!(asset.evidence_records, 1);
        assert_eq!(asset.source_file, "legacy_snapshot");
        assert_eq!(asset.asset_code, "BTC");
    }

    #[test]
    fn legacy_network_snapshot_without_source_file_remains_readable() {
        let legacy = r#"{"exchange":"Bitstamp","asset_code":"BTC","network_code":"BTC","network_name":"Bitcoin","contract_address":null,"deposit_enabled":"true","withdraw_enabled":"true","raw_record":{"network":"BTC"}}"#;
        let network: Network = serde_json::from_str(legacy).unwrap();
        assert_eq!(network.source_file, "legacy_snapshot");
        assert_eq!(network.asset_code, "BTC");
    }

    #[test]
    fn v2_plural_currency_dataset_is_classified_as_asset_metadata() {
        let row = serde_json::json!({
            "exchange": "Gate.io",
            "dataset": "currencies",
            "asset_code": "USDT",
            "asset_name": "Tether",
            "raw_record": {"currency": "USDT", "name": "Tether"}
        });
        let mut assets = BTreeMap::new();
        let mut networks = BTreeMap::new();
        let (accepted, rejected) = process_v2_catalogue_row(
            &row, "catalogue.jsonl", &mut assets, &mut networks
        );
        assert_eq!(accepted, 1);
        assert_eq!(rejected, 0);
        assert!(assets.contains_key(&("Gate.io".into(), "USDT".into())));
    }

    #[test]
    fn v2_currency_rows_preserve_chain_ids_and_contract_addresses() {
        let row = serde_json::json!({
            "exchange": "Gate.io",
            "dataset": "currencies",
            "source_url": "https://example.invalid/currencies",
            "asset_code": "USDT",
            "asset_name": "Tether",
            "raw_record": {
                "currency": "USDT",
                "chains": [{
                    "chain": "ERC20",
                    "chainId": 1,
                    "chainName": "Ethereum",
                    "contractAddress": "0xabc123"
                }]
            }
        });
        let mut assets = BTreeMap::new();
        let mut networks = BTreeMap::new();
        let (accepted, rejected) = process_v2_catalogue_row(
            &row, "catalogue.jsonl", &mut assets, &mut networks
        );
        assert_eq!(accepted, 1);
        assert_eq!(rejected, 0);
        assert_eq!(
            assets.get(&("Gate.io".into(), "USDT".into())).unwrap().name.as_deref(),
            Some("Tether")
        );
        let network = networks.values().next().unwrap();
        assert_eq!(network.network_code.as_deref(), Some("1"));
        assert_eq!(network.network_name.as_deref(), Some("Ethereum"));
        assert_eq!(network.contract_address.as_deref(), Some("0xabc123"));
    }

    #[test]
    fn v2_market_rows_add_base_and_quote_assets_not_market_symbol_as_asset() {
        let row = serde_json::json!({
            "exchange": "Binance",
            "dataset": "spot_markets",
            "asset_code": "BTCUSDT",
            "base_asset": "BTC",
            "quote_asset": "USDT",
            "raw_record": {"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT"}
        });
        let mut assets = BTreeMap::new();
        let mut networks = BTreeMap::new();
        process_v2_catalogue_row(&row, "catalogue.jsonl", &mut assets, &mut networks);
        assert!(assets.contains_key(&("Binance".into(), "BTC".into())));
        assert!(assets.contains_key(&("Binance".into(), "USDT".into())));
        assert!(!assets.contains_key(&("Binance".into(), "BTCUSDT".into())));
    }

    #[test]
    fn v2_product_rows_extract_nested_coinjar_currency_objects() {
        let row = serde_json::json!({
            "exchange": "CoinJar",
            "dataset": "products",
            "asset_code": "BTC-AUD",
            "raw_record": {
                "base_currency": {"iso_code":"BTC","name":"Bitcoin"},
                "counter_currency": {"iso_code":"AUD","name":"Australian Dollar"}
            }
        });
        let mut assets = BTreeMap::new();
        let mut networks = BTreeMap::new();
        process_v2_catalogue_row(&row, "catalogue.jsonl", &mut assets, &mut networks);
        assert!(assets.contains_key(&("CoinJar".into(), "BTC".into())));
        assert!(assets.contains_key(&("CoinJar".into(), "AUD".into())));
        assert!(!assets.contains_key(&("CoinJar".into(), "BTC-AUD".into())));
    }

    #[test]
    fn v2_failed_endpoint_falls_back_to_prior_rows_but_successful_endpoint_refreshes() {
        let root = std::env::temp_dir().join(format!(
            "asset-normalizer-v2-history-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let directory = root.join("asset_metadata_v2/output");
        fs::create_dir_all(&directory).unwrap();

        let current = serde_json::json!({
            "exchange":"Bitstamp",
            "dataset":"currencies",
            "record_key":"USDT",
            "asset_code":"USDT",
            "asset_name":"Tether Current",
            "raw_record":{"currency":"USDT","name":"Tether Current"}
        });
        let old_bitstamp = serde_json::json!({
            "exchange":"Bitstamp",
            "dataset":"currencies",
            "record_key":"USDT",
            "asset_code":"USDT",
            "asset_name":"Tether Old",
            "raw_record":{"currency":"USDT","name":"Tether Old"}
        });
        let old_gate = serde_json::json!({
            "exchange":"Gate.io",
            "dataset":"currencies",
            "record_key":"USDC",
            "asset_code":"USDC",
            "asset_name":"USD Coin",
            "raw_record":{"currency":"USDC","name":"USD Coin"}
        });
        fs::write(
            directory.join("exchange_catalogue_20261215_210402.jsonl"),
            format!("{}\n", serde_json::to_string(&current).unwrap()),
        ).unwrap();
        fs::write(
            directory.join("exchange_catalogue_20261214_210402.jsonl"),
            format!("{}\n{}\n",
                serde_json::to_string(&old_bitstamp).unwrap(),
                serde_json::to_string(&old_gate).unwrap()),
        ).unwrap();
        fs::write(
            directory.join("collection_report_20261215_210402.json"),
            serde_json::to_vec(&serde_json::json!([
                {"exchange":"Bitstamp","dataset":"currencies","status":"success","records":1},
                {"exchange":"Gate.io","dataset":"currencies","status":"http_error","records":0}
            ])).unwrap(),
        ).unwrap();

        let mut assets = BTreeMap::new();
        let mut networks = BTreeMap::new();
        let audit = process_v2_catalogue(&root, &mut assets, &mut networks).unwrap();
        assert_eq!(
            assets.get(&("Bitstamp".into(), "USDT".into())).unwrap().name.as_deref(),
            Some("Tether Current")
        );
        assert_eq!(
            assets.get(&("Gate.io".into(), "USDC".into())).unwrap().name.as_deref(),
            Some("USD Coin")
        );
        assert_eq!(audit["historical_files_checked"].as_u64(), Some(2));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn all_missing_snapshots_do_not_write_empty_replacement_files() {
        let root = std::env::temp_dir().join(format!(
            "asset-normalizer-empty-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let result = run(&root);
        assert!(result.is_err());
        let output_dir = root.join("asset_metadata/normalised");
        assert_eq!(fs::read_dir(output_dir).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }
}
