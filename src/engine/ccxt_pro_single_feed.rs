//! CCXT Pro single-market WebSocket feeds for venues whose connector does not
//! expose a reliable multi-symbol order-book subscription. Connections are
//! deliberately bounded per venue; REST pollers remain disabled for these
//! venues once this module is launched.
use crate::engine::{
    assets::AssetRegistry,
    feed::{acquire_market_bootstrap, AdapterFault, MarketEvent},
    market_registry::{MarketRegistry, MarketSubscription},
    Book, BookHealth, Level,
};
use ccxt::Params;
use ccxt_pro::ExchangeRuntime;
use chrono::Utc;
use futures_util::FutureExt;
use rust_decimal::Decimal;
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    str::FromStr,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

fn fault(venue: &str, category: &str, detail: impl ToString) -> AdapterFault {
    AdapterFault {
        venue: venue.into(),
        category: category.into(),
        detail: detail.to_string(),
    }
}
fn level(price: f64, amount: f64) -> Option<Level> {
    Some(Level {
        price: Decimal::from_str(&price.to_string()).ok()?,
        amount: Decimal::from_str(&amount.to_string()).ok()?,
    })
}

// The current market catalogue has no consistently comparable 24h turnover
// field across venues. Prefer major base assets, then stable/fiat quote markets;
// never pretend this ordering is a liquidity ranking. Raise the per-venue cap
// after a volume-ranked selector is wired to the ticker catalogue.
fn asset_priority(base: &str) -> usize {
    match base.to_ascii_uppercase().as_str() {
        "BTC" => 0,
        "ETH" => 1,
        "SOL" => 2,
        "XRP" => 3,
        "BNB" => 4,
        "DOGE" => 5,
        "ADA" => 6,
        "LTC" => 7,
        "TRX" => 8,
        "LINK" => 9,
        "AVAX" => 10,
        "DOT" => 11,
        "BCH" => 12,
        "XLM" => 13,
        _ => 100,
    }
}
fn quote_priority(quote: &str) -> usize {
    match quote.to_ascii_uppercase().as_str() {
        "USDT" => 0,
        "USDC" => 1,
        "USD" => 2,
        "BTC" => 3,
        "ETH" => 4,
        "EUR" => 5,
        "AUD" => 6,
        _ => 20,
    }
}
fn max_markets(venue: &str) -> Option<usize> {
    const SAFE_DEFAULT_PER_VENUE: usize = 8;
    const MAX_CONFIGURED_PER_VENUE: usize = 256;
    let key = format!("ARB_WS_MAX_MARKETS_{}", venue.to_ascii_uppercase());
    Some(
        std::env::var(key)
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|limit| (1..=MAX_CONFIGURED_PER_VENUE).contains(limit))
            .unwrap_or(SAFE_DEFAULT_PER_VENUE),
    )
}
fn select_market_candidates(mut subs: Vec<MarketSubscription>, cap: usize) -> Vec<MarketSubscription> {
    // Select across quote currencies before spending remaining connections on
    // additional markets in the same quote. This prevents USDT-heavy catalogues
    // from consuming every WebSocket slot.
    let mut by_quote = std::collections::BTreeMap::<String, Vec<MarketSubscription>>::new();
    for sub in subs.drain(..) {
        by_quote.entry(sub.market.quote.to_ascii_uppercase()).or_default().push(sub);
    }
    for markets in by_quote.values_mut() {
        markets.sort_by_key(|s| (asset_priority(&s.market.base), s.ccxt_symbol.clone()));
    }
    let mut quotes: Vec<String> = by_quote.keys().cloned().collect();
    quotes.sort_by_key(|quote| (quote_priority(quote), quote.clone()));

    let mut selected = Vec::with_capacity(cap.min(by_quote.values().map(Vec::len).sum()));
    while selected.len() < cap {
        let mut added = false;
        for quote in &quotes {
            if let Some(markets) = by_quote.get_mut(quote) {
                if !markets.is_empty() && selected.len() < cap {
                    selected.push(markets.remove(0));
                    added = true;
                }
            }
        }
        if !added { break; }
    }
    selected
}

