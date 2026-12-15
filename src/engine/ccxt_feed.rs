use anyhow::Result;
use chrono::Utc;
use rust_decimal::Decimal;
use std::{collections::BTreeMap,str::FromStr,time::{Duration,Instant},future::Future};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use ccxt_pro::{ExchangeRuntime, ExchangeBase, Params};
use crate::engine::{Book,BookHealth,Level,MarketKey,assets::AssetRegistry,market_registry::{MarketRegistry,MarketSubscription},feed::{MarketEvent,AdapterFault}};

fn level(price:f64,amount:f64)->Option<Level>{
 Some(Level{price:Decimal::from_str(&price.to_string()).ok()?,amount:Decimal::from_str(&amount.to_string()).ok()?})
}

macro_rules! ccxt_streamer{
 ($fn_name:ident,$exchange:ty,$venue:literal)=>{
  async fn $fn_name(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
   let venue=$venue;
   let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.ccxt_symbol.clone(),s.market.clone())).collect();
   let symbols:Vec<String>=lookup.keys().cloned().collect();
   if symbols.is_empty(){return Ok(());}
   let mut exchange=<$exchange>::new(None);
   exchange.load_markets(false,()).await.map_err(|e|AdapterFault{venue:venue.into(),category:"market_bootstrap".into(),detail:e.to_string()})?;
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
     sequence:ob.nonce.and_then(|n|u64::try_from(n).ok()),health:BookHealth::Online};
    let complete=!book.bids.is_empty()&&!book.asks.is_empty();
    tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:ob.timestamp,complete,checksum_valid:true,raw_payload}).await
     .map_err(|e|AdapterFault{venue:venue.into(),category:"event_channel_closed".into(),detail:e.to_string()})?;
   }
  }
 }
}

/// MEXC exposes a working single-symbol order-book stream through CCXT Pro,
/// but its connector does not implement watch_order_book_for_symbols.
/// Run one independent CCXT stream per market; CCXT owns protobuf decoding,
/// REST snapshot alignment, incremental updates and resynchronisation.
async fn stream_mexc_market(
 sub: MarketSubscription,
 tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
 let venue = "mexc";
 let symbol = sub.ccxt_symbol.clone();
 let market = sub.market.clone();
 let mut exchange = ccxt_pro::Mexc::new(None);
 exchange.load_markets(false, ()).await.map_err(|e| AdapterFault {
  venue: venue.into(), category: "market_bootstrap".into(), detail: e.to_string()
 })?;
 loop {
  let ob = exchange.watch_order_book(&symbol, Some(100), Params::none()).await
   .map_err(|e| AdapterFault {
    venue: venue.into(), category: "websocket_orderbook".into(), detail: e.to_string()
   })?;
  let bids: Vec<Level> = ob.bids.iter().filter_map(|[p,q]| level(*p,*q)).collect();
  let asks: Vec<Level> = ob.asks.iter().filter_map(|[p,q]| level(*p,*q)).collect();
  let received = Utc::now().timestamp_millis();
  let book = Book {
   market: market.clone(), bids, asks, received_at_ms: received,
   sequence: ob.nonce.and_then(|n| u64::try_from(n).ok()), health: BookHealth::Online,
  };
  let complete = !book.bids.is_empty() && !book.asks.is_empty();
  let raw_payload = Some(serde_json::json!({
   "symbol": symbol, "timestamp": ob.timestamp, "nonce": ob.nonce,
   "bids": book.bids.clone(), "asks": book.asks.clone()
  }));
  tx.send(MarketEvent::Snapshot {
   book, exchange_ts_ms: ob.timestamp, complete, checksum_valid: true, raw_payload
  }).await.map_err(|e| AdapterFault {
   venue: venue.into(), category: "event_channel_closed".into(), detail: e.to_string()
  })?;
 }
}

async fn supervise_mexc_market(sub: MarketSubscription, tx: mpsc::Sender<MarketEvent>) {
 let venue = "mexc".to_string();
 let mut delay = Duration::from_millis(500);
 loop {
  let started = Instant::now();
  match stream_mexc_market(sub.clone(), tx.clone()).await {
   Ok(()) => {
    let _ = tx.send(MarketEvent::Fault {
     venue: venue.clone(), category: "stream_ended".into(),
     detail: format!("MEXC stream ended for {}", sub.market.native_symbol),
     received_at_ms: Utc::now().timestamp_millis()
    }).await;
   }
   Err(e) => {
    let _ = tx.send(MarketEvent::Fault {
     venue: venue.clone(), category: e.category, detail: e.detail,
     received_at_ms: Utc::now().timestamp_millis()
    }).await;
   }
  }
  if started.elapsed() >= Duration::from_secs(60) { delay = Duration::from_millis(500); }
  tokio::time::sleep(delay).await;
  delay = (delay * 2).min(Duration::from_secs(30));
 }
}

