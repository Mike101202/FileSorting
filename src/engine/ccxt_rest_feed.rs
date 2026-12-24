//! CCXT REST order-book polling for venues without a wired CCXT Pro/native
//! WebSocket adapter. Spot markets are discovered directly from each venue's
//! CCXT market catalogue at startup; no stale local market-list file is needed.
//! These snapshots are monitoring/research data, not low-latency execution data.
use crate::engine::{
    assets::AssetRegistry,
    feed::{AdapterFault, MarketEvent},
    market_registry::MarketSubscription,
    Book, BookHealth, Level, MarketKey,
};
use ccxt::{ExchangeRuntime, Params};
use chrono::Utc;
use futures_util::FutureExt;
use rust_decimal::Decimal;
use std::{
    collections::BTreeSet,
    future::Future,
    panic::AssertUnwindSafe,
    str::FromStr,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

fn level(price: f64, amount: f64) -> Option<Level> {
    Some(Level {
        price: Decimal::from_str(&price.to_string()).ok()?,
        amount: Decimal::from_str(&amount.to_string()).ok()?,
    })
}

fn poll_interval_ms(venue: &str) -> u64 {
    let key = format!("ARB_REST_POLL_INTERVAL_MS_{}", venue.to_ascii_uppercase());
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| (250..=60_000).contains(v))
        .unwrap_or(1_000)
}

fn fault(venue: &str, category: &str, detail: impl ToString) -> AdapterFault {
    AdapterFault {
        venue: venue.into(),
        category: category.into(),
        detail: detail.to_string(),
    }
}

macro_rules! rest_poller {
    ($runner:ident, $exchange:ty, $venue:literal) => {
        async fn $runner(
            assets: AssetRegistry,
            selected_assets: BTreeSet<String>,
            tx: mpsc::Sender<MarketEvent>,
        ) -> std::result::Result<(), AdapterFault> {
            let venue = $venue;
            let mut exchange = <$exchange>::new(None);
            exchange.load_markets(false, ()).await
                .map_err(|e| fault(venue, "market_bootstrap", e))?;
            let loaded = exchange.markets();

            // Treat an absent active flag as unknown (not tradable), and
            // skip markets without a native exchange ID. Never guess either.
            let mut subs: Vec<MarketSubscription> = loaded.iter()
                .filter(|m| m.spot && m.active == Some(true))
                .filter(|m| !m.base.is_empty() && !m.quote.is_empty())
                // Fiat quote markets are valid spot markets; exclude fiat only as the base.
                .filter(|m| !assets.is_fiat(venue, &m.base))
                .filter(|m| {
                    if selected_assets.is_empty() { return true; }
                    let Some(base) = assets.canonical_crypto(venue, &m.base) else { return false; };
                    let Some(quote) = assets.canonical_crypto(venue, &m.quote) else { return false; };
                    base != quote && selected_assets.contains(base) && selected_assets.contains(quote)
                })
                .filter_map(|m| {
                    let native_symbol = m.id.clone()?;
                    Some(MarketSubscription {
                        ccxt_symbol: m.symbol.clone(),
                        market: MarketKey {
                            venue: venue.into(),
                            native_symbol,
                            base: m.base.clone(),
                            quote: m.quote.clone(),
                        },
                    })
                })
                .collect();
            subs.sort_by(|a, b| a.ccxt_symbol.cmp(&b.ccxt_symbol));
            if subs.is_empty() {
                return Err(fault(venue, "no_spot_markets", "CCXT returned no active non-fiat spot markets"));
            }
            eprintln!("FEED_READY venue={} mode=ccxt_rest_round_robin active_spot_markets={}", venue, subs.len());

            // One exchange instance and one worker per venue: the CCXT rate
            // limiter is therefore shared across that venue's market requests.
            let delay = Duration::from_millis(poll_interval_ms(venue));
            let mut cursor = 0usize;
            loop {
                let sub = &subs[cursor % subs.len()];
                cursor = cursor.wrapping_add(1);
                match exchange.fetch_order_book(&sub.ccxt_symbol, Some(100), Params::none()).await {
                    Ok(ob) => {
                        let mut bids: Vec<Level> = ob.bids.iter()
                            .filter_map(|[p, q]| level(*p, *q)).collect();
                        let mut asks: Vec<Level> = ob.asks.iter()
                            .filter_map(|[p, q]| level(*p, *q)).collect();
                        bids.sort_by(|a, b| b.price.cmp(&a.price));
                        asks.sort_by(|a, b| a.price.cmp(&b.price));
                        let received = Utc::now().timestamp_millis();
                        let book = Book {
                            market: sub.market.clone(),
                            bids,
                            asks,
                            received_at_ms: received,
                            // REST nonce values are snapshot identifiers, not proof
                            // that independently fetched snapshots are contiguous.
                            sequence: None,
                            health: BookHealth::Online,
                        };
                        let complete = !book.bids.is_empty() && !book.asks.is_empty();
                        if let Err(e) = book.validate(2_000, received) {
                            tx.send(MarketEvent::MarketFault {
                                market: sub.market.clone(),
                                category: "invalid_rest_snapshot".into(),
                                detail: format!("{}: {e}", sub.ccxt_symbol),
                                received_at_ms: received,
                            }).await.map_err(|e| fault(venue, "event_channel", e))?;
                        } else {
                            tx.send(MarketEvent::Snapshot {
                                book,
                                exchange_ts_ms: ob.timestamp.filter(|timestamp| *timestamp > 0),
                                complete,
                                checksum_valid: true,
                                raw_payload: Some(serde_json::json!({
                                    "source": "ccxt_rest",
                                    "symbol": ob.symbol,
                                    "timestamp": ob.timestamp,
                                    "nonce": ob.nonce,
                                    "bids": ob.bids.iter().map(|[p,q]| [p,q]).collect::<Vec<_>>(),
                                    "asks": ob.asks.iter().map(|[p,q]| [p,q]).collect::<Vec<_>>()
                                })),
                            }).await.map_err(|e| fault(venue, "event_channel", e))?;
                        }
                    }
                    Err(e) => {
                        let received = Utc::now().timestamp_millis();
                        tx.send(MarketEvent::MarketFault {
                            market: sub.market.clone(),
                            category: "rest_order_book".into(),
                            detail: format!("{}: {e}", sub.ccxt_symbol),
                            received_at_ms: received,
                        }).await.map_err(|e| fault(venue, "event_channel", e))?;
                    }
                }
                tokio::time::sleep(delay).await;
            }
        }
    };
}

