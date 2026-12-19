use crate::engine::{
    assets::AssetRegistry,
    feed::{acquire_market_bootstrap, AdapterFault, MarketEvent},
    market_registry::{MarketRegistry, MarketSubscription},
    Book, BookHealth, Level, MarketKey,
};
use ccxt_pro::{ExchangeRuntime, Params};
use chrono::Utc;
use futures_util::FutureExt;
use rust_decimal::Decimal;
use std::{
    collections::BTreeMap,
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

macro_rules! ccxt_streamer{
 ($fn_name:ident,$exchange:ty,$venue:literal)=>{
  async fn $fn_name(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
   let venue=$venue;
   let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.ccxt_symbol.clone(),s.market.clone())).collect();
   let symbols:Vec<String>=lookup.keys().cloned().collect();
   if symbols.is_empty(){return Ok(());}
   let mut exchange=<$exchange>::new(None);
   {
    let _bootstrap_permit = acquire_market_bootstrap().await;
    exchange.load_markets(false,()).await.map_err(|e|AdapterFault{venue:venue.into(),category:"market_bootstrap".into(),detail:e.to_string()})?;
   }
   loop{
    let ob=exchange.watch_order_book_for_symbols(symbols.clone(),None,Params::none()).await
     .map_err(|e|AdapterFault{venue:venue.into(),category:"websocket_orderbook".into(),detail:e.to_string()})?;
    let Some(symbol)=ob.symbol.as_ref()else{continue;};
    let Some(market)=lookup.get(symbol)else{continue;};
    let bids:Vec<Level>=ob.bids.iter().filter_map(|[p,q]|level(*p,*q)).collect();
    let asks:Vec<Level>=ob.asks.iter().filter_map(|[p,q]|level(*p,*q)).collect();
    let received=Utc::now().timestamp_millis();
    // Preserve the complete CCXT-normalised depth in the event journal without
    // requiring the upstream OrderBook type itself to implement Serialize.
    let raw_payload=Some(serde_json::json!({
     "symbol":symbol,"timestamp":ob.timestamp,"nonce":ob.nonce,
     "bids":bids.clone(),"asks":asks.clone()
    }));
    let book=Book{market:market.clone(),bids,asks,received_at_ms:received,
     // CCXT Pro exposes an exchange-specific nonce, not a portable monotonic snapshot sequence.
     sequence:None,health:BookHealth::Online};
    let complete=!book.bids.is_empty()&&!book.asks.is_empty();
    tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:ob.timestamp,complete,checksum_valid:true,raw_payload}).await
     .map_err(|e|AdapterFault{venue:venue.into(),category:"event_channel_closed".into(),detail:e.to_string()})?;
   }
  }
 }
}

ccxt_streamer!(stream_binance, ccxt_pro::Binance, "binance");
ccxt_streamer!(stream_bybit, ccxt_pro::Bybit, "bybit");
ccxt_streamer!(stream_bitget, ccxt_pro::Bitget, "bitget");
ccxt_streamer!(stream_okx, ccxt_pro::Okx, "okx");
ccxt_streamer!(stream_kucoin, ccxt_pro::Kucoin, "kucoin");
ccxt_streamer!(stream_cryptocom, ccxt_pro::Cryptocom, "cryptocom");

fn panic_detail(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "CCXT task panicked with a non-string payload".into()
    }
}