fn selected_markets(subs: Vec<MarketSubscription>, venue: &str) -> Vec<MarketSubscription> {
    // Keep startup and connection load bounded while diversifying quote currencies.
    select_market_candidates(subs, max_markets(venue).unwrap_or(8))
}

macro_rules! ccxt_single_symbol_stream {
    ($runner:ident, $exchange:ty, $venue:literal) => {
        async fn $runner(sub: MarketSubscription, tx: mpsc::Sender<MarketEvent>)
            -> std::result::Result<(), AdapterFault>
        {
            let venue = $venue;
            let mut exchange = <$exchange>::new(None);
            {
                let _bootstrap_permit = acquire_market_bootstrap().await;
                exchange.load_markets(false, ()).await.map_err(|e| fault(venue, "market_bootstrap", e))?;
            }
            loop {
                let ob = exchange.watch_order_book(&sub.ccxt_symbol, Some(100), Params::none()).await
                    .map_err(|e| fault(venue, "websocket_orderbook", format!("{}: {e}", sub.ccxt_symbol)))?;
                let bids: Vec<Level> = ob.bids.iter().filter_map(|[p,q]| level(*p,*q)).collect();
                let asks: Vec<Level> = ob.asks.iter().filter_map(|[p,q]| level(*p,*q)).collect();
                let received = Utc::now().timestamp_millis();
                let book = Book {
                    market: sub.market.clone(), bids, asks, received_at_ms: received,
                    // The unified CCXT nonce is exchange-specific and not guaranteed to be a
                    // monotonic full-snapshot sequence across reconnects.
                    sequence: None,
                    health: BookHealth::Online,
                };
                let complete = !book.bids.is_empty() && !book.asks.is_empty();
                if let Err(e) = book.validate(2_000, received) {
                    tx.send(MarketEvent::MarketFault {
                        market: sub.market.clone(), category: "invalid_websocket_book".into(),
                        detail: format!("{}: {e}", sub.ccxt_symbol), received_at_ms: received,
                    }).await.map_err(|e| fault(venue, "event_channel", e))?;
                    // A malformed/crossed snapshot means this local WS book is
                    // no longer trustworthy. Reconnect and obtain a fresh
                    // exchange snapshot instead of looping on the same bad state.
                    return Err(fault(venue, "invalid_order_book", format!("{}: {e}", sub.ccxt_symbol)));
                }
                let raw_payload = Some(serde_json::json!({
                    "source":"ccxt_pro_watch_order_book",
                    "symbol":ob.symbol,
                    "timestamp":ob.timestamp,
                    "nonce":ob.nonce,
                    "bids":book.bids,
                    "asks":book.asks
                }));
                tx.send(MarketEvent::Snapshot {
                    book, exchange_ts_ms: ob.timestamp.filter(|t| *t > 0),
                    complete, checksum_valid: true, raw_payload,
                }).await.map_err(|e| fault(venue, "event_channel", e))?;
            }
        }
    };
}

ccxt_single_symbol_stream!(stream_bingx, ccxt_pro::Bingx, "bingx");
ccxt_single_symbol_stream!(stream_bitrue, ccxt_pro::Bitrue, "bitrue");
ccxt_single_symbol_stream!(stream_bitvavo, ccxt_pro::Bitvavo, "bitvavo");
ccxt_single_symbol_stream!(stream_lbank, ccxt_pro::Lbank, "lbank");
ccxt_single_symbol_stream!(stream_phemex, ccxt_pro::Phemex, "phemex");
ccxt_single_symbol_stream!(stream_poloniex, ccxt_pro::Poloniex, "poloniex");
ccxt_single_symbol_stream!(stream_toobit, ccxt_pro::Toobit, "toobit");
ccxt_single_symbol_stream!(stream_upbit, ccxt_pro::Upbit, "upbit");
ccxt_single_symbol_stream!(stream_whitebit, ccxt_pro::Whitebit, "whitebit");

fn panic_detail(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "CCXT task panicked with a non-string payload".into()
    }
}

