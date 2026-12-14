use anyhow::{anyhow, Context, Result};
use ccxt_pro::{
    Binance, Bitget, Bitstamp, Bybit, Coinbase, Cryptocom, Gate, Kraken, Kucoin, Mexc, Okx,
    ExchangeRuntime, Params,
};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::timeout;
use tokio_tungstenite::{connect_async, tungstenite::Message};

const SAMPLE_SECONDS: u64 = 15;
const WATCH_TIMEOUT_SECONDS: u64 = 8;

#[derive(Debug, Serialize)]
struct SurveyRow {
    exchange: String,
    adapter: String,
    market: String,
    market_load_ms: u128,
    connect_or_first_book_ms: Option<u128>,
    updates: usize,
    average_gap_ms: Option<f64>,
    max_gap_ms: Option<u128>,
    valid_book_messages: usize,
    status: String,
    detail: String,
}

fn choose_market(markets: &impl MarketKeys) -> Option<String> {
    const PREFERRED: &[&str] = &[
        "BTC/USDT", "BTC/USDC", "BTC/DAI", "BTC/USD1", "ETH/BTC", "XRP/BTC",
        "LTC/BTC", "ETH/USDT", "ETH/USDC", "XRP/USDT", "LTC/USDT",
    ];
    PREFERRED.iter().find(|s| markets.has_market(s)).map(|s| (*s).to_string())
}

trait MarketKeys {
    fn has_market(&self, symbol: &str) -> bool;
}

impl<T> MarketKeys for std::collections::HashMap<String, T> {
    fn has_market(&self, symbol: &str) -> bool { self.contains_key(symbol) }
}

impl<T> MarketKeys for indexmap::IndexMap<String, T> {
    fn has_market(&self, symbol: &str) -> bool { self.contains_key(symbol) }
}

async fn ccxt_survey<E>(name: &str, mut exchange: E) -> SurveyRow
where
    E: ExchangeRuntime,
{
    let mut row = SurveyRow {
        exchange: name.into(), adapter: "CCXT Pro".into(), market: String::new(),
        market_load_ms: 0, connect_or_first_book_ms: None, updates: 0,
        average_gap_ms: None, max_gap_ms: None, valid_book_messages: 0,
        status: "FAILED".into(), detail: String::new(),
    };

    let load_started = Instant::now();
    let markets = match timeout(Duration::from_secs(25), exchange.load_markets(false, ())).await {
        Ok(Ok(markets)) => markets,
        Ok(Err(e)) => { row.detail = format!("load_markets: {e}"); return row; }
        Err(_) => { row.detail = "load_markets timed out after 25s".into(); return row; }
    };
    row.market_load_ms = load_started.elapsed().as_millis();

    let Some(symbol) = choose_market(&markets) else {
        row.status = "NO_CRYPTO_CROSS_MARKET".into();
        row.detail = format!("Loaded {} markets; no preferred crypto/crypto BTC or ETH cross found", markets.len());
        return row;
    };
    row.market = symbol.clone();

    let first_started = Instant::now();
    let first = timeout(
        Duration::from_secs(WATCH_TIMEOUT_SECONDS),
        exchange.watch_order_book(&symbol, Some(10), Params::none()),
    ).await;
    match first {
        Ok(Ok(book)) => {
            row.connect_or_first_book_ms = Some(first_started.elapsed().as_millis());
            row.updates = 1;
            row.valid_book_messages = usize::from(!book.bids.is_empty() && !book.asks.is_empty());
        }
        Ok(Err(e)) => { row.detail = format!("watch_order_book({symbol}): {e}"); return row; }
        Err(_) => { row.detail = format!("No first order-book response within {WATCH_TIMEOUT_SECONDS}s"); return row; }
    }

    let sample_started = Instant::now();
    let deadline = sample_started + Duration::from_secs(SAMPLE_SECONDS);
    let mut last_update = Instant::now();
    let mut gaps = Vec::<u128>::new();

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let wait = remaining.min(Duration::from_secs(WATCH_TIMEOUT_SECONDS));
        match timeout(wait, exchange.watch_order_book(&symbol, Some(10), Params::none())).await {
            Ok(Ok(book)) => {
                let now = Instant::now();
                gaps.push(now.duration_since(last_update).as_millis());
                last_update = now;
                row.updates += 1;
                if !book.bids.is_empty() && !book.asks.is_empty() { row.valid_book_messages += 1; }
            }
            Ok(Err(e)) => { row.detail = format!("stream ended after {} updates: {e}", row.updates); break; }
            Err(_) => {
                if Instant::now() >= deadline { break; }
                row.detail = format!("no update for {}s", WATCH_TIMEOUT_SECONDS);
                break;
            }
        }
    }

    if !gaps.is_empty() {
        row.average_gap_ms = Some(gaps.iter().sum::<u128>() as f64 / gaps.len() as f64);
        row.max_gap_ms = gaps.iter().copied().max();
    }
    if row.valid_book_messages > 0 {
        row.status = if row.detail.is_empty() { "LIVE_BOOK_OK".into() } else { "LIVE_BOOK_PARTIAL".into() };
    } else {
        row.status = "INVALID_OR_EMPTY_BOOK".into();
    }
    if row.detail.is_empty() {
        row.detail = format!("{SAMPLE_SECONDS}s observation; updates are CCXT watch returns, not exchange event timestamps");
    }
    row
}

