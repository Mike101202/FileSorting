use anyhow::{bail, Context, Result};
use chrono::Utc;
use ccxt_pro::{Config, ExchangeVisitor, Params, TypedExchange};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet}, env, fs, path::PathBuf, str::FromStr};

#[derive(Debug, Deserialize)]
struct Connections {
    schema_version: u32,
    accounts: Vec<AccountConfig>,
}
#[derive(Debug, Deserialize)]
struct AccountConfig {
    exchange: String,
    #[serde(default)] api_key_env: Option<String>,
    #[serde(default)] secret_env: Option<String>,
    #[serde(default)] password_env: Option<String>,
    #[serde(default)] uid_env: Option<String>,
    #[serde(default = "default_classification")] classification: String,
    #[serde(default = "default_scope")] account_scope: String,
    #[serde(default)] excluded_assets: Vec<String>,
}
fn default_classification() -> String { "trading".into() }
fn default_scope() -> String { "spot".into() }

#[derive(Debug, Clone, Serialize)]
struct BalanceRow {
    exchange: String,
    asset: String,
    total: Decimal,
    available: Decimal,
    reserved: Decimal,
    in_flight: Decimal,
    classification: String,
}
#[derive(Debug, Serialize)]
struct AccountReport {
    exchange: String,
    status: String,
    asset_count: usize,
    fetched_at_utc: String,
    note: String,
}
#[derive(Debug, Serialize)]
struct InventoryReport {
    schema_version: u32,
    generated_at_utc: String,
    source: String,
    account_count: usize,
    asset_count: usize,
    accounts: Vec<AccountReport>,
    balances: Vec<BalanceRow>,
    notes: Vec<String>,
}
#[derive(Debug, Serialize)]
struct TreasuryBalance {
    total: Decimal,
    available: Decimal,
    reserved: Decimal,
    in_flight: Decimal,
    updated_at_ms: i64,
}
#[derive(Debug, Default, Serialize)]
struct Treasury {
    balances: BTreeMap<String, TreasuryBalance>,
}

