use anyhow::{bail, Context, Result};
use arb14_exchange_sweep::engine::assets::AssetRegistry;
use ccxt::{Config, ExchangeVisitor, Params, TypedExchange};
use chrono::Utc;
use reqwest::Client;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::PathBuf,
    str::FromStr,
};

#[derive(Debug, Deserialize)]
struct Connections {
    schema_version: u32,
    accounts: Vec<AccountConfig>,
}
#[derive(Debug, Deserialize)]
struct AccountConfig {
    exchange: String,
    #[serde(default = "default_account_id")]
    account_id: String,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    secret_env: Option<String>,
    #[serde(default)]
    password_env: Option<String>,
    #[serde(default)]
    uid_env: Option<String>,
    #[serde(default = "default_classification")]
    classification: String,
    #[serde(default = "default_scope")]
    account_scope: String,
    #[serde(default)]
    reserved_assets: Vec<String>,
    #[serde(default)]
    excluded_assets: Vec<String>,
}
fn default_account_id() -> String {
    "primary".into()
}
fn default_classification() -> String {
    "trading".into()
}
fn default_scope() -> String {
    "spot".into()
}

#[derive(Debug, Clone, Serialize)]
struct BalanceRow {
    exchange: String,
    account_id: String,
    asset: String,
    total: Decimal,
    available: Decimal,
    reserved: Decimal,
    in_flight: Decimal,
    classification: String,
}
#[derive(Debug, Clone, Serialize)]
struct AccountReport {
    exchange: String,
    account_id: String,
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
        "api_key" => (
            &account.api_key_env,
            format!(
                "ARB_{}_API_KEY",
                venue_id(&account.exchange).to_ascii_uppercase()
            ),
        ),
        "secret" => (
            &account.secret_env,
            format!(
                "ARB_{}_SECRET",
                venue_id(&account.exchange).to_ascii_uppercase()
            ),
        ),
        "password" => (
            &account.password_env,
            format!(
                "ARB_{}_PASSWORD",
                venue_id(&account.exchange).to_ascii_uppercase()
            ),
        ),
        "uid" => (
            &account.uid_env,
            format!(
                "ARB_{}_UID",
                venue_id(&account.exchange).to_ascii_uppercase()
            ),
        ),
        _ => bail!("unknown credential field"),
    };
    let name = env_name(configured, default);
    env::var(&name).with_context(|| format!("missing environment variable {name}"))
}
fn optional_secret(account: &AccountConfig, field: &str) -> Option<String> {
    let (configured, default) = match field {
        "password" => (
            &account.password_env,
            format!(
                "ARB_{}_PASSWORD",
                venue_id(&account.exchange).to_ascii_uppercase()
            ),
        ),
        "uid" => (
            &account.uid_env,
            format!(
                "ARB_{}_UID",
                venue_id(&account.exchange).to_ascii_uppercase()
            ),
        ),
        _ => return None,
    };
    env::var(env_name(configured, default)).ok()
}
fn decimal_f64(value: f64) -> Result<Decimal> {
    if !value.is_finite() || value < 0.0 {
        bail!("exchange returned an invalid balance amount");
    }
    Decimal::from_str(&value.to_string()).context("convert CCXT balance number to decimal")
}
fn balance_rows(
    exchange: &str,
    balance: ccxt::types::Balances,
    classification: &str,
    reserved_assets: &BTreeSet<String>,
    excluded: &BTreeSet<String>,
    identities: &AssetRegistry,
) -> Result<Vec<BalanceRow>> {
    let mut codes = BTreeSet::new();
    codes.extend(balance.total.keys().cloned());
    codes.extend(balance.free.keys().cloned());
    codes.extend(balance.used.keys().cloned());
    let mut out = Vec::new();
    for asset in codes {
        let available = decimal_f64(*balance.free.get(&asset).unwrap_or(&0.0))?;
        let reserved = decimal_f64(*balance.used.get(&asset).unwrap_or(&0.0))?;
        let mut total = match balance.total.get(&asset) {
            Some(value) => decimal_f64(*value)?,
            None => available + reserved,
        };
        // CCXT normalises numeric values through f64. Reconcile tiny binary
        // rounding differences conservatively; raw exchange payload remains
        // available on the CCXT response for later exact-decimal adapters.
        if total < available + reserved {
            total = available + reserved;
        }
        if total <= Decimal::ZERO && available <= Decimal::ZERO && reserved <= Decimal::ZERO {
            continue;
        }
        let code = asset.to_ascii_uppercase();
        let identity_label = identities
            .canonical_label(exchange, &asset)
            .unwrap_or(&asset);
        let market_asset = identities
            .native_code_for_label(exchange, identity_label)
            .unwrap_or(&asset)
            .to_ascii_uppercase();
        let class = if excluded.contains(&code) || excluded.contains(&market_asset) {
            "excluded"
        } else if reserved_assets.contains(&code) || reserved_assets.contains(&market_asset) {
            "reserved"
        } else {
            classification
        };
        out.push(BalanceRow {
            exchange: venue_id(exchange),
            account_id: "primary".into(),
            asset: market_asset,
            total,
            available: if class == "trading" {
                available
            } else {
                Decimal::ZERO
            },
            reserved,
            in_flight: Decimal::ZERO,
            classification: class.into(),
        });
    }
    if out.is_empty() {
        bail!("{exchange} balance response contained no non-zero spot balances");
    }
    Ok(out)
}