async fn supervise<F, Fut>(
    venue: String,
    sub: MarketSubscription,
    tx: mpsc::Sender<MarketEvent>,
    runner: F,
) where
    F: Fn(MarketSubscription, mpsc::Sender<MarketEvent>) -> Fut + Copy + Send + 'static,
    Fut: Future<Output = std::result::Result<(), AdapterFault>> + Send + 'static,
{
    let mut delay = Duration::from_millis(500);
    loop {
        let started = Instant::now();
        let run = AssertUnwindSafe(runner(sub.clone(), tx.clone())).catch_unwind();
        tokio::pin!(run);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let error = loop {
            tokio::select! {
                result = &mut run => break match result {
                    Ok(Ok(())) => fault(&venue, "stream_ended", "WebSocket task ended unexpectedly"),
                    Ok(Err(error)) => error,
                    Err(payload) => fault(&venue, "task_panic", panic_detail(payload)),
                },
                _ = heartbeat.tick() => {
                    let _ = tx.send(MarketEvent::Heartbeat {
                        venue: venue.clone(), received_at_ms: Utc::now().timestamp_millis(),
                    }).await;
                }
            }
        };
        let rate_limited = error.detail.contains("429") || error.detail.contains("DDoSProtection");
        let _ = tx
            .send(MarketEvent::Fault {
                venue: venue.clone(),
                category: error.category,
                detail: format!("{}: {}", sub.ccxt_symbol, error.detail),
                received_at_ms: Utc::now().timestamp_millis(),
            })
            .await;
        if rate_limited {
            delay = Duration::from_secs(30);
        } else if started.elapsed() >= Duration::from_secs(60) {
            delay = Duration::from_millis(500);
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

pub fn launch_ccxt_pro_single_symbol_feeds(
    markets: &MarketRegistry,
    assets: &AssetRegistry,
    tx: mpsc::Sender<MarketEvent>,
    selected_coin_filter: bool,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    macro_rules! launch {
        ($venue:literal, $runner:ident) => {{
            let all = markets.subscriptions_for_venue($venue, assets);
            let total = all.len();
            let selected = if selected_coin_filter { all } else { selected_markets(all, $venue) };
            for sub in selected.iter().cloned() {
                handles.push(tokio::spawn(supervise($venue.into(), sub, tx.clone(), $runner)));
            }
            eprintln!(
                "FEED_PLAN venue={} mode=ccxt_pro_single_symbol_ws selected_markets={} catalogue_markets={} effective_market_limit={} connections=one_per_selected_market",
                $venue, selected.len(), total, max_markets($venue).unwrap_or(0)
            );
        }};
    }
    launch!("bingx", stream_bingx);
    launch!("bitrue", stream_bitrue);
    launch!("bitvavo", stream_bitvavo);
    launch!("lbank", stream_lbank);
    launch!("phemex", stream_phemex);
    launch!("poloniex", stream_poloniex);
    launch!("toobit", stream_toobit);
    launch!("upbit", stream_upbit);
    launch!("whitebit", stream_whitebit);
    handles
}

#[cfg(test)]
mod tests {
    use super::{asset_priority, quote_priority, select_market_candidates};
    use crate::engine::{market_registry::MarketSubscription, MarketKey};
    #[test]
    fn major_assets_are_selected_before_long_tail_assets() {
        assert!(asset_priority("BTC") < asset_priority("ETH"));
        assert!(asset_priority("ETH") < asset_priority("UNKNOWN"));
    }
    #[test]
    fn capped_selection_covers_distinct_quote_currencies_before_repeating() {
        let subscriptions = ["USDT", "USDT", "USDT", "USDC", "USD", "BTC", "EUR"]
            .into_iter().enumerate().map(|(i, quote)| MarketSubscription {
                ccxt_symbol: format!("COIN{i}/{quote}"),
                market: MarketKey {
                    venue: "test".into(),
                    native_symbol: format!("COIN{i}{quote}"),
                    base: format!("COIN{i}"),
                    quote: quote.into(),
                },
            }).collect();
        let selected = select_market_candidates(subscriptions, 5);
        let quotes: std::collections::BTreeSet<_> =
            selected.iter().map(|s| s.market.quote.as_str()).collect();
        assert_eq!(selected.len(), 5);
        assert_eq!(quotes.len(), 5);
    }

    #[test]
    fn stable_quotes_are_prioritised() {
        assert!(quote_priority("USDT") < quote_priority("AUD"));
    }
}
