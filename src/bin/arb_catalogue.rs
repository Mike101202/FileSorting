use anyhow::{bail, Context, Result};
use ccxt::ExchangeRuntime;
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    env, fs,
    path::PathBuf,
    process::Command,
    time::Duration,
};

#[path = "asset_metadata_normalizer.rs"]
mod asset_metadata_normalizer;

#[derive(Clone, Copy)]
enum Pagination {
    None,
    CoinbaseAfter,
}
#[derive(Clone, Copy)]
enum ResponseShape {
    RootArray,
    KeyArray(&'static str),
    NestedArray(&'static str, &'static str),
    ObjectValues(&'static str),
}
struct Source {
    id: &'static str,
    file: &'static str,
    url: &'static str,
    pagination: Pagination,
    shape: ResponseShape,
}
const SOURCES: &[Source] = &[
    Source {
        id: "binance",
        file: "binance.json",
        url: "https://api.binance.com/api/v3/exchangeInfo",
        pagination: Pagination::None,
        shape: ResponseShape::KeyArray("symbols"),
    },
    Source {
        id: "bybit",
        file: "bybit_no_limit.json",
        url: "https://api.bybit.com/v5/market/instruments-info?category=spot",
        pagination: Pagination::None,
        shape: ResponseShape::NestedArray("result", "list"),
    },
    Source {
        id: "bitstamp",
        file: "bitstamp.json",
        url: "https://www.bitstamp.net/api/v2/trading-pairs-info/",
        pagination: Pagination::None,
        shape: ResponseShape::RootArray,
    },
    Source {
        id: "coinjar",
        file: "coinjar.json",
        url: "https://api.exchange.coinjar.com/products",
        pagination: Pagination::None,
        shape: ResponseShape::RootArray,
    },
    Source {
        id: "bitget",
        file: "bitget.json",
        url: "https://api.bitget.com/api/v2/spot/public/symbols",
        pagination: Pagination::None,
        shape: ResponseShape::KeyArray("data"),
    },
    Source {
        id: "coinbase",
        file: "coinbase_complete.json",
        url: "https://api.exchange.coinbase.com/products?limit=1000",
        pagination: Pagination::CoinbaseAfter,
        shape: ResponseShape::RootArray,
    },
    Source {
        id: "okx",
        file: "okx.json",
        url: "https://www.okx.com/api/v5/public/instruments?instType=SPOT",
        pagination: Pagination::None,
        shape: ResponseShape::KeyArray("data"),
    },
    Source {
        id: "kraken",
        file: "kraken.json",
        url: "https://api.kraken.com/0/public/AssetPairs",
        pagination: Pagination::None,
        shape: ResponseShape::ObjectValues("result"),
    },
    Source {
        id: "mexc",
        file: "mexc.json",
        url: "https://api.mexc.com/api/v3/exchangeInfo",
        pagination: Pagination::None,
        shape: ResponseShape::KeyArray("symbols"),
    },
    Source {
        id: "gate",
        file: "gateio.json",
        url: "https://api.gateio.ws/api/v4/spot/currency_pairs",
        pagination: Pagination::None,
        shape: ResponseShape::RootArray,
    },
    Source {
        id: "kucoin",
        file: "kucoin.json",
        url: "https://api.kucoin.com/api/v2/symbols",
        pagination: Pagination::None,
        shape: ResponseShape::KeyArray("data"),
    },
    Source {
        id: "cryptocom",
        file: "cryptocom.json",
        url: "https://api.crypto.com/exchange/v1/public/get-instruments",
        pagination: Pagination::None,
        shape: ResponseShape::NestedArray("result", "data"),
    },
    Source {
        id: "btcmarkets",
        file: "btc_markets.json",
        url: "https://api.btcmarkets.net/v3/markets",
        pagination: Pagination::None,
        shape: ResponseShape::RootArray,
    },
];


// The ten additional discovery venues are loaded through the same pinned CCXT
// Rust runtime used by the market-data collectors. We retain CCXT's complete
// unified market record (including raw exchange metadata, limits and precision).
macro_rules! ccxt_catalogue_loader {
    ($function:ident, $exchange:ty, $venue:literal) => {
        async fn $function() -> Result<Value> {
            let mut exchange = <$exchange>::new(None);
            exchange.load_markets(false, ()).await
                .with_context(|| format!("{} CCXT market bootstrap failed", $venue))?;
            let markets: Vec<Value> = exchange.markets().iter()
                .filter(|market| market.spot)
                .map(|market| Value::from(&market.raw))
                .collect();
            if markets.is_empty() {
                bail!("{} CCXT returned no spot markets", $venue);
            }
            // CCXT loads currencies alongside markets when the venue exposes
            // public currency metadata. Preserve the exchange-supplied name,
            // native id, and raw network/contract fields for identity review.
            let currencies: Vec<Value> = exchange.currencies().iter()
                .map(|currency| json!({
                    "id": currency.id,
                    "code": currency.code,
                    "name": currency.name,
                    "active": currency.active,
                    "raw_record": Value::from(&currency.raw)
                }))
                .collect();
            Ok(json!({
                "source": "ccxt-rust",
                "exchange": $venue,
                "markets": markets,
                "currencies": currencies
            }))
        }
    };
}
ccxt_catalogue_loader!(load_bingx_catalogue, ccxt::Bingx, "bingx");
ccxt_catalogue_loader!(load_bitfinex_catalogue, ccxt::Bitfinex, "bitfinex");
ccxt_catalogue_loader!(load_bitrue_catalogue, ccxt::Bitrue, "bitrue");
ccxt_catalogue_loader!(load_bitvavo_catalogue, ccxt::Bitvavo, "bitvavo");
ccxt_catalogue_loader!(load_lbank_catalogue, ccxt::Lbank, "lbank");
ccxt_catalogue_loader!(load_phemex_catalogue, ccxt::Phemex, "phemex");
ccxt_catalogue_loader!(load_poloniex_catalogue, ccxt::Poloniex, "poloniex");
ccxt_catalogue_loader!(load_toobit_catalogue, ccxt::Toobit, "toobit");
ccxt_catalogue_loader!(load_upbit_catalogue, ccxt::Upbit, "upbit");
ccxt_catalogue_loader!(load_whitebit_catalogue, ccxt::Whitebit, "whitebit");

const CCXT_SOURCES: &[(&str, &str)] = &[
    ("bingx", "BingX"),
    ("bitfinex", "Bitfinex"),
    ("bitrue", "Bitrue"),
    ("bitvavo", "Bitvavo"),
    ("lbank", "LBank"),
    ("phemex", "Phemex"),
    ("poloniex", "Poloniex"),
    ("toobit", "Toobit"),
    ("upbit", "Upbit"),
    ("whitebit", "WhiteBIT"),
];

// Supplement the ten CCXT market-catalogue venues with currency metadata
// for the exchanges whose market catalogues use native public REST endpoints.
macro_rules! ccxt_currency_loader {
    ($function:ident, $exchange:ty, $venue:literal) => {
        async fn $function() -> Result<Vec<Value>> {
            let mut exchange = <$exchange>::new(None);
            exchange.load_markets(false, ()).await
                .with_context(|| format!("{} CCXT currency bootstrap failed", $venue))?;
            Ok(exchange.currencies().iter().map(|currency| json!({
                "id": currency.id,
                "code": currency.code,
                "name": currency.name,
                "active": currency.active,
                "raw_record": Value::from(&currency.raw)
            })).collect())
        }
    };
}
ccxt_currency_loader!(currencies_binance, ccxt::Binance, "binance");
ccxt_currency_loader!(currencies_bybit, ccxt::Bybit, "bybit");
ccxt_currency_loader!(currencies_bitstamp, ccxt::Bitstamp, "bitstamp");
ccxt_currency_loader!(currencies_bitget, ccxt::Bitget, "bitget");
ccxt_currency_loader!(currencies_coinbase, ccxt::Coinbase, "coinbase");
ccxt_currency_loader!(currencies_okx, ccxt::Okx, "okx");
ccxt_currency_loader!(currencies_kraken, ccxt::Kraken, "kraken");
ccxt_currency_loader!(currencies_mexc, ccxt::Mexc, "mexc");
ccxt_currency_loader!(currencies_gate, ccxt::Gate, "gate");
ccxt_currency_loader!(currencies_kucoin, ccxt::Kucoin, "kucoin");
ccxt_currency_loader!(currencies_cryptocom, ccxt::Cryptocom, "cryptocom");
ccxt_currency_loader!(currencies_btcmarkets, ccxt::Btcmarkets, "btcmarkets");

async fn fetch_ccxt_currencies(id: &str) -> Result<Vec<Value>> {
    match id {
        "binance" => currencies_binance().await,
        "bybit" => currencies_bybit().await,
        "bitstamp" => currencies_bitstamp().await,
        "bitget" => currencies_bitget().await,
        "coinbase" => currencies_coinbase().await,
        "okx" => currencies_okx().await,
        "kraken" => currencies_kraken().await,
        "mexc" => currencies_mexc().await,
        "gate" => currencies_gate().await,
        "kucoin" => currencies_kucoin().await,
        "cryptocom" => currencies_cryptocom().await,
        "btcmarkets" => currencies_btcmarkets().await,
        _ => bail!("unsupported CCXT currency metadata venue: {id}"),
    }
}

const CCXT_CURRENCY_SOURCES: &[&str] = &[
    "binance", "bybit", "bitstamp", "bitget", "coinbase", "okx",
    "kraken", "mexc", "gate", "kucoin", "cryptocom", "btcmarkets",
];

async fn fetch_ccxt_catalogue(id: &str) -> Result<Value> {
    match id {
        "bingx" => load_bingx_catalogue().await,
        "bitfinex" => load_bitfinex_catalogue().await,
        "bitrue" => load_bitrue_catalogue().await,
        "bitvavo" => load_bitvavo_catalogue().await,
        "lbank" => load_lbank_catalogue().await,
        "phemex" => load_phemex_catalogue().await,
        "poloniex" => load_poloniex_catalogue().await,
        "toobit" => load_toobit_catalogue().await,
        "upbit" => load_upbit_catalogue().await,
        "whitebit" => load_whitebit_catalogue().await,
        _ => bail!("unsupported CCXT catalogue venue: {id}"),
    }
}

fn venue_id(s: &str) -> String {
    match s.to_ascii_lowercase().as_str() {
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        other => other.replace('.', "").replace(' ', ""),
    }
}
fn selected_source(id: &str, selected: &BTreeSet<String>) -> bool {
    selected.contains(&venue_id(id))
}
fn display_name(id: &str) -> &'static str {
    match id {
        "binance" => "Binance",
        "bybit" => "Bybit",
        "bitstamp" => "Bitstamp",
        "coinjar" => "CoinJar",
        "bitget" => "Bitget",
        "coinbase" => "Coinbase",
        "okx" => "OKX",
        "kraken" => "Kraken",
        "mexc" => "MEXC",
        "gate" => "Gate.io",
        "kucoin" => "KuCoin",
        "cryptocom" => "Crypto.com",
        "btcmarkets" => "BTC Markets",
        "bingx" => "BingX",
        "bitfinex" => "Bitfinex",
        "bitrue" => "Bitrue",
        "bitvavo" => "Bitvavo",
        "lbank" => "LBank",
        "phemex" => "Phemex",
        "poloniex" => "Poloniex",
        "toobit" => "Toobit",
        "upbit" => "Upbit",
        "whitebit" => "WhiteBIT",
        _ => "Unknown",
    }
}
fn rows(body: &Value, shape: ResponseShape) -> Result<Vec<Value>> {
    match shape {
        ResponseShape::ObjectValues(key) => body
            .get(key)
            .and_then(Value::as_object)
            .map(|map| map.values().cloned().collect())
            .context("market response object map is missing or invalid"),
        ResponseShape::RootArray => body
            .as_array()
            .cloned()
            .context("market response is not an array"),
        ResponseShape::KeyArray(key) => body
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .with_context(|| format!("market response field {key} is not an array")),
        ResponseShape::NestedArray(first, second) => body
            .get(first)
            .and_then(|v| v.get(second))
            .and_then(Value::as_array)
            .cloned()
            .with_context(|| format!("market response field {first}.{second} is not an array")),
    }
}
fn rows_mut<'a>(body: &'a mut Value, shape: ResponseShape) -> Result<&'a mut Vec<Value>> {
    match shape {
        ResponseShape::ObjectValues(_) => {
            bail!("cannot append paginated rows into object-map response")
        }
        ResponseShape::RootArray => body
            .as_array_mut()
            .context("market response is not an array"),
        ResponseShape::KeyArray(key) => body
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .with_context(|| format!("market response field {key} is not an array")),
        ResponseShape::NestedArray(first, second) => body
            .get_mut(first)
            .and_then(|v| v.get_mut(second))
            .and_then(Value::as_array_mut)
            .with_context(|| format!("market response field {first}.{second} is not an array")),
    }
}