struct ReadOnlyBalanceVisitor {
    venue: String,
    classification: String,
    reserved_assets: BTreeSet<String>,
    excluded: BTreeSet<String>,
    identities: AssetRegistry,
}
impl ExchangeVisitor for ReadOnlyBalanceVisitor {
    type Output = Result<Vec<BalanceRow>>;
    async fn visit<E: TypedExchange + 'static>(self, mut exchange: E) -> Self::Output {
        // This process only calls fetch_balance. It has no order, transfer or withdrawal path.
        let result = exchange
            .fetch_balance(Params::new().with_str("type", "spot"))
            .await
            .with_context(|| format!("{} read-only spot balance request failed", self.venue))?;
        balance_rows(
            &self.venue,
            result,
            &self.classification,
            &self.reserved_assets,
            &self.excluded,
            &self.identities,
        )
    }
}

fn json_decimal(row: &Value, keys: &[&str]) -> Option<Decimal> {
    keys.iter().find_map(|key| {
        let value = row.get(*key)?;
        let text = value
            .as_str()
            .map(str::to_owned)
            .or_else(|| value.as_number().map(|n| n.to_string()))?;
        Decimal::from_str(&text).ok()
    })
}
async fn fetch_coinjar_exchange(
    account: &AccountConfig,
    identities: &AssetRegistry,
) -> Result<Vec<BalanceRow>> {
    if account.account_scope != "spot" {
        bail!("CoinJar Exchange supports only spot inventory in this collector");
    }
    if !matches!(
        account.classification.as_str(),
        "trading" | "reserved" | "excluded"
    ) {
        bail!("CoinJar: invalid classification {}", account.classification);
    }
    let token = secret(account, "api_key")?;
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    // CoinJar Exchange's readonly API key scope permits GET requests only.
    let mut cursor: Option<String> = None;
    let mut account_records = Vec::new();
    for page in 0..100 {
        let mut request = client
            .get("https://api.exchange.coinjar.com/accounts")
            .bearer_auth(&token);
        if let Some(ref value) = cursor {
            request = request.query(&[("cursor", value)]);
        }
        let response = request
            .send()
            .await
            .context("CoinJar Exchange account request failed")?;
        if !response.status().is_success() {
            bail!("CoinJar Exchange returned HTTP {}", response.status());
        }
        let next_cursor = response
            .headers()
            .get("x-cjx-cursor")
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let body: Value = response
            .json()
            .await
            .context("CoinJar Exchange returned invalid JSON")?;
        let accounts = body
            .as_array()
            .or_else(|| body.get("accounts").and_then(Value::as_array))
            .context("CoinJar Exchange response did not contain an accounts array")?;
        if accounts.is_empty() {
            bail!("CoinJar Exchange returned an empty account page");
        }
        account_records.extend(accounts.iter().cloned());
        cursor = next_cursor;
        if cursor.is_none() {
            break;
        }
        if page == 99 {
            bail!("CoinJar Exchange account pagination exceeded 100 pages");
        }
    }
    let reserved_assets: BTreeSet<String> = account
        .reserved_assets
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let excluded: BTreeSet<String> = account
        .excluded_assets
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let mut rows = Vec::new();
    for item in &account_records {
        let asset = ["currency", "currency_code", "currencyCode", "asset", "code"]
            .iter()
            .find_map(|key| item.get(*key).and_then(Value::as_str))
            .unwrap_or("")
            .to_ascii_uppercase();
        if asset.is_empty() {
            bail!("CoinJar Exchange account record has no currency code");
        }
        let total = json_decimal(item, &["balance", "total", "amount", "balance_amount"]);
        let available = json_decimal(
            item,
            &["available_balance", "availableBalance", "available", "free"],
        );
        let reserved = json_decimal(
            item,
            &["reserved_balance", "reservedBalance", "reserved", "used"],
        );
        let (total, available, reserved) = match (total, available, reserved) {
            (Some(t), Some(a), Some(r)) => (t, a, r),
            (Some(t), Some(a), None) if t >= a => (t, a, t-a),
            (Some(t), None, Some(r)) if t >= r => (t, t-r, r),
            (None, Some(a), Some(r)) => (a+r, a, r),
            (None, Some(a), None) => (a, a, Decimal::ZERO),
            _ => bail!("CoinJar Exchange balance record for {asset} lacks enough total/available/reserved fields; refusing to guess"),
        };
        if total < Decimal::ZERO
            || available < Decimal::ZERO
            || reserved < Decimal::ZERO
            || available + reserved > total
        {
            bail!("CoinJar Exchange returned inconsistent balance for {asset}");
        }
        if total == Decimal::ZERO && available == Decimal::ZERO && reserved == Decimal::ZERO {
            continue;
        }
        let identity_label = identities
            .canonical_label("coinjar", &asset)
            .unwrap_or(&asset);
        let market_asset = identities
            .native_code_for_label("coinjar", identity_label)
            .unwrap_or(&asset)
            .to_ascii_uppercase();
        let class = if excluded.contains(&asset) || excluded.contains(&market_asset) {
            "excluded"
        } else if reserved_assets.contains(&asset) || reserved_assets.contains(&market_asset) {
            "reserved"
        } else {
            account.classification.as_str()
        };
        rows.push(BalanceRow {
            exchange: "coinjar".into(),
            account_id: "primary".into(),
            asset: market_asset,
            total,
            available: if class == "trading" {
                available
            } else {
                Decimal::ZERO
            },
            reserved,
            in_flight: Decimal::ZERO,
            classification: class.into(),
        });
    }
    if rows.is_empty() {
        bail!("CoinJar Exchange returned no non-zero account balances");
    }
    Ok(rows)
}

