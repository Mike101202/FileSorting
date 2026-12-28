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
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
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

/// One shared clock and deterministic unordered-pair order for all REST venues.
/// Each venue owns one CCXT client, so a slow venue can skip missed ticks without
/// creating overlapping requests or bypassing that client's rate limiter.
struct RestPollSchedule {
    pair_order: Vec<(String, String)>,
    started_at: Instant,
    interval: Duration,
}

fn market_matches_selected_assets(
    assets: &AssetRegistry,
    venue: &str,
    base_code: &str,
    quote_code: &str,
    selected_assets: &BTreeSet<String>,
) -> bool {
    if selected_assets.is_empty() {
        return true;
    }
    let Some(base) = assets.canonical_market_asset(venue, base_code) else { return false; };
    let Some(quote) = assets.canonical_market_asset(venue, quote_code) else { return false; };
    base != quote && (selected_assets.contains(&base) || selected_assets.contains(&quote))
}

fn selected_pair_order(selected_assets: &BTreeSet<String>) -> Vec<(String, String)> {
    let coins: Vec<&String> = selected_assets.iter().collect();
    let mut pairs = Vec::with_capacity(coins.len().saturating_mul(coins.len().saturating_sub(1)) / 2);
    for i in 0..coins.len() {
        for j in (i + 1)..coins.len() {
            pairs.push((coins[i].clone(), coins[j].clone()));
        }
    }
    pairs
}