fn venue_id(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        other => other.replace('.', "").replace(' ', ""),
    }
}
fn env_name(configured: &Option<String>, default: String) -> String {
    configured.clone().unwrap_or(default)
}
fn secret(account: &AccountConfig, field: &str) -> Result<String> {
    let (configured, default) = match field {
        "api_key" => (&account.api_key_env, format!("ARB_{}_API_KEY", venue_id(&account.exchange).to_ascii_uppercase())),
        "secret" => (&account.secret_env, format!("ARB_{}_SECRET", venue_id(&account.exchange).to_ascii_uppercase())),
        "password" => (&account.password_env, format!("ARB_{}_PASSWORD", venue_id(&account.exchange).to_ascii_uppercase())),
        "uid" => (&account.uid_env, format!("ARB_{}_UID", venue_id(&account.exchange).to_ascii_uppercase())),
        _ => bail!("unknown credential field"),
    };
    let name = env_name(configured, default);
    env::var(&name).with_context(|| format!("missing environment variable {name}"))
}
fn optional_secret(account: &AccountConfig, field: &str) -> Option<String> {
    let (configured, default) = match field {
        "password" => (&account.password_env, format!("ARB_{}_PASSWORD", venue_id(&account.exchange).to_ascii_uppercase())),
        "uid" => (&account.uid_env, format!("ARB_{}_UID", venue_id(&account.exchange).to_ascii_uppercase())),
        _ => return None,
    };
    env::var(env_name(configured, default)).ok()
}
fn decimal(value: Option<&Value>) -> Option<Decimal> {
    let value = value?;
    let text = value.as_str().map(str::to_owned)
        .or_else(|| value.as_number().map(|n| n.to_string()))?;
    Decimal::from_str(&text).ok()
}
fn balance_rows(exchange: &str, value: Value, classification: &str, excluded: &BTreeSet<String>) -> Result<Vec<BalanceRow>> {
    let free_map = value.get("free").and_then(Value::as_object);
    let used_map = value.get("used").and_then(Value::as_object);
    let total_map = value.get("total").and_then(Value::as_object);
    let mut out = Vec::new();
    if let Some(total) = total_map {
        for (asset, total_value) in total {
            let total_amount = decimal(Some(total_value)).unwrap_or(Decimal::ZERO);
            let available = free_map.and_then(|m| m.get(asset)).and_then(|v| decimal(Some(v))).unwrap_or(Decimal::ZERO);
            let reserved = used_map.and_then(|m| m.get(asset)).and_then(|v| decimal(Some(v))).unwrap_or(Decimal::ZERO);
            if total_amount <= Decimal::ZERO && available <= Decimal::ZERO && reserved <= Decimal::ZERO { continue; }
            if available < Decimal::ZERO || reserved < Decimal::ZERO || available + reserved > total_amount {
                bail!("{exchange} returned inconsistent balance for {asset}: total={total_amount}, free={available}, used={reserved}");
            }
            let class = if excluded.contains(&asset.to_ascii_uppercase()) { "excluded" } else { classification };
            out.push(BalanceRow { exchange: venue_id(exchange), asset: asset.to_ascii_uppercase(), total: total_amount,
                available: if class == "trading" { available } else { Decimal::ZERO },
                reserved, in_flight: Decimal::ZERO, classification: class.into() });
        }
    } else {
        // A few CCXT adapters serialise the unified balance as per-currency objects.
        for (asset, entry) in value.as_object().context("unrecognised CCXT balance structure")? {
            if matches!(asset.as_str(), "info" | "timestamp" | "datetime") { continue; }
            let Some(total) = entry.get("total").and_then(|v| decimal(Some(v))) else { continue; };
            let available = entry.get("free").and_then(|v| decimal(Some(v))).unwrap_or(Decimal::ZERO);
            let reserved = entry.get("used").and_then(|v| decimal(Some(v))).unwrap_or(Decimal::ZERO);
            if total <= Decimal::ZERO && available <= Decimal::ZERO && reserved <= Decimal::ZERO { continue; }
            if available < Decimal::ZERO || reserved < Decimal::ZERO || available + reserved > total {
                bail!("{exchange} returned inconsistent balance for {asset}");
            }
            let class = if excluded.contains(&asset.to_ascii_uppercase()) { "excluded" } else { classification };
            out.push(BalanceRow { exchange: venue_id(exchange), asset: asset.to_ascii_uppercase(), total,
                available: if class == "trading" { available } else { Decimal::ZERO },
                reserved, in_flight: Decimal::ZERO, classification: class.into() });
        }
    }
    if out.is_empty() { bail!("{exchange} balance response contained no non-zero spot balances"); }
    Ok(out)
}

struct ReadOnlyBalanceVisitor {
    venue: String,
    classification: String,
    excluded: BTreeSet<String>,
}
impl ExchangeVisitor for ReadOnlyBalanceVisitor {
    type Output = Result<Vec<BalanceRow>>;
    async fn visit<E: TypedExchange + 'static>(self, mut exchange: E) -> Self::Output {
        // This process only calls fetch_balance. It has no order, transfer or withdrawal path.
        let result = exchange.fetch_balance(Params::new().with_str("type", "spot")).await
            .with_context(|| format!("{} read-only spot balance request failed", self.venue))?;
        let value = serde_json::to_value(result).context("serialise CCXT balance response")?;
        balance_rows(&self.venue, value, &self.classification, &self.excluded)
    }
}