macro_rules! run_ccxt {
    ($label:literal, $type:ty) => {{
        println!("\n{:<15} loading markets and subscribing...", $label);
        let result = ccxt_survey($label, <$type>::new(None)).await;
        print_row(&result);
        result
    }};
}

fn print_row(r: &SurveyRow) {
    println!(
        "{:<15} {:<22} market={:<12} load={}ms first={:?}ms updates={} avg_gap={:?}ms max_gap={:?}ms valid_books={} {}",
        r.exchange, r.status, r.market, r.market_load_ms, r.connect_or_first_book_ms,
        r.updates, r.average_gap_ms, r.max_gap_ms, r.valid_book_messages, r.detail
    );
}

async fn native_survey(name: &str, endpoint: &str, subscription: serde_json::Value, market: &str, coinjar: bool) -> SurveyRow {
    let mut row = SurveyRow {
        exchange: name.into(), adapter: "Native WebSocket".into(), market: market.into(),
        market_load_ms: 0, connect_or_first_book_ms: None, updates: 0,
        average_gap_ms: None, max_gap_ms: None, valid_book_messages: 0,
        status: "FAILED".into(), detail: String::new(),
    };
    let started = Instant::now();
    let (mut socket, response) = match timeout(Duration::from_secs(15), connect_async(endpoint)).await {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => { row.detail = format!("connect: {e}"); return row; }
        Err(_) => { row.detail = "connection timeout after 15s".into(); return row; }
    };
    if !response.status().is_success() {
        row.detail = format!("WebSocket HTTP status {}", response.status());
        return row;
    }
    if let Err(e) = socket.send(Message::Text(subscription.to_string().into())).await {
        row.detail = format!("subscribe send: {e}");
        return row;
    }

    let deadline = Instant::now() + Duration::from_secs(SAMPLE_SECONDS);
    let mut first_at = None;
    let mut last_update = Instant::now();
    let mut gaps = Vec::<u128>::new();
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match timeout(remaining, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let parsed: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v, Err(_) => continue,
                };
                let event = parsed.get("event").and_then(|v| v.as_str()).unwrap_or("");
                let msg_type = parsed.get("messageType").and_then(|v| v.as_str()).unwrap_or("");
                let payload = parsed.get("payload").unwrap_or(&parsed);
                let has_sides = payload.get("bids").and_then(|v| v.as_array()).is_some()
                    && payload.get("asks").and_then(|v| v.as_array()).is_some();
                let book_event = if coinjar {
                    event == "init" || event == "update"
                } else {
                    msg_type == "orderbookUpdate" || msg_type == "orderbook"
                };
                if book_event && has_sides {
                    let now = Instant::now();
                    if first_at.is_none() {
                        first_at = Some(now);
                        row.connect_or_first_book_ms = Some(started.elapsed().as_millis());
                    } else {
                        gaps.push(now.duration_since(last_update).as_millis());
                    }
                    last_update = now;
                    row.updates += 1;
                    if payload["bids"].as_array().map_or(false, |a| !a.is_empty())
                        && payload["asks"].as_array().map_or(false, |a| !a.is_empty()) {
                        row.valid_book_messages += 1;
                    }
                }
                if parsed.get("event").and_then(|v| v.as_str()) == Some("phx_reply")
                    && parsed["payload"]["status"].as_str() == Some("error") {
                    row.detail = format!("subscription rejected: {parsed}");
                    break;
                }
                if parsed["messageType"].as_str() == Some("error") {
                    row.detail = format!("exchange error: {parsed}");
                    break;
                }
            }
            Ok(Some(Ok(Message::Ping(data)))) => {
                let _ = socket.send(Message::Pong(data)).await;
            }
            Ok(Some(Ok(Message::Close(frame)))) => {
                row.detail = format!("server closed connection: {frame:?}");
                break;
            }
            Ok(Some(Err(e))) => { row.detail = format!("receive: {e}"); break; }
            Ok(None) => { row.detail = "socket ended".into(); break; }
            Err(_) => break,
            _ => {}
        }
    }
    let _ = socket.close(None).await;
    if !gaps.is_empty() {
        row.average_gap_ms = Some(gaps.iter().sum::<u128>() as f64 / gaps.len() as f64);
        row.max_gap_ms = gaps.iter().copied().max();
    }
    row.status = if row.valid_book_messages > 0 { "LIVE_BOOK_OK".into() }
        else if row.updates > 0 { "BOOK_MESSAGES_EMPTY".into() }
        else if row.detail.is_empty() { "NO_BOOK_DATA".into() } else { "FAILED".into() };
    if row.detail.is_empty() {
        row.detail = format!("{SAMPLE_SECONDS}s observation; native event timestamp is not used as receive latency");
    }
    row
}

