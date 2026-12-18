//! Broad, lightweight CCXT Pro ticker feeds.
//!
//! These feeds are for price-difference discovery only. They do not maintain
//! order books. Depth should be requested separately only after the discovery
//! index identifies a promising pair/venue combination.
use crate::engine::{
    assets::AssetRegistry,
    discovery::{PairKey, TickerQuote},
    feed::acquire_market_bootstrap,
    market_registry::{MarketRegistry, MarketSubscription},
};
use ccxt_pro::{ExchangeRuntime, Params};
use chrono::Utc;
use rust_decimal::Decimal;
use std::{collections::BTreeMap, str::FromStr, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle};

fn decimal(value: f64) -> Option<Decimal> {
    if !value.is_finite() || value <= 0.0 { return None; }
    Decimal::from_str(&value.to_string()).ok()
}

fn chunk_size(venue: &str) -> usize {
    let key = format!("ARB_TICKER_CHUNK_{}", venue.to_ascii_uppercase());
    let default = match venue {
        // Bybit subscribes to one ticker topic per market; keep subscription
        // batches conservative. Other venues are similarly chunked to bound
        // subscription payloads and reconnect blast radius.
        "bybit" => 10,
        _ => 100,
    };
    std::env::var(key).ok().and_then(|v| v.parse::<usize>().ok())
        .filter(|v| (1..=500).contains(v)).unwrap_or(default)
}

macro_rules! ticker_stream {
    ($runner:ident, $exchange:ty, $venue:literal) => {
        async fn $runner(
            subs: Vec<MarketSubscription>,
            tx: mpsc::Sender<TickerQuote>,
        ) -> anyhow::Result<()> {
            let venue = $venue;
            let lookup: BTreeMap<String, MarketSubscription> =
                subs.into_iter().map(|s| (s.ccxt_symbol.clone(), s)).collect();
            let symbols: Vec<String> = lookup.keys().cloned().collect();
            if symbols.is_empty() { return Ok(()); }

            let mut exchange = <$exchange>::new(None);
            {
                let _permit = acquire_market_bootstrap().await;
                exchange.load_markets(false, ()).await?;
            }
            loop {
                let tickers = exchange.watch_tickers(Some(symbols.clone()), Params::none()).await?;
                let received = Utc::now().timestamp_millis();
                for (_, ticker) in tickers {
                    let Some(sub) = lookup.get(&ticker.symbol) else { continue; };
                    let (Some(bid), Some(ask)) = (ticker.bid.and_then(decimal), ticker.ask.and_then(decimal)) else { continue; };
                    if bid > ask { continue; }
                    let exchange_at_ms = ticker.timestamp.filter(|ts| *ts > 0);
                    // CCXT's unified symbol normalises venue-specific asset
                    // aliases (for example Kraken XBT -> BTC). Use it for pair
                    // identity rather than raw catalogue asset codes.
                    let Some((base, quote_asset)) = sub.ccxt_symbol.split_once('/') else { continue; };
                    let quote = TickerQuote {
                        venue: venue.into(),
                        symbol: ticker.symbol,
                        pair: PairKey::new(base, quote_asset),
                        bid,
                        ask,
                        received_at_ms: received,
                        exchange_at_ms,
                    };
                    if tx.send(quote).await.is_err() { return Ok(()); }
                }
            }
        }
    };
}

ticker_stream!(ticker_binance, ccxt_pro::Binance, "binance");
ticker_stream!(ticker_mexc, ccxt_pro::Mexc, "mexc");
ticker_stream!(ticker_coinbase, ccxt_pro::Coinbase, "coinbase");
ticker_stream!(ticker_kraken, ccxt_pro::Kraken, "kraken");
ticker_stream!(ticker_gate, ccxt_pro::Gate, "gate");
ticker_stream!(ticker_bybit, ccxt_pro::Bybit, "bybit");
ticker_stream!(ticker_bitget, ccxt_pro::Bitget, "bitget");
ticker_stream!(ticker_okx, ccxt_pro::Okx, "okx");
ticker_stream!(ticker_kucoin, ccxt_pro::Kucoin, "kucoin");
ticker_stream!(ticker_cryptocom, ccxt_pro::Cryptocom, "cryptocom");

async fn supervise<F, Fut>(
    venue: String,
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<TickerQuote>,
    runner: F,
) where
    F: Fn(Vec<MarketSubscription>, mpsc::Sender<TickerQuote>) -> Fut + Copy + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let mut delay = Duration::from_millis(500);
    loop {
        let started = std::time::Instant::now();
        if let Err(error) = runner(subs.clone(), tx.clone()).await {
            eprintln!("TICKER_FEED_FAULT venue={} error={}", venue, error);
        }
        if started.elapsed() >= Duration::from_secs(60) { delay = Duration::from_millis(500); }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

/// Launch venue-wide ticker subscriptions for connectors whose CCXT Pro Rust
/// adapters expose watch_tickers. Each venue is split into bounded symbol
/// batches; no per-market order-book subscriptions are created here.
pub fn launch_ccxt_ticker_feeds(
    markets: &MarketRegistry,
    assets: &AssetRegistry,
    tx: mpsc::Sender<TickerQuote>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    macro_rules! launch {
        ($venue:literal, $runner:ident) => {{
            let subscriptions = markets.ticker_subscriptions_for_venue($venue, assets);
            let size = chunk_size($venue);
            let mut count = 0usize;
            for chunk in subscriptions.chunks(size) {
                handles.push(tokio::spawn(supervise(
                    $venue.to_string(), chunk.to_vec(), tx.clone(), $runner
                )));
                count += 1;
            }
            eprintln!("TICKER_FEED_PLAN venue={} markets={} chunk_size={} connections={}",
                $venue, subscriptions.len(), size, count);
        }};
    }
    launch!("binance", ticker_binance);
    launch!("mexc", ticker_mexc);
    launch!("coinbase", ticker_coinbase);
    launch!("kraken", ticker_kraken);
    launch!("gate", ticker_gate);
    launch!("bybit", ticker_bybit);
    launch!("bitget", ticker_bitget);
    launch!("okx", ticker_okx);
    launch!("kucoin", ticker_kucoin);
    launch!("cryptocom", ticker_cryptocom);
    handles
}