async fn fetch_account(account: &AccountConfig) -> Result<Vec<BalanceRow>> {
    if account.account_scope != "spot" { bail!("{}: only account_scope=spot is supported; refusing to mix margin/derivatives inventory", account.exchange); }
    if !matches!(account.classification.as_str(), "trading" | "reserved" | "excluded") {
        bail!("{}: invalid classification {}", account.exchange, account.classification);
    }
    let api_key = secret(account, "api_key")?;
    let api_secret = secret(account, "secret")?;
    let mut config = Config::new().api_key(api_key).secret(api_secret);
    if let Some(password) = optional_secret(account, "password") { config = config.password(password); }
    if let Some(uid) = optional_secret(account, "uid") { config = config.uid(uid); }
    let excluded = account.excluded_assets.iter().map(|s| s.to_ascii_uppercase()).collect();
    let visitor = ReadOnlyBalanceVisitor { venue: account.exchange.clone(), classification: account.classification.clone(), excluded };
    let result = ccxt_pro::exchanges::with_exchange_config(&venue_id(&account.exchange), config, visitor).await;
    match result {
        Some(result) => result,
        None => bail!("{} has no compiled CCXT Pro account adapter. This venue needs a dedicated read-only adapter.", account.exchange),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_| ".".into()));
    let config_path = root.join("config/account_connections.json");
    let config: Connections = serde_json::from_slice(&fs::read(&config_path)
        .with_context(|| format!("read {}", config_path.display()))?)?;
    if config.schema_version != 1 || config.accounts.is_empty() { bail!("account_connections.json must have schema_version=1 and at least one account"); }

    let mut rows = Vec::new();
    let mut account_reports = Vec::new();
    let mut seen = BTreeSet::new();
    for account in &config.accounts {
        let venue = venue_id(&account.exchange);
        if !seen.insert(venue.clone()) { bail!("duplicate account configuration for {venue}"); }
        let fetched = fetch_account(account).await
            .with_context(|| format!("account initialisation failed for {venue}; no new treasury snapshot was installed"))?;
        let count = fetched.len();
        rows.extend(fetched);
        account_reports.push(AccountReport { exchange: venue, status: "read_only_balance_ok".into(),
            asset_count: count, fetched_at_utc: Utc::now().to_rfc3339(),
            note: "Spot balance endpoint only; no trading, transfer or withdrawal methods invoked.".into() });
    }
    if rows.is_empty() { bail!("no balances retrieved"); }

    let now = Utc::now().timestamp_millis();
    let mut treasury = Treasury::default();
    let mut exchanges = BTreeSet::new();
    let mut assets = BTreeSet::new();
    for row in &rows {
        let key = format!("{}|{}", row.exchange, row.asset);
        if treasury.balances.contains_key(&key) { bail!("duplicate balance row {key}; refusing ambiguous inventory"); }
        treasury.balances.insert(key, TreasuryBalance { total: row.total, available: row.available,
            reserved: row.reserved, in_flight: row.in_flight, updated_at_ms: now });
        exchanges.insert(row.exchange.clone());
        assets.insert(row.asset.clone());
    }
    let report = InventoryReport { schema_version: 1, generated_at_utc: Utc::now().to_rfc3339(),
        source: "authenticated_read_only_exchange_api".into(), account_count: exchanges.len(),
        asset_count: assets.len(), accounts: account_reports, balances: rows,
        notes: vec![
            "Credentials are read from environment variables; they are never written to the report.".into(),
            "Create exchange API keys with read-only permissions and disable trading, withdrawals and transfers at the exchange.".into(),
            "Available balances are used as trading inventory; exchange-reported used balances are retained as reserved.".into(),
            "This first adapter pass reads spot balances only. Open-order reconciliation, internal funding wallets, deposits, withdrawals and ledger history are separate follow-up stages.".into(),
        ] };
    let out = root.join("data/inventory");
    fs::create_dir_all(&out)?;
    let treasury_tmp = out.join("treasury.json.tmp");
    let report_tmp = out.join("inventory_report.json.tmp");
    fs::write(&treasury_tmp, serde_json::to_vec_pretty(&treasury)?)?;
    fs::write(&report_tmp, serde_json::to_vec_pretty(&report)?)?;
    fs::rename(treasury_tmp, out.join("treasury.json"))?;
    fs::rename(report_tmp, out.join("inventory_report.json"))?;

    println!("Read-only inventory refresh complete: {} accounts, {} assets", report.account_count, report.asset_count);
    for account in &report.accounts { println!("  {}: {} assets", account.exchange, account.asset_count); }
    println!("Installed data/inventory/treasury.json and inventory_report.json");
    Ok(())
}