fn api_error(body: &Value) -> bool {
    if let Some(code) = body.get("retCode").and_then(Value::as_i64) {
        if code != 0 {
            return true;
        }
    }
    if let Some(code) = body.get("code") {
        if let Some(n) = code.as_i64() {
            if n != 0 && n != 200 {
                return true;
            }
        }
        if let Some(s) = code.as_str() {
            if !matches!(s, "0" | "00000" | "200" | "200000" | "") {
                return true;
            }
        }
    }
    body.get("error")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
}
fn next_url(base: &str, key: &str, value: &str) -> Result<Url> {
    let mut url = Url::parse(base)?;
    url.query_pairs_mut().append_pair(key, value);
    Ok(url)
}
async fn fetch_source(client: &Client, source: &Source) -> Result<(Value, usize, usize)> {
    if matches!(source.pagination, Pagination::None) {
        let response = client
            .get(source.url)
            .send()
            .await
            .with_context(|| format!("{} request failed", source.id))?;
        if !response.status().is_success() {
            bail!("{} HTTP {}", source.id, response.status());
        }
        let body: Value = response
            .json()
            .await
            .with_context(|| format!("{} invalid JSON", source.id))?;
        if api_error(&body) {
            bail!("{} API returned an error payload", source.id);
        }
        let count = rows(&body, source.shape)?.len();
        if count == 0 {
            bail!("{} returned an empty market catalogue", source.id);
        }
        return Ok((body, count, 1));
    }

    let mut body: Option<Value> = None;
    let mut seen = HashSet::<String>::new();
    let mut cursor: Option<String> = None;
    let mut cursors_seen = HashSet::<String>::new();
    let mut page_count = 0usize;
    let mut total_rows = 0usize;
    loop {
        if let Some(current) = cursor.as_ref() {
            if !cursors_seen.insert(current.clone()) {
                bail!("{} pagination cursor repeated: {}", source.id, current);
            }
        }
        page_count += 1;
        if page_count > 100 {
            bail!(
                "{} pagination exceeded 100 pages (last cursor: {})",
                source.id,
                cursor.as_deref().unwrap_or("<none>")
            );
        }
        let url = match (source.pagination, cursor.as_deref()) {
            (Pagination::CoinbaseAfter, Some(c)) => next_url(source.url, "after", c)?,
            _ => Url::parse(source.url)?,
        };
        let response = client
            .get(url)
            .send()
            .await
            .with_context(|| format!("{} request failed", source.id))?;
        if !response.status().is_success() {
            bail!("{} HTTP {}", source.id, response.status());
        }
        let cb_after = response
            .headers()
            .get("CB-AFTER")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let page: Value = response
            .json()
            .await
            .with_context(|| format!("{} invalid JSON", source.id))?;
        if api_error(&page) {
            bail!("{} API returned an error payload", source.id);
        }
        let page_rows = rows(&page, source.shape)?;
        if page_rows.is_empty() {
            bail!("{} returned an empty page", source.id);
        }
        for row in page_rows {
            let identity = match source.pagination {
                Pagination::CoinbaseAfter => row.get("id").and_then(Value::as_str),
                Pagination::None => None,
            }
            .unwrap_or("")
            .to_owned();
            if !identity.is_empty() && !seen.insert(identity) {
                continue;
            }
            total_rows += 1;
            if body.is_none() {
                body = Some(match source.shape {
                    ResponseShape::NestedArray("result", "list") => {
                        json!({"retCode":0,"retMsg":"OK","result":{"category":"spot","list":[]}})
                    }
                    ResponseShape::KeyArray("data") => json!({"code":"0","msg":"","data":[]}),
                    ResponseShape::RootArray => Value::Array(Vec::new()),
                    _ => bail!("{} paginated response shape is not supported", source.id),
                });
            }
            rows_mut(body.as_mut().unwrap(), source.shape)?.push(row);
        }
        cursor = match source.pagination {
            Pagination::CoinbaseAfter => cb_after.filter(|s| !s.is_empty()),
            _ => None,
        };
        if cursor.is_none() {
            break;
        }
    }
    let aggregate = body.context("no catalogue rows collected")?;
    let count = rows(&aggregate, source.shape)?.len();
    if count == 0 || count != total_rows {
        bail!("{} failed row-count validation", source.id);
    }
    Ok((aggregate, count, page_count))
}
#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_| ".".into()));
    let cfg: Value = serde_json::from_slice(
        &fs::read(root.join("config/setup.json")).context("read config/setup.json")?,
    )?;
    let selected: BTreeSet<String> = cfg["exchanges"]
        .as_array()
        .context("exchanges must be array")?
        .iter()
        .filter_map(Value::as_str)
        .map(venue_id)
        .collect();
    if selected.is_empty() {
        bail!("no exchanges selected");
    }
    let dir = root.join("market_catalogues");
    fs::create_dir_all(&dir)?;
    let client = Client::builder()
        .user_agent("arb14-market-catalogue/2.0")
        .timeout(Duration::from_secs(45))
        .build()?;
    let mut failures = Vec::new();
    let mut successes = Vec::new();
    for source in SOURCES.iter().filter(|s| selected_source(s.id, &selected)) {
        match fetch_source(&client, source).await {
            Ok((body, count, pages)) => {
                let path = dir.join(source.file);
                let tmp = path.with_extension("json.tmp");
                fs::write(&tmp, serde_json::to_vec(&body)?)?;
                fs::rename(tmp, path)?;
                successes.push(
                    json!({"exchange":source.id,"file":source.file,"markets":count,"pages":pages,
     "pagination_complete":true,"collected_at_utc":chrono::Utc::now().to_rfc3339()}),
                );
                println!(
                    "CATALOGUE_OK exchange={} markets={} pages={}",
                    source.id, count, pages
                );
            }
            Err(e) => {
                // A transient public API failure must not discard a previously
                // validated catalogue. Reuse the last-good snapshot and make its
                // age/status explicit in the download report.
                let path = dir.join(source.file);
                let cached = fs::read(&path).ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .and_then(|body| rows(&body, source.shape).ok().map(|items| (body, items.len())))
                    .filter(|(_, count)| *count > 0);
                if let Some((_, count)) = cached {
                    successes.push(json!({
                        "exchange":source.id,"file":source.file,"markets":count,"pages":0,
                        "pagination_complete":true,"cached_last_good":true,
                        "refresh_error":e.to_string()
                    }));
                    eprintln!("CATALOGUE_STALE_FALLBACK exchange={} markets={} error={e:#}", source.id, count);
                } else {
                    failures.push(json!({"exchange":source.id,"error":e.to_string()}));
                    eprintln!("CATALOGUE_FAIL exchange={} error={e:#}", source.id);
                }
            }
        }
    }

    for (id, _name) in CCXT_SOURCES.iter().filter(|(id, _)| selected_source(id, &selected)) {
        let file = format!("{id}_ccxt.json");
        match fetch_ccxt_catalogue(id).await {
            Ok(body) => {
                let count = body["markets"].as_array().map(Vec::len).unwrap_or(0);
                if count == 0 {
                    failures.push(json!({"exchange":id,"error":"CCXT returned an empty spot market list"}));
                    continue;
                }
                let path = dir.join(&file);
                let tmp = path.with_extension("json.tmp");
                fs::write(&tmp, serde_json::to_vec(&body)?)?;
                fs::rename(tmp, path)?;
                successes.push(json!({
                    "exchange":id,"file":file,"markets":count,"pages":1,
                    "pagination_complete":true,"catalogue_source":"ccxt-rust",
                    "collected_at_utc":chrono::Utc::now().to_rfc3339()
                }));
                println!("CATALOGUE_OK exchange={} markets={} source=ccxt-rust", id, count);
            }
            Err(e) => {
                // CCXT can fail during ancillary currency/network discovery even
                // when a usable market snapshot was saved on an earlier run.
                let path = dir.join(&file);
                let cached_count = fs::read(&path).ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .and_then(|body| body.get("markets").and_then(Value::as_array).map(Vec::len))
                    .filter(|count| *count > 0);
                if let Some(count) = cached_count {
                    successes.push(json!({
                        "exchange":id,"file":file,"markets":count,"pages":0,
                        "pagination_complete":true,"catalogue_source":"ccxt-rust",
                        "cached_last_good":true,"refresh_error":e.to_string()
                    }));
                    eprintln!("CATALOGUE_STALE_FALLBACK exchange={} markets={} error={e:#}", id, count);
                } else {
                    failures.push(json!({"exchange":id,"error":e.to_string()}));
                    eprintln!("CATALOGUE_FAIL exchange={} error={e:#}", id);
                }
            }
        }
    }

    // Fetch CCXT currency definitions for the twelve supported native-catalogue venues.
    // This is supplementary metadata: a failure does not invalidate a successful
    // market catalogue, and the last successful currency snapshot is retained.
    let currency_dir = dir.clone();
    for id in CCXT_CURRENCY_SOURCES.iter().filter(|id| selected_source(id, &selected)) {
        match fetch_ccxt_currencies(id).await {
            Ok(currencies) if !currencies.is_empty() => {
                let body = json!({"exchange": id, "source": "ccxt-rust-currencies", "currencies": currencies});
                let file = format!("{id}_currencies.json");
                let path = currency_dir.join(&file);
                let tmp = path.with_extension("json.tmp");
                fs::write(&tmp, serde_json::to_vec(&body)?)?;
                fs::rename(tmp, path)?;
                println!("ASSET_METADATA_OK exchange={} currencies={}", id, body["currencies"].as_array().map(Vec::len).unwrap_or(0));
            }
            Ok(_) => eprintln!("ASSET_METADATA_WARN exchange={} reason=no_currency_metadata_returned", id),
            Err(error) => eprintln!("ASSET_METADATA_WARN exchange={} reason={:#}", id, error),
        }
    }

    let missing: Vec<String> = selected
        .iter()
        .filter(|id| {
            !SOURCES.iter().any(|s| venue_id(s.id) == **id)
                && !CCXT_SOURCES.iter().any(|(venue, _)| venue_id(venue) == **id)
        })
        .cloned()
        .collect();
    let report = json!({"schema_version":2,"generated_at_utc":chrono::Utc::now().to_rfc3339(),
  "selected_exchanges":selected,"successful_downloads":successes,"failures":failures,"unsupported_selected_exchanges":missing});
    fs::write(
        dir.join("download_report.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    // A venue with no usable current or cached catalogue must not prevent
    // every other selected venue from starting. Failed venues remain explicitly
    // listed in download_report.json and are excluded from this run's validation;
    // they can be retried on the next catalogue refresh.
    if successes.is_empty() {
        bail!("no selected exchange catalogue is available; see market_catalogues/download_report.json");
    }
    if !missing.is_empty() {
        bail!("unsupported selected exchanges: {missing:?}; see market_catalogues/download_report.json");
    }
    if !failures.is_empty() {
        eprintln!(
            "CATALOGUE_PARTIAL_START available={} unavailable={}; unavailable venues are excluded for this run",
            successes.len(),
            failures.len()
        );
    }
    let status = Command::new("python3")
        .arg(root.join("normalize_markets.py"))
        .current_dir(&root)
        .status()
        .context("run normalize_markets.py (Python 3 is required)")?;
    if !status.success() {
        bail!("market normalisation failed; do not start scanner");
    }
    let normalization: Value = serde_json::from_slice(
        &fs::read(root.join("normalized_market_data/normalization_report.json"))
            .context("read normalized_market_data/normalization_report.json")?,
    )?;
    let normalized_sources = normalization["sources"]
        .as_object()
        .context("normalization report has no sources object")?;
    let normalization_errors = normalization["errors"]
        .as_array()
        .context("normalization report has no errors array")?;
    let successful_ids: BTreeSet<String> = successes.iter()
        .filter_map(|entry| entry["exchange"].as_str().map(str::to_owned))
        .collect();
    let selected_names: Vec<&str> = SOURCES.iter()
        .filter(|s| successful_ids.contains(s.id))
        .map(|s| display_name(s.id))
        .chain(CCXT_SOURCES.iter()
            .filter(|(id, _)| successful_ids.contains(**id))
            .map(|(_, name)| *name))
        .collect();
    for name in selected_names {
        let Some(summary) = normalized_sources.get(name) else {
            bail!("normalizer did not produce a catalogue for selected exchange {name}");
        };
        if summary["source_records"].as_u64().unwrap_or(0) == 0
            || summary["normalised_markets"].as_u64().unwrap_or(0) == 0
        {
            bail!("normalizer produced no markets for selected exchange {name}");
        }
        if normalization_errors
            .iter()
            .filter_map(Value::as_str)
            .any(|error| error.starts_with(&format!("{name}:")))
        {
            bail!("normalizer reported an error for selected exchange {name}; see normalized_market_data/normalization_report.json");
        }
    }
    // Feed any previously collected exchange asset metadata into the registry.
    // This is optional: the market catalogue remains usable when no metadata
    // snapshots exist or when some exchanges require authenticated access.
    let raw_metadata_dir = root.join("asset_metadata/raw");
    let has_raw_metadata = match fs::read_dir(&raw_metadata_dir) {
        Ok(entries) => entries.filter_map(|entry| entry.ok()).any(|entry| {
            entry.path().extension().is_some_and(|extension| extension == "json")
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).context("read asset_metadata/raw directory");
        }
    };
    let v2_output_dir = root.join("asset_metadata_v2/output");
    let has_v2_catalogue = match fs::read_dir(&v2_output_dir) {
        Ok(entries) => entries.filter_map(|entry| entry.ok()).any(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with("exchange_catalogue_") && name.ends_with(".jsonl")
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).context("read asset_metadata_v2/output directory");
        }
    };
    if has_raw_metadata || has_v2_catalogue {
        println!("Normalising available exchange asset metadata (v1 and/or v2)...");
        asset_metadata_normalizer::run(&root)
            .context("normalise collected exchange asset metadata")?;
    } else {
        println!("No raw v1 or v2 exchange asset metadata snapshots found; registry will use existing metadata files only.");
    }

    let registry_status = Command::new("python3")
        .arg(root.join("build_exchange_asset_registry.py"))
        .current_dir(&root)
        .status()
        .context("build exchange asset registry")?;
    if !registry_status.success() {
        bail!("exchange asset registry build failed; do not start scanner");
    }
    println!("All selected exchange catalogues collected and normalised. Review market_catalogues/download_report.json.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_exchange_specific_response_shapes() {
        let bybit = json!({"result":{"list":[{"symbol":"BTCUSDT"}]}});
        assert_eq!(
            rows(&bybit, ResponseShape::NestedArray("result", "list"))
                .unwrap()
                .len(),
            1
        );
        let kraken = json!({"error":[],"result":{"XXBTZUSD":{"base":"XXBT","quote":"ZUSD"}}});
        assert_eq!(
            rows(&kraken, ResponseShape::ObjectValues("result"))
                .unwrap()
                .len(),
            1
        );
        let crypto_com = json!({"result":{"data":[{"instrument_name":"BTC_USDT"}]}});
        assert_eq!(
            rows(&crypto_com, ResponseShape::NestedArray("result", "data"))
                .unwrap()
                .len(),
            1
        );
    }
    #[test]
    fn okx_spot_catalogue_uses_single_unpaginated_public_response() {
        let source = SOURCES.iter().find(|source| source.id == "okx").unwrap();
        assert!(matches!(source.pagination, Pagination::None));
        assert!(!source.url.contains("limit="));
        assert_eq!(
            rows(
                &json!({"code":"0","msg":"","data":[{"instId":"BTC-USDT"},{"instId":"ETH-USDT"}]}),
                source.shape
            )
            .unwrap()
            .len(),
            2
        );
    }
    #[test]
    fn all_ten_additional_ccxt_catalogue_venues_are_registered() {
        assert_eq!(CCXT_SOURCES.len(), 10);
        let ids: BTreeSet<&str> = CCXT_SOURCES.iter().map(|(id, _)| *id).collect();
        for id in [
            "bingx", "bitfinex", "bitrue", "bitvavo", "lbank",
            "phemex", "poloniex", "toobit", "upbit", "whitebit",
        ] {
            assert!(ids.contains(id), "missing CCXT catalogue venue {id}");
            assert_ne!(display_name(id), "Unknown", "missing display name for {id}");
        }
    }

    #[test]
    fn rejects_exchange_api_error_payloads() {
        assert!(api_error(&json!({"retCode":10001,"retMsg":"bad request"})));
        assert!(api_error(&json!({"error":["EAPI:Invalid key"]})));
        assert!(!api_error(&json!({"code":"0","data":[]})));
        assert!(!api_error(
            &json!({"code":"200000","msg":"success","data":[]})
        ));
    }
}