async fn supervise_chunk<F, Fut>(
    venue: String,
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
    runner: F,
) where
    F: Fn(Vec<MarketSubscription>, mpsc::Sender<MarketEvent>) -> Fut + Copy + Send + 'static,
    Fut: Future<Output = std::result::Result<(), AdapterFault>> + Send + 'static,
{
    let mut delay = Duration::from_millis(500);
    loop {
        let started = Instant::now();
        let run = AssertUnwindSafe(runner(subs.clone(), tx.clone())).catch_unwind();
        tokio::pin!(run);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let fault = loop {
            tokio::select! {
             result=&mut run=>{
              break match result{
               Ok(Ok(()))=>AdapterFault{venue:venue.clone(),category:"stream_ended".into(),detail:"CCXT stream ended unexpectedly".into()},
               Ok(Err(e))=>e,
               Err(payload)=>AdapterFault{venue:venue.clone(),category:"task_panic".into(),detail:panic_detail(payload)},
              };
             }
             _=heartbeat.tick()=>{
              let _=tx.send(MarketEvent::Heartbeat{venue:venue.clone(),received_at_ms:Utc::now().timestamp_millis()}).await;
             }
            }
        };
        let rate_limited = fault.detail.contains("429") || fault.detail.contains("DDoSProtection");
        let _ = tx
            .send(MarketEvent::Fault {
                venue: venue.clone(),
                category: fault.category,
                detail: fault.detail,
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

/// CCXT Pro's documented multi-symbol order-book method is not implemented
/// by every exchange. Keep this capability list explicit: attempting the
/// method on an unsupported connector creates a reconnect loop that never
/// produces a usable book.
pub fn supports_multi_symbol(venue: &str) -> bool {
    matches!(
        venue,
        "binance" | "bitget" | "bybit" | "cryptocom" | "kucoin" | "okx"
    )
}

fn configured_chunk_size(venue: &str) -> usize {
    let key = format!("ARB_FEED_CHUNK_{}", venue.to_ascii_uppercase());
    // Bybit's CCXT Pro multi-symbol order-book implementation accepts at most
    // ten symbols in a subscription. Binance supports up to 1024 streams per
    // connection; keeping its catalogue in one chunk avoids repeatedly loading
    // spot + futures metadata and exhausting REST request weight.
    let default = match venue {
        "bybit" => 10,
        "binance" => 1000,
        _ => 100,
    };
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| (1..=1000).contains(v))
        .unwrap_or(default)
}

/// Launch only connectors whose CCXT Pro implementation supports multiplexed
/// order books. Unsupported venues are reported explicitly instead of entering
/// a permanent reconnect loop. They need dedicated native multiplexed adapters.
pub fn launch_ccxt_feeds(
    markets: &MarketRegistry,
    assets: &AssetRegistry,
    tx: mpsc::Sender<MarketEvent>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    macro_rules! launch {
        ($venue:literal,$runner:ident) => {
            let subscriptions = markets.subscriptions_for_venue($venue, assets);
            let chunk_size = configured_chunk_size($venue);
            let mut chunks = 0usize;
            for chunk in subscriptions.chunks(chunk_size) {
                let subs = chunk.to_vec();
                let tx2 = tx.clone();
                let venue = $venue.to_string();
                handles.push(tokio::spawn(supervise_chunk(venue, subs, tx2, $runner)));
                chunks += 1;
            }
            eprintln!(
                "FEED_PLAN venue={} markets={} mode=ccxt_multi_symbol chunk_size={} connections={}",
                $venue,
                subscriptions.len(),
                chunk_size,
                chunks
            );
        };
    }
    launch!("binance", stream_binance);
    launch!("bybit", stream_bybit);
    launch!("bitget", stream_bitget);
    launch!("cryptocom", stream_cryptocom);
    launch!("kucoin", stream_kucoin);
    launch!("okx", stream_okx);
    handles
}

#[cfg(test)]
mod capability_tests {
    use super::supports_multi_symbol;
    #[test]
    fn multi_symbol_capabilities_are_not_assumed_for_every_ccxt_venue() {
        for venue in ["binance", "bitget", "bybit", "cryptocom", "kucoin", "okx"] {
            assert!(supports_multi_symbol(venue), "{venue}");
        }
        for venue in ["bitstamp", "coinbase", "kraken", "mexc", "gate"] {
            assert!(!supports_multi_symbol(venue), "{venue}");
        }
    }
}
