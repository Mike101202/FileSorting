use chrono::{DateTime,Utc};
use futures_util::{SinkExt,StreamExt};
use rust_decimal::Decimal;
use serde_json::{json,Value};
use std::{collections::BTreeMap,str::FromStr,time::Duration,future::Future};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::{connect_async,tungstenite::Message};
use crate::engine::{
 Book,BookHealth,Level,MarketKey,assets::AssetRegistry,market_registry::{MarketRegistry,MarketSubscription},
 feed::{MarketEvent,LevelUpdate,AdapterFault},
};

fn dec(v:&Value)->Option<Decimal>{v.as_str().map(str::to_owned).or_else(||v.as_number().map(|n|n.to_string())).and_then(|s|Decimal::from_str(&s).ok())}
fn timestamp(v:&Value)->i64{
 if let Some(n)=v.as_i64(){return n;}
 v.as_str().and_then(|s|DateTime::parse_from_rfc3339(s).ok()).map(|d|d.timestamp_millis()).unwrap_or_else(||Utc::now().timestamp_millis())
}
fn levels(v:&Value)->Vec<Level>{
 v.as_array().into_iter().flatten().filter_map(|x|{
  let a=x.as_array()?;Some(Level{price:dec(a.first()?)?,amount:dec(a.get(1)?)?})
 }).collect()
}
fn updates(v:&Value)->Vec<LevelUpdate>{
 v.as_array().into_iter().flatten().filter_map(|x|{
  let a=x.as_array()?;Some(LevelUpdate{price:dec(a.first()?)?,amount:dec(a.get(1)?)?})
 }).collect()
}
fn fault(venue:&str,category:&str,e:impl ToString)->AdapterFault{
 AdapterFault{venue:venue.into(),category:category.into(),detail:e.to_string()}
}

async fn coinjar_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="coinjar";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(format!("book:{}",s.market.native_symbol.chars().filter(|c|c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase()),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://feed.exchange.coinjar.com/socket/websocket").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let mut ref_id=1u64;
 for topic in lookup.keys(){
  let msg=json!({"topic":topic,"event":"phx_join","payload":{},"ref":ref_id});
  write.send(Message::Text(msg.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
  ref_id+=1;
 }
 let mut heartbeat=tokio::time::interval(Duration::from_secs(30));
 loop{
  tokio::select!{
   _=heartbeat.tick()=>{
    let msg=json!({"topic":"phoenix","event":"heartbeat","payload":{},"ref":0});
    write.send(Message::Text(msg.to_string().into())).await.map_err(|e|fault(venue,"heartbeat",e))?;
   }
   msg=read.next()=>{
    let Some(msg)=msg else{return Err(fault(venue,"disconnect","socket closed"));};
    match msg.map_err(|e|fault(venue,"read",e))?{
     Message::Text(text)=>{
      let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
      let topic=v["topic"].as_str().unwrap_or("");
      let Some(market)=lookup.get(topic)else{continue;};
      let event=v["event"].as_str().unwrap_or("");
      if event=="phx_error"||event=="phx_close"{return Err(fault(venue,"channel",format!("{topic}: {v}")));}
      if event=="phx_reply"||event=="heartbeat"{continue;}
      let payload=&v["payload"];
      let received=Utc::now().timestamp_millis();
      if event=="init"||event=="snapshot"{
       let book=Book{market:market.clone(),bids:levels(&payload["bids"]),asks:levels(&payload["asks"]),
        received_at_ms:received,sequence:None,health:BookHealth::Online};
       let complete=!book.bids.is_empty()&&!book.asks.is_empty();
       tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:None,complete,checksum_valid:true}).await
        .map_err(|e|fault(venue,"event_channel",e))?;
      }else if event=="update"{
       let _=tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:None,received_at_ms:received,
        sequence:None,previous_sequence:None,bids:updates(&payload["bids"]),asks:updates(&payload["asks"]),checksum_valid:true}).await
        .map_err(|e|fault(venue,"event_channel",e))?;
      }
     }
     Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
     Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
     _=>{}
    }
   }
  }
 }
}

async fn btcmarkets_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="btcmarkets";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.market.native_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://socket.btcmarkets.net/v2").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let ids:Vec<String>=lookup.keys().cloned().collect();
 let sub=json!({"messageType":"subscribe","channels":["orderbook"],"marketIds":ids});
 write.send(Message::Text(sub.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    let kind=v["messageType"].as_str().unwrap_or("");
    if kind=="error"{return Err(fault(venue,"exchange_error",v.to_string()));}
    if kind!="orderbook"{continue;}
    let id=v["marketId"].as_str().unwrap_or("");
    let Some(market)=lookup.get(id)else{continue;};
    let book=Book{market:market.clone(),bids:levels(&v["bids"]),asks:levels(&v["asks"]),
     received_at_ms:timestamp(&v["timestamp"]),sequence:v["snapshotId"].as_u64(),health:BookHealth::Online};
    let complete=!book.bids.is_empty()&&!book.asks.is_empty();
    tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:Some(timestamp(&v["timestamp"])),complete,checksum_valid:true}).await
     .map_err(|e|fault(venue,"event_channel",e))?;
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}

async fn supervise_native<F,Fut>(venue:String,subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>,runner:F)
where F:Fn(Vec<MarketSubscription>,mpsc::Sender<MarketEvent>)->Fut+Copy+Send+'static,
 Fut:Future<Output=std::result::Result<(),AdapterFault>>+Send+'static{
 let mut delay=Duration::from_millis(500);
 loop{
  let e=runner(subs.clone(),tx.clone()).await.err().unwrap_or_else(||fault(&venue,"stream_ended","native feed ended"));
  let _=tx.send(MarketEvent::Fault{venue:venue.clone(),category:e.category,detail:e.detail,received_at_ms:Utc::now().timestamp_millis()}).await;
  tokio::time::sleep(delay).await;delay=(delay*2).min(Duration::from_secs(30));
 }
}
pub fn launch_native_feeds(markets:&MarketRegistry,assets:&AssetRegistry,tx:mpsc::Sender<MarketEvent>)->Vec<JoinHandle<()>>{
 let mut handles=Vec::new();
 let coinjar=markets.subscriptions_for_venue("coinjar",assets);
 if !coinjar.is_empty(){handles.push(tokio::spawn(supervise_native("coinjar".into(),coinjar,tx.clone(),coinjar_stream)));}
 let btcmarkets=markets.subscriptions_for_venue("btcmarkets",assets);
 if !btcmarkets.is_empty(){handles.push(tokio::spawn(supervise_native("btcmarkets".into(),btcmarkets,tx.clone(),btcmarkets_stream)));}
 handles
}
