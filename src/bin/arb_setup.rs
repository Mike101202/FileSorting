use anyhow::{bail, Context, Result};
use arb14_exchange_sweep::engine::assets::AssetRegistry;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Deserialize)]
struct SetupConfig {
    schema_version: u32,
    exchanges: Vec<String>,
    assets: Vec<String>,
    #[serde(default = "default_market_type")]
    market_type: String,
}
fn default_market_type() -> String {
    "spot".into()
}

#[derive(Debug, Serialize)]
struct ExchangeSummary {
    markets: usize,
    assets_found: Vec<String>,
}
#[derive(Debug, Serialize)]
struct SetupReport {
    schema_version: u32,
    generated_at_utc: String,
    selected_exchanges: Vec<String>,
    selected_assets: Vec<String>,
    selected_market_count: usize,
    unverified_market_count: usize,
    per_exchange: BTreeMap<String, ExchangeSummary>,
    missing_assets: Vec<String>,
    source_catalogue: String,
    selected_catalogue: String,
}
fn text<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| v.get(*key).and_then(Value::as_str))
}
fn canonical_code(code: &str) -> String {
    match code.to_ascii_uppercase().as_str() {
        "XBT" | "XXBT" => "BTC".into(),
        "XETH" => "ETH".into(),
        "XXRP" => "XRP".into(),
        "XDG" => "DOGE".into(),
        "XLTC" => "LTC".into(),
        "XXLM" => "XLM".into(),
        "XMR" | "XXMR" => "XMR".into(),
        "XETC" => "ETC".into(),
        "XTZ" | "XXTZ" => "XTZ".into(),
        "XDOT" => "DOT".into(),
        "XADA" => "ADA".into(),
        "XSOL" => "SOL".into(),
        "XTRX" => "TRX".into(),
        "XATOM" => "ATOM".into(),
        "XAVAX" => "AVAX".into(),
        "ZUSD" => "USD".into(),
        "ZEUR" => "EUR".into(),
        "ZAUD" => "AUD".into(),
        "ZGBP" => "GBP".into(),
        "ZJPY" => "JPY".into(),
        "ZCAD" => "CAD".into(),
        "ZCHF" => "CHF".into(),
        other => other.into(),
    }
}
fn venue_id(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        other => other.replace(' ', "").replace('.', ""),
    }
}
fn is_fiat(code: &str) -> bool {
    matches!(
        canonical_code(code).as_str(),
        "USD"
            | "AUD"
            | "NZD"
            | "EUR"
            | "GBP"
            | "JPY"
            | "CAD"
            | "CHF"
            | "SGD"
            | "HKD"
            | "CNY"
            | "CNH"
            | "KRW"
            | "INR"
            | "BRL"
            | "TRY"
            | "PLN"
            | "CZK"
            | "HUF"
            | "RON"
            | "BGN"
            | "ZAR"
            | "MXN"
            | "ARS"
            | "CLP"
            | "COP"
            | "PEN"
            | "AED"
            | "SAR"
            | "THB"
            | "IDR"
            | "MYR"
            | "PHP"
            | "VND"
            | "NGN"
            | "ILS"
            | "SEK"
            | "NOK"
            | "DKK"
            | "TWD"
    )
}
fn run(root: &Path) -> Result<()> {
    let config_path = root.join("config/setup.json");
    let config: SetupConfig = serde_json::from_slice(
        &fs::read(&config_path).with_context(|| format!("read {}", config_path.display()))?,
    )
    .context("decode config/setup.json")?;
    if config.schema_version != 1 {
        bail!("unsupported setup schema_version {}", config.schema_version);
    }
    if config.exchanges.is_empty() || config.assets.is_empty() {
        bail!("config/setup.json must select at least one exchange and one asset");
    }
    if config.market_type != "spot" {
        bail!("only spot market catalogues are currently supported");
    }
    let exchanges: std::collections::BTreeSet<String> =
        config.exchanges.iter().map(|x| venue_id(x)).collect();
    let assets: std::collections::BTreeSet<String> =
        config.assets.iter().map(|x| canonical_code(x)).collect();
    let source = root.join("normalized_market_data/markets.jsonl");
    let identity_path = root.join("normalized_market_data/exchange_asset_registry.jsonl");
    let identities = AssetRegistry::load_jsonl(&identity_path).with_context(|| {
        format!(
            "load verified asset identities from {}",
            identity_path.display()
        )
    })?;
    let input = File::open(&source)
        .with_context(|| format!("open source catalogue {}", source.display()))?;
    let output_dir = root.join("data/setup");
    fs::create_dir_all(&output_dir)?;
    let selected_path = output_dir.join("selected_markets.jsonl");
    let temp_path = output_dir.join("selected_markets.jsonl.tmp");
    let mut writer = File::create(&temp_path)?;
    let mut per_exchange: BTreeMap<String, ExchangeSummary> = BTreeMap::new();
    let mut found = std::collections::BTreeSet::new();
    let mut count = 0usize;
    let mut unverified_market_count = 0usize;
    for (line_no, line) in BufReader::new(input).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let row: Value = serde_json::from_str(&line)
            .with_context(|| format!("decode catalogue line {}", line_no + 1))?;
        let exchange = text(&row, &["exchange", "venue"]).unwrap_or("");
        let venue = venue_id(exchange);
        if !exchanges.contains(&venue) {
            continue;
        }
        let kind = text(&row, &["market_type", "type"])
            .unwrap_or("spot")
            .to_ascii_lowercase();
        if kind != "spot" {
            continue;
        }
        if row.get("tradable").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let base = text(&row, &["base", "base_asset_code", "base_asset"]).unwrap_or("");
        let quote = text(&row, &["quote", "quote_asset_code", "quote_asset"]).unwrap_or("");
        if base.is_empty()
            || quote.is_empty()
            || is_fiat(base)
            || is_fiat(quote)
            || identities.is_fiat(&venue, base)
            || identities.is_fiat(&venue, quote)
        {
            continue;
        }
        let Some(base_identity) = identities.canonical_crypto(&venue, base) else {
            unverified_market_count += 1;
            continue;
        };
        let Some(quote_identity) = identities.canonical_crypto(&venue, quote) else {
            unverified_market_count += 1;
            continue;
        };
        let base_label = identities.canonical_label(&venue, base).unwrap_or(base);
        let quote_label = identities.canonical_label(&venue, quote).unwrap_or(quote);
        let base_id = canonical_code(base_label);
        let quote_id = canonical_code(quote_label);
        let _canonical_identity_pair = (base_identity, quote_identity);
        if !assets.contains(&base_id) && !assets.contains(&quote_id) {
            continue;
        }
        found.insert(base_id.clone());
        found.insert(quote_id.clone());
        let summary = per_exchange
            .entry(venue)
            .or_insert_with(|| ExchangeSummary {
                markets: 0,
                assets_found: Vec::new(),
            });
        summary.markets += 1;
        if !summary.assets_found.contains(&base_id) {
            summary.assets_found.push(base_id);
        }
        if !summary.assets_found.contains(&quote_id) {
            summary.assets_found.push(quote_id);
        }
        serde_json::to_writer(&mut writer, &row)?;
        writer.write_all(b"\n")?;
        count += 1;
    }
    writer.flush()?;
    if count == 0 {
        let _ = fs::remove_file(&temp_path);
        bail!("selection produced zero markets; no selected catalogue was installed");
    }
    fs::rename(&temp_path, &selected_path)?;
    let missing_assets = assets.difference(&found).cloned().collect();
    let report = SetupReport {
        schema_version: 1,
        generated_at_utc: chrono::Utc::now().to_rfc3339(),
        selected_exchanges: exchanges.into_iter().collect(),
        selected_assets: assets.into_iter().collect(),
        selected_market_count: count,
        unverified_market_count,
        per_exchange,
        missing_assets,
        source_catalogue: source.display().to_string(),
        selected_catalogue: selected_path.display().to_string(),
    };
    let report_path = output_dir.join("setup_report.json");
    fs::write(&report_path, serde_json::to_vec_pretty(&report)?)?;
    let mut html = String::from("<!doctype html><html><head><meta charset='utf-8'><title>Market availability</title><style>body{font:15px system-ui;max-width:1000px;margin:32px auto;padding:0 16px}table{border-collapse:collapse;width:100%}th,td{padding:9px;border-bottom:1px solid #ddd;text-align:left}th{background:#f4f4f4}</style></head><body>");
    html.push_str(&format!(
        "<h1>Market availability</h1><p>Generated {}. {} selected spot crypto/crypto markets.</p>",
        report.generated_at_utc, count
    ));
    html.push_str("<table><thead><tr><th>Exchange</th><th>Markets</th><th>Assets found</th></tr></thead><tbody>");
    for (venue, summary) in &report.per_exchange {
        html.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
            venue,
            summary.markets,
            summary.assets_found.join(", ")
        ));
    }
    html.push_str("</tbody></table><h2>Selected assets without a matching market</h2><p>");
    html.push_str(&if report.missing_assets.is_empty() {
        "None".to_string()
    } else {
        report.missing_assets.join(", ")
    });
    html.push_str("</p></body></html>");
    fs::write(output_dir.join("setup_report.html"), html)?;
    println!("Setup catalogue created: {count} verified spot crypto/crypto markets; {unverified_market_count} markets skipped because an asset identity was unverified");
    for (venue, summary) in &report.per_exchange {
        println!(
            "  {venue:14} {:5} markets; assets: {}",
            summary.markets,
            summary.assets_found.join(", ")
        );
    }
    if !report.missing_assets.is_empty() {
        println!(
            "Selected assets with no matching market: {}",
            report.missing_assets.join(", ")
        );
    }
    println!("Catalogue: {}", selected_path.display());
    println!("Report: {}", report_path.display());
    Ok(())
}
fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_| ".".into()));
    run(&root)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn venue_and_legacy_asset_codes_are_normalised_without_blind_prefix_stripping() {
        assert_eq!(venue_id("Gate.io"), "gate");
        assert_eq!(venue_id("BTC Markets"), "btcmarkets");
        assert_eq!(canonical_code("XXBT"), "BTC");
        assert_eq!(canonical_code("XDG"), "DOGE");
        assert_eq!(canonical_code("XUNKNOWN"), "XUNKNOWN");
    }
    #[test]
    fn fiat_quotes_are_excluded_but_stablecoins_remain_crypto_candidates() {
        assert!(is_fiat("USD"));
        assert!(is_fiat("ZEUR"));
        assert!(!is_fiat("USDT"));
        assert!(!is_fiat("USDC"));
    }
}