fn explorer_pair_poll_interval_ms() -> u64 {
    let configured = std::env::var("ARB_FEED_DATA_DIR")
        .ok()
        .map(|root| std::path::PathBuf::from(root).join("setup/explorer_poll_interval_ms.json"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|value| serde_json::from_str::<u64>(&value).ok());
    configured
        .or_else(|| std::env::var("ARB_EXPLORER_PAIR_POLL_INTERVAL_MS").ok().and_then(|v| v.parse().ok()))
        .filter(|value| (100..=1_500).contains(value))
        .unwrap_or(1_000)
}

macro_rules! poll_market {
    ($exchange:expr, $tx:expr, $venue:expr, $sub:expr, $interval_ms:expr, $last_request_started:expr) => {{
        let tx = $tx;
        let venue = $venue;
        let sub: &MarketSubscription = $sub;
        let request_started = Instant::now();
        let actual_request_gap_ms = (*$last_request_started)
            .map(|previous: Instant| previous.elapsed().as_millis().min(u64::MAX as u128) as u64);
        *$last_request_started = Some(request_started);
        let result = $exchange.fetch_order_book(&sub.ccxt_symbol, Some(100), Params::none()).await;
        let request_latency_ms = request_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let received_at_ms = Utc::now().timestamp_millis();
        let (success, status_code, error_category) = match &result {
            Ok(_) => (true, None, None),
            Err(error) => {
                let detail = error.to_string().to_ascii_lowercase();
                let status = if detail.contains("418") { Some(418) } else if detail.contains("429") { Some(429) } else { None };
                let category = if status == Some(418) || detail.contains("banned") { "ban_or_ip_restriction" }
                    else if status == Some(429) || detail.contains("rate limit") || detail.contains("too many requests") { "rate_limited" }
                    else if detail.contains("timeout") || detail.contains("timed out") { "timeout" }
                    else { "api_error" };
                (false, status, Some(category.to_string()))
            }
        };
        tx.send(MarketEvent::PollMetric {
            venue: venue.to_string(),
            market: sub.ccxt_symbol.clone(),
            interval_ms: $interval_ms,
            actual_request_gap_ms,
            request_latency_ms,
            success,
            status_code,
            error_category: error_category.clone(),
            received_at_ms,
        }).await.map_err(|e| fault(venue, "event_channel", e))?;
        if !success {
            match error_category.as_deref() {
                Some("ban_or_ip_restriction") => tokio::time::sleep(Duration::from_secs(60)).await,
                Some("rate_limited") => tokio::time::sleep(Duration::from_secs(5)).await,
                _ => {}
            }
        }
        match result {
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
    }};
}


macro_rules! rest_poller {
    ($runner:ident, $exchange:ty, $venue:literal) => {
        async fn $runner(
            assets: AssetRegistry,
            selected_assets: BTreeSet<String>,
            schedule: Arc<RestPollSchedule>,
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
                // Fiat quote markets are valid for broad discovery; selected Explorer
                // pairs deliberately contain only two verified crypto identities.
                .filter(|m| !assets.is_fiat(venue, &m.base))
                .filter(|m| market_matches_selected_assets(
                    &assets, venue, &m.base, &m.quote, &selected_assets,
                ))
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
                return Err(fault(venue, "no_spot_markets", "CCXT returned no active eligible spot markets"));
            }

            let delay = Duration::from_millis(poll_interval_ms(venue));
            if schedule.pair_order.is_empty() {
                eprintln!("FEED_READY venue={} mode=ccxt_rest_round_robin active_spot_markets={}", venue, subs.len());
            } else {
                eprintln!("FEED_READY venue={} mode=ccxt_rest_pair_batch active_spot_markets={} unordered_pairs={} pair_interval_ms={}",
                    venue, subs.len(), schedule.pair_order.len(), schedule.interval.as_millis());
            }

            // Poll every verified native market involving at least one selected
            // target asset. The UI interval is a start-to-start target, not an
            // extra delay added after each request completes.
            let mut last_request_started: Option<Instant> = None;
            let mut cursor = 0usize;
            let mut interval_ms = explorer_pair_poll_interval_ms();
            let mut next_tick = tokio::time::Instant::now();
            loop {
                interval_ms = explorer_pair_poll_interval_ms();
                tokio::time::sleep_until(next_tick).await;
                let sub = &subs[cursor % subs.len()];
                cursor = cursor.wrapping_add(1);
                poll_market!(&mut exchange, &tx, venue, sub, interval_ms, &mut last_request_started);

                // Schedule from the previous request-start deadline. If the
                // exchange call ran long, skip missed ticks and resume now;
                // never add a full interval on top of request latency.
                next_tick += Duration::from_millis(interval_ms);
                let now = tokio::time::Instant::now();
                if next_tick < now {
                    next_tick = now;
                }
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
    schedule: Arc<RestPollSchedule>,
    tx: mpsc::Sender<MarketEvent>,
    runner: F,
) where
    F: Fn(AssetRegistry, BTreeSet<String>, Arc<RestPollSchedule>, mpsc::Sender<MarketEvent>) -> Fut + Copy + Send + 'static,
    Fut: Future<Output = std::result::Result<(), AdapterFault>> + Send + 'static,
{
    let mut delay = Duration::from_secs(2);
    loop {
        let started = Instant::now();
        let run = AssertUnwindSafe(runner(assets.clone(), selected_assets.clone(), schedule.clone(), tx.clone())).catch_unwind();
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
    let schedule = Arc::new(RestPollSchedule {
        pair_order: selected_pair_order(selected_assets),
        started_at: Instant::now(),
        interval: Duration::from_millis(explorer_pair_poll_interval_ms()),
    });
    macro_rules! launch {
        ($venue:literal, $runner:ident) => {{
            let mode = if schedule.pair_order.is_empty() { "ccxt_rest_round_robin" } else { "ccxt_rest_pair_batch" };
            eprintln!("FEED_PLAN venue={} mode={} interval_ms={} market_source=live_ccxt_catalogue",
                $venue, mode, if schedule.pair_order.is_empty() { poll_interval_ms($venue) } else { schedule.interval.as_millis() as u64 });
            handles.push(tokio::spawn(supervise(
                $venue.to_string(), assets.clone(), selected_assets.clone(), schedule.clone(), tx.clone(), $runner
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

#[cfg(test)]
mod schedule_tests {
    use super::selected_pair_order;
    use std::collections::BTreeSet;

    #[test]
    fn seven_selected_coins_produce_twenty_one_unordered_pairs() {
        let coins = BTreeSet::from([
            "native:btc".to_string(),
            "native:eth".to_string(),
            "native:sol".to_string(),
            "native:ada".to_string(),
            "native:xrp".to_string(),
            "native:ltc".to_string(),
            "native:dot".to_string(),
        ]);
        let pairs = selected_pair_order(&coins);
        assert_eq!(pairs.len(), 21);
        let unique: BTreeSet<_> = pairs.iter().cloned().collect();
        assert_eq!(unique.len(), 21);
        assert!(pairs.iter().all(|(a, b)| a < b));
    }

    #[test]
    fn selected_pair_order_is_deterministic_and_does_not_duplicate_inverse_pairs() {
        let coins = BTreeSet::from([
            "native:btc".to_string(),
            "native:eth".to_string(),
            "native:xrp".to_string(),
        ]);
        let pairs = selected_pair_order(&coins);
        assert_eq!(pairs, vec![
            ("native:btc".into(), "native:eth".into()),
            ("native:btc".into(), "native:xrp".into()),
            ("native:eth".into(), "native:xrp".into()),
        ]);
    }
}

#[cfg(test)]
mod selected_market_tests {
    use super::*;
    use crate::engine::assets::{AssetClass, AssetMapping};

    fn insert(assets: &mut AssetRegistry, venue: &str, code: &str, id: &str, class: AssetClass) {
        assets.insert(AssetMapping {
            venue: venue.into(),
            exchange_asset_code: code.into(),
            canonical_asset: code.into(),
            canonical_asset_id: id.into(),
            asset_class: class,
            identity_verified: true,
            market_count: 1,
            unit_scale: Decimal::ONE,
            contract_address: None,
            chain: None,
        });
    }

    #[test]
    fn selected_target_includes_verified_stablecoin_and_fiat_quote_markets() {
        let mut assets = AssetRegistry::default();
        insert(&mut assets, "venue_a", "BTC", "native:btc", AssetClass::Crypto);
        insert(&mut assets, "venue_a", "USDT", "stablecoin:usdt", AssetClass::Stablecoin);
        insert(&mut assets, "venue_a", "USD", "fiat:usd", AssetClass::Fiat);
        let selected = BTreeSet::from(["native:btc".to_string()]);
        assert!(market_matches_selected_assets(&assets, "venue_a", "BTC", "USDT", &selected));
        assert!(market_matches_selected_assets(&assets, "venue_a", "BTC", "USD", &selected));
    }

    #[test]
    fn selected_target_does_not_join_unverified_or_unrelated_markets() {
        let mut assets = AssetRegistry::default();
        insert(&mut assets, "venue_a", "BTC", "native:btc", AssetClass::Crypto);
        insert(&mut assets, "venue_a", "ETH", "native:eth", AssetClass::Crypto);
        let selected = BTreeSet::from(["native:btc".to_string()]);
        assert!(market_matches_selected_assets(&assets, "venue_a", "BTC", "ETH", &selected));
        assert!(!market_matches_selected_assets(&assets, "venue_a", "DOGE", "USDT", &selected));
    }
}