async fn coinjar_probe() -> SurveyRow {
    // CoinJar documents BTC-USDT as an active product and book:<product-id> as Level-2 channel.
    native_survey(
        "CoinJar",
        "wss://feed.exchange.coinjar.com/socket/websocket",
        serde_json::json!({"topic":"book:BTC-USDT","event":"phx_join","payload":{},"ref":1}),
        "BTC-USDT",
        true,
    ).await
}

async fn btcmarkets_probe() -> SurveyRow {
    let client = reqwest::Client::new();
    let markets: serde_json::Value = match timeout(
        Duration::from_secs(15),
        client.get("https://api.btcmarkets.net/v3/markets").send()
    ).await {
        Ok(Ok(resp)) => match resp.error_for_status().and_then(|r| r.json::<serde_json::Value>()) {
            Ok(v) => v,
            Err(e) => return failed_native("BTC Markets", format!("market catalogue: {e}")),
        },
        Ok(Err(e)) => return failed_native("BTC Markets", format!("market catalogue: {e}")),
        Err(_) => return failed_native("BTC Markets", "market catalogue timed out".into()),
    };
    let market = markets.as_array().and_then(|items| items.iter().find_map(|m| {
        let id = m.get("marketId")?.as_str()?;
        let parts: Vec<&str> = id.split('-').collect();
        if parts.len() == 2 && !["AUD","NZD","USD","EUR","GBP"].contains(&parts[1]) { Some(id.to_string()) } else { None }
    }));
    let Some(market) = market else {
        return failed_native("BTC Markets", "no active crypto/crypto marketId found in public market catalogue".into());
    };
    let subscription = serde_json::json!({
        "marketIds":[market],
        "channels":["orderbookUpdate"],
        "messageType":"subscribe"
    });
    native_survey("BTC Markets", "wss://socket.btcmarkets.net/v2", subscription, &market, false).await
}

fn failed_native(name: &str, detail: String) -> SurveyRow {
    SurveyRow {
        exchange: name.into(), adapter: "Native WebSocket".into(), market: String::new(),
        market_load_ms: 0, connect_or_first_book_ms: None, updates: 0,
        average_gap_ms: None, max_gap_ms: None, valid_book_messages: 0,
        status: "FAILED".into(), detail,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    println!("\n13-EXCHANGE LIVE ORDER-BOOK SURVEY");
    println!("Each venue: market discovery, subscribe, first book, then {SAMPLE_SECONDS}s observation.");
    println!("This is a diagnostic run, not a trading process.\n");

    let mut rows = Vec::new();
    rows.push(run_ccxt!("Binance", Binance));
    rows.push(run_ccxt!("Bybit", Bybit));
    rows.push(run_ccxt!("Bitstamp", Bitstamp));
    rows.push(run_ccxt!("Bitget", Bitget));
    rows.push(run_ccxt!("Coinbase", Coinbase));
    rows.push(run_ccxt!("OKX", Okx));
    rows.push(run_ccxt!("Kraken", Kraken));
    rows.push(run_ccxt!("MEXC", Mexc));
    rows.push(run_ccxt!("Gate.io", Gate));
    rows.push(run_ccxt!("KuCoin", Kucoin));
    rows.push(run_ccxt!("Crypto.com", Cryptocom));

    println!("\n{:<15} native subscription...", "CoinJar");
    let r = coinjar_probe().await; print_row(&r); rows.push(r);
    println!("\n{:<15} native subscription...", "BTC Markets");
    let r = btcmarkets_probe().await; print_row(&r); rows.push(r);

    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    std::fs::create_dir_all("diagnostics")?;
    let path = format!("diagnostics/live_feed_survey_{ts}.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&rows)?)?;

    println!("\nSUMMARY");
    for r in &rows {
        println!("{:<15} {:<24} {} updates={} first={:?}ms", r.exchange, r.status, r.market, r.updates, r.connect_or_first_book_ms);
    }
    println!("\nDetailed results: {path}");
    println!("Live books: {}/{}", rows.iter().filter(|r| r.valid_book_messages > 0).count(), rows.len());
    Ok(())
}