async fn fetch_account(
    account: &AccountConfig,
    identities: &AssetRegistry,
) -> Result<Vec<BalanceRow>> {
    if venue_id(&account.exchange) == "coinjar" {
        return fetch_coinjar_exchange(account, identities).await;
    }
    if account.account_scope != "spot" {
        bail!("{}: only account_scope=spot is supported; refusing to mix margin/derivatives inventory", account.exchange);
    }
    if !matches!(
        account.classification.as_str(),
        "trading" | "reserved" | "excluded"
    ) {
        bail!(
            "{}: invalid classification {}",
            account.exchange,
            account.classification
        );
    }
    let api_key = secret(account, "api_key")?;
    let api_secret = secret(account, "secret")?;
    let mut config = Config::new().api_key(&api_key).secret(&api_secret);
    if let Some(password) = optional_secret(account, "password") {
        config = config.password(&password);
    }
    if let Some(uid) = optional_secret(account, "uid") {
        config = config.uid(&uid);
    }
    let reserved_assets = account
        .reserved_assets
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let excluded = account
        .excluded_assets
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let visitor = ReadOnlyBalanceVisitor {
        venue: account.exchange.clone(),
        classification: account.classification.clone(),
        reserved_assets,
        excluded,
        identities: identities.clone(),
    };
    let result =
        ccxt::exchanges::with_exchange_config(&venue_id(&account.exchange), config, visitor).await;
    match result {
        Some(result) => result,
        None => bail!("{} has no compiled CCXT Pro account adapter. This venue needs a dedicated read-only adapter.", account.exchange),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_| ".".into()));
    let config_path = root.join("config/account_connections.json");
    let config: Connections = serde_json::from_slice(
        &fs::read(&config_path).with_context(|| format!("read {}", config_path.display()))?,
    )?;
    if config.schema_version != 1 || config.accounts.is_empty() {
        bail!("account_connections.json must have schema_version=1 and at least one account");
    }

    let identity_path = root.join("normalized_market_data/exchange_asset_registry.jsonl");
    let identities = AssetRegistry::load_jsonl(&identity_path).with_context(|| {
        format!(
            "load exchange asset identities from {}",
            identity_path.display()
        )
    })?;
    let mut rows = Vec::new();
    let mut account_reports = Vec::new();
    let mut seen = BTreeSet::new();
    for account in &config.accounts {
        let venue = venue_id(&account.exchange);
        if !seen.insert(venue.clone()) {
            bail!("duplicate account configuration for {venue}");
        }
        let mut fetched = fetch_account(account, &identities).await.with_context(|| {
            format!(
                "account initialisation failed for {venue}; no new treasury snapshot was installed"
            )
        })?;
        let count = fetched.len();
        for row in &mut fetched {
            row.account_id = account.account_id.trim().to_ascii_lowercase();
        }
        rows.extend(fetched);
        account_reports.push(AccountReport {
            exchange: venue,
            account_id: account.account_id.trim().to_ascii_lowercase(),
            status: "read_only_balance_ok".into(),
            asset_count: count,
            fetched_at_utc: Utc::now().to_rfc3339(),
            note: "Spot balance endpoint only; no trading, transfer or withdrawal methods invoked."
                .into(),
        });
    }
    if rows.is_empty() {
        bail!("no balances retrieved");
    }

    let now = Utc::now().timestamp_millis();
    let mut treasury = Treasury::default();
    let mut exchanges = BTreeSet::new();
    let mut assets = BTreeSet::new();
    for row in &rows {
        let key = format!("{}|{}", row.exchange, row.asset);
        if treasury.balances.contains_key(&key) {
            bail!("duplicate balance row {key}; refusing ambiguous inventory");
        }
        treasury.balances.insert(
            key,
            TreasuryBalance {
                total: row.total,
                available: row.available,
                reserved: row.reserved,
                in_flight: row.in_flight,
                updated_at_ms: now,
            },
        );
        exchanges.insert(row.exchange.clone());
        assets.insert(row.asset.clone());
    }
    let report = InventoryReport { schema_version: 1, generated_at_utc: Utc::now().to_rfc3339(),
        source: "authenticated_read_only_exchange_api".into(), account_count: exchanges.len(),
        asset_count: assets.len(), accounts: account_reports.clone(), balances: rows.clone(),
        notes: vec![
            "Credentials are read from environment variables; they are never written to the report.".into(),
            "Create exchange API keys with read-only permissions and disable trading, withdrawals and transfers at the exchange.".into(),
            "Available balances are used as trading inventory; exchange-reported used balances are retained as reserved.".into(),
            "This first adapter pass reads spot balances only. CCXT normalized amounts are floating-point values and are not an exact-decimal accounting guarantee; CoinJar Exchange balance strings are parsed as Decimal. Open-order reconciliation, internal funding wallets, deposits, withdrawals and ledger history are separate follow-up stages.".into(),
        ] };
    let out = root.join("data/inventory");
    fs::create_dir_all(&out)?;
    let treasury_tmp = out.join("treasury.json.tmp");
    let report_tmp = out.join("inventory_report.json.tmp");
    fs::write(&treasury_tmp, serde_json::to_vec_pretty(&treasury)?)?;
    fs::write(&report_tmp, serde_json::to_vec_pretty(&report)?)?;
    fs::rename(treasury_tmp, out.join("treasury.json"))?;
    fs::rename(report_tmp, out.join("inventory_report.json"))?;

    // Preserve the exact per-account baseline and its capture time. The engine
    // uses this timestamp to apply only later fills, avoiding double counting.
    let baseline_accounts: Vec<Value> = account_reports
        .iter()
        .map(|account| {
            let balances: BTreeMap<String, Value> = rows.iter()
            .filter(|row| row.exchange == account.exchange && row.account_id == account.account_id)
            .map(|row| (row.asset.clone(), json!({
                "total": row.total, "available": row.available, "reserved": row.reserved,
                "in_flight": row.in_flight, "updated_at_ms": now
            }))).collect();
            json!({"venue": account.exchange, "account": account.account_id,
            "captured_at_ms": now, "balances": balances})
        })
        .collect();
    fs::write(
        out.join("account_balances.json"),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1, "accounts": baseline_accounts
        }))?,
    )?;

    println!(
        "Read-only inventory refresh complete: {} accounts, {} assets",
        report.account_count, report.asset_count
    );
    for account in &report.accounts {
        println!("  {}: {} assets", account.exchange, account.asset_count);
    }
    println!("Installed data/inventory/treasury.json and inventory_report.json");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn balance_snapshot_preserves_free_and_locked_amounts() {
        let mut balance = ccxt::types::Balances::default();
        balance.total.insert("BTC".into(), 1.25);
        balance.free.insert("BTC".into(), 1.0);
        balance.used.insert("BTC".into(), 0.25);
        let rows = balance_rows(
            "bitstamp",
            balance,
            "trading",
            &BTreeSet::new(),
            &BTreeSet::new(),
            &AssetRegistry::default(),
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].total, Decimal::from_str("1.25").unwrap());
        assert_eq!(rows[0].available, Decimal::ONE);
        assert_eq!(rows[0].reserved, Decimal::new(25, 2));
    }
    #[test]
    fn normalized_balance_code_is_mapped_to_exchange_native_market_code() {
        let mut identities = AssetRegistry::default();
        identities.insert(arb14_exchange_sweep::engine::assets::AssetMapping {
            venue: "kraken".into(),
            exchange_asset_code: "XXBT".into(),
            canonical_asset: "BTC".into(),
            canonical_asset_id: "native:btc".into(),
            asset_class: arb14_exchange_sweep::engine::assets::AssetClass::Crypto,
            identity_verified: true,
            market_count: 20,
            unit_scale: Decimal::ONE,
            contract_address: None,
            chain: None,
        });
        let mut balance = ccxt::types::Balances::default();
        balance.total.insert("BTC".into(), 0.5);
        balance.free.insert("BTC".into(), 0.5);
        let rows = balance_rows(
            "kraken",
            balance,
            "trading",
            &BTreeSet::new(),
            &BTreeSet::new(),
            &identities,
        )
        .unwrap();
        assert_eq!(rows[0].asset, "XXBT");
    }
    #[test]
    fn excluded_asset_is_not_available_for_arbitrage() {
        let mut balance = ccxt::types::Balances::default();
        balance.total.insert("USDT".into(), 100.0);
        balance.free.insert("USDT".into(), 100.0);
        let excluded = BTreeSet::from(["USDT".to_string()]);
        let rows = balance_rows(
            "bitstamp",
            balance,
            "trading",
            &BTreeSet::new(),
            &excluded,
            &AssetRegistry::default(),
        )
        .unwrap();
        assert_eq!(rows[0].available, Decimal::ZERO);
        assert_eq!(rows[0].classification, "excluded");
    }
}