rest_poller!(poll_bingx, ccxt::Bingx, "bingx");
rest_poller!(poll_bitfinex, ccxt::Bitfinex, "bitfinex");
rest_poller!(poll_bitrue, ccxt::Bitrue, "bitrue");
rest_poller!(poll_bitvavo, ccxt::Bitvavo, "bitvavo");
rest_poller!(poll_lbank, ccxt::Lbank, "lbank");
rest_poller!(poll_phemex, ccxt::Phemex, "phemex");
rest_poller!(poll_poloniex, ccxt::Poloniex, "poloniex");
rest_poller!(poll_toobit, ccxt::Toobit, "toobit");
rest_poller!(poll_upbit, ccxt::Upbit, "upbit");
rest_poller!(poll_whitebit, ccxt::Whitebit, "whitebit");

async fn supervise<F, Fut>(
    venue: String,
    assets: AssetRegistry,
    selected_assets: BTreeSet<String>,
    tx: mpsc::Sender<MarketEvent>,
    runner: F,
) where
    F: Fn(AssetRegistry, BTreeSet<String>, mpsc::Sender<MarketEvent>) -> Fut + Copy + Send + 'static,
    Fut: Future<Output = std::result::Result<(), AdapterFault>> + Send + 'static,
{
    let mut delay = Duration::from_secs(2);
    loop {
        let started = Instant::now();
        let run = AssertUnwindSafe(runner(assets.clone(), selected_assets.clone(), tx.clone())).catch_unwind();
        tokio::pin!(run);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let error = loop {
            tokio::select! {
                result = &mut run => {
                    break match result {
                        Ok(Ok(())) => fault(&venue, "stream_ended", "REST poller ended unexpectedly"),
                        Ok(Err(error)) => error,
                        Err(payload) => fault(&venue, "task_panic", panic_detail(payload)),
                    };
                }
                _ = heartbeat.tick() => {
                    let _ = tx.send(MarketEvent::Heartbeat {
                        venue: venue.clone(),
                        received_at_ms: Utc::now().timestamp_millis(),
                    }).await;
                }
            }
        };
        let _ = tx
            .send(MarketEvent::Fault {
                venue: venue.clone(),
                category: error.category,
                detail: error.detail,
                received_at_ms: Utc::now().timestamp_millis(),
            })
            .await;
        if started.elapsed() >= Duration::from_secs(60) {
            delay = Duration::from_secs(2);
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(60));
    }
}

/// Launch REST snapshot pollers for the ten CCXT venues without a native
/// or CCXT Pro stream. Each poller discovers its own active spot markets from
/// that venue's live CCXT market catalogue.
fn panic_detail(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "CCXT REST poller panicked with a non-string payload".into()
    }
}

pub fn launch_ccxt_rest_feeds(
    assets: &AssetRegistry,
    selected_assets: &BTreeSet<String>,
    tx: mpsc::Sender<MarketEvent>,
    all_venues: bool,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    macro_rules! launch {
        ($venue:literal, $runner:ident) => {{
            eprintln!("FEED_PLAN venue={} mode=ccxt_rest_round_robin interval_ms={} market_source=live_ccxt_catalogue", $venue, poll_interval_ms($venue));
            handles.push(tokio::spawn(supervise(
                $venue.to_string(), assets.clone(), selected_assets.clone(), tx.clone(), $runner
            )));
        }};
    }
    // CCXT Pro's Bitfinex order-book checksum currently panics inside the
    // generated connector. Keep this venue on bounded REST snapshots until
    // the upstream checksum path is reliable.
    launch!("bitfinex", poll_bitfinex);
    if all_venues {
        launch!("bingx", poll_bingx);
        launch!("bitrue", poll_bitrue);
        launch!("bitvavo", poll_bitvavo);
        launch!("lbank", poll_lbank);
        launch!("phemex", poll_phemex);
        launch!("poloniex", poll_poloniex);
        launch!("toobit", poll_toobit);
        launch!("upbit", poll_upbit);
        launch!("whitebit", poll_whitebit);
    }
    handles
}