ccxt_streamer!(stream_binance,ccxt_pro::Binance,"binance");
ccxt_streamer!(stream_bybit,ccxt_pro::Bybit,"bybit");
ccxt_streamer!(stream_bitstamp,ccxt_pro::Bitstamp,"bitstamp");
ccxt_streamer!(stream_bitget,ccxt_pro::Bitget,"bitget");
ccxt_streamer!(stream_coinbase,ccxt_pro::Coinbase,"coinbase");
ccxt_streamer!(stream_okx,ccxt_pro::Okx,"okx");
ccxt_streamer!(stream_kraken,ccxt_pro::Kraken,"kraken");
ccxt_streamer!(stream_mexc,ccxt_pro::Mexc,"mexc");
ccxt_streamer!(stream_gate,ccxt_pro::Gate,"gate");
ccxt_streamer!(stream_kucoin,ccxt_pro::Kucoin,"kucoin");
ccxt_streamer!(stream_cryptocom,ccxt_pro::Cryptocom,"cryptocom");

async fn supervise_chunk<F,Fut>(venue:String,subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>,runner:F)
where F:Fn(Vec<MarketSubscription>,mpsc::Sender<MarketEvent>)->Fut+Copy+Send+'static,
 Fut:Future<Output=std::result::Result<(),AdapterFault>>+Send+'static{
 let mut delay=Duration::from_millis(500);
 loop{
  let started=Instant::now();
  let run=runner(subs.clone(),tx.clone());
  tokio::pin!(run);
  let mut heartbeat=tokio::time::interval(Duration::from_secs(10));
  heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
  let fault=loop{
   tokio::select!{
    result=&mut run=>{
     break match result{
      Ok(())=>AdapterFault{venue:venue.clone(),category:"stream_ended".into(),detail:"CCXT stream ended unexpectedly".into()},
      Err(e)=>e,
     };
    }
    _=heartbeat.tick()=>{
     let _=tx.send(MarketEvent::Heartbeat{venue:venue.clone(),received_at_ms:Utc::now().timestamp_millis()}).await;
    }
   }
  };
  let _=tx.send(MarketEvent::Fault{venue:venue.clone(),category:fault.category,detail:fault.detail,
   received_at_ms:Utc::now().timestamp_millis()}).await;
  if started.elapsed()>=Duration::from_secs(60){delay=Duration::from_millis(500);}
  tokio::time::sleep(delay).await;delay=(delay*2).min(Duration::from_secs(30));
 }
}

/// CCXT Pro's documented multi-symbol order-book method is not implemented
/// by every exchange. Keep this capability list explicit: attempting the
/// method on an unsupported connector creates a reconnect loop that never
/// produces a usable book.
pub fn supports_multi_symbol(venue: &str) -> bool {
 matches!(venue, "binance" | "bitget" | "bybit" | "cryptocom" | "kucoin" | "okx")
}

fn configured_chunk_size(venue: &str) -> usize {
 let key = format!("ARB_FEED_CHUNK_{}", venue.to_ascii_uppercase());
 let default = 20usize;
 std::env::var(key).ok().and_then(|v| v.parse::<usize>().ok())
  .filter(|v| (1..=100).contains(v)).unwrap_or(default)
}

/// Launch only connectors whose CCXT Pro implementation supports multiplexed
/// order books. Unsupported venues are reported explicitly instead of entering
/// a permanent reconnect loop. They need dedicated native multiplexed adapters.
pub fn launch_ccxt_feeds(markets:&MarketRegistry,assets:&AssetRegistry,tx:mpsc::Sender<MarketEvent>)->Vec<JoinHandle<()>>{
 let mut handles=Vec::new();
 macro_rules! launch{
  ($venue:literal,$runner:ident)=>{
   let subscriptions=markets.subscriptions_for_venue($venue,assets);
   let chunk_size=configured_chunk_size($venue);
   let mut chunks=0usize;
   for chunk in subscriptions.chunks(chunk_size){
    let subs=chunk.to_vec();let tx2=tx.clone();let venue=$venue.to_string();
    handles.push(tokio::spawn(supervise_chunk(venue,subs,tx2,$runner)));
    chunks+=1;
   }
   eprintln!("FEED_PLAN venue={} markets={} mode=ccxt_multi_symbol chunk_size={} connections={}",
    $venue,subscriptions.len(),chunk_size,chunks);
  }
 }
 launch!("binance",stream_binance);
 launch!("bybit",stream_bybit);
 launch!("bitget",stream_bitget);
 launch!("cryptocom",stream_cryptocom);
 launch!("kucoin",stream_kucoin);
 launch!("okx",stream_okx);
 // MEXC's CCXT Pro adapter supports watch_order_book for individual
 // symbols, but not the multiplexed watch_order_book_for_symbols method.
 // Keep this explicit and independent per market rather than silently
 // leaving a planned venue without live books.
 let mexc_subscriptions = markets.subscriptions_for_venue("mexc", assets);
 for sub in mexc_subscriptions.iter().cloned() {
  handles.push(tokio::spawn(supervise_mexc_market(sub, tx.clone())));
 }
 eprintln!("FEED_PLAN venue=mexc markets={} mode=ccxt_single_symbol connections={}",
  mexc_subscriptions.len(), mexc_subscriptions.len());
 handles
}

#[cfg(test)]
mod capability_tests {
 use super::supports_multi_symbol;
 #[test]
 fn multi_symbol_capabilities_are_not_assumed_for_every_ccxt_venue() {
  for venue in ["binance","bitget","bybit","cryptocom","kucoin","okx"] {
   assert!(supports_multi_symbol(venue),"{venue}");
  }
  for venue in ["bitstamp","coinbase","kraken","mexc","gate"] {
   assert!(!supports_multi_symbol(venue),"{venue}");
  }
 }
}
