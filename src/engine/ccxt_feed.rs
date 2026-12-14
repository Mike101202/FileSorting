use anyhow::Result;
use chrono::Utc;
use rust_decimal::Decimal;
use std::{collections::BTreeMap,str::FromStr,time::Duration,future::Future};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use ccxt_pro::{ExchangeRuntime,Params};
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
  let fault=match runner(subs.clone(),tx.clone()).await{
   Ok(())=>AdapterFault{venue:venue.clone(),category:"stream_ended".into(),detail:"CCXT stream ended unexpectedly".into()},
   Err(e)=>e,
  };
  let _=tx.send(MarketEvent::Fault{venue:venue.clone(),category:fault.category,detail:fault.detail,
   received_at_ms:Utc::now().timestamp_millis()}).await;
  tokio::time::sleep(delay).await;delay=(delay*2).min(Duration::from_secs(30));
 }
}

/// Launch independent reconnecting tasks for the eleven CCXT Pro spot connectors.
/// Each task owns one subscription batch; a venue failure does not stop other venues.
pub fn launch_ccxt_feeds(markets:&MarketRegistry,assets:&AssetRegistry,tx:mpsc::Sender<MarketEvent>)->Vec<JoinHandle<()>>{
 let mut handles=Vec::new();
 macro_rules! launch{
  ($venue:literal,$batch:expr,$runner:ident)=>{
   for chunk in markets.subscriptions_for_venue($venue,assets).chunks($batch){
    let subs=chunk.to_vec();let tx2=tx.clone();let venue=$venue.to_string();
    handles.push(tokio::spawn(supervise_chunk(venue,subs,tx2,$runner)));
   }
  }
 }
 launch!("binance",150,stream_binance);
 launch!("bybit",50,stream_bybit);
 launch!("bitstamp",50,stream_bitstamp);
 launch!("bitget",50,stream_bitget);
 launch!("coinbase",50,stream_coinbase);
 launch!("okx",50,stream_okx);
 launch!("kraken",50,stream_kraken);
 launch!("mexc",50,stream_mexc);
 launch!("gate",50,stream_gate);
 launch!("kucoin",50,stream_kucoin);
 launch!("cryptocom",50,stream_cryptocom);
 handles
}
