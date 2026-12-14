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

fn level_map(v:&Value)->BTreeMap<Decimal,Decimal>{
 let mut out=BTreeMap::new();
 for row in v.as_array().into_iter().flatten(){
  let Some(pair)=row.as_array()else{continue;};
  let (Some(price),Some(amount))=(pair.first().and_then(dec),pair.get(1).and_then(dec))else{continue;};
  if amount>Decimal::ZERO{out.insert(price,amount);}
 }
 out
}
fn ordered_levels(map:&BTreeMap<Decimal,Decimal>,descending:bool)->Vec<Level>{
 if descending{map.iter().rev().map(|(price,amount)|Level{price:*price,amount:*amount}).collect()}
 else{map.iter().map(|(price,amount)|Level{price:*price,amount:*amount}).collect()}
}
fn coinjar_book(market:&MarketKey,bids:&BTreeMap<Decimal,Decimal>,asks:&BTreeMap<Decimal,Decimal>,received:i64)->Book{
 Book{market:market.clone(),bids:ordered_levels(bids,true),asks:ordered_levels(asks,false),
  received_at_ms:received,sequence:None,health:BookHealth::Online}
}

async fn coinjar_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="coinjar";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(format!("native_book:{}",s.market.native_symbol.chars().filter(|c|c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase()),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://feed.exchange.coinjar.com/socket/websocket").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let mut ref_id=1u64;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>)>=BTreeMap::new();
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
       let bids=level_map(&payload["bids"]);let asks=level_map(&payload["asks"]);
       let book=coinjar_book(market,&bids,&asks,received);
       if let Err(error)=book.validate(2_000,received){return Err(fault(venue,"invalid_snapshot",error));}
       let complete=!book.bids.is_empty()&&!book.asks.is_empty();
       if !complete{return Err(fault(venue,"incomplete_snapshot",topic));}
       local.insert(topic.to_string(),(bids,asks));
       tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:None,complete,checksum_valid:true,raw_payload:Some(v.clone())}).await
        .map_err(|e|fault(venue,"event_channel",e))?;
      }else if event=="update"{
       let bid_updates=updates(&payload["bids"]);let ask_updates=updates(&payload["asks"]);
       let Some((local_bids,local_asks))=local.get_mut(topic)else{
        return Err(fault(venue,"update_before_snapshot",topic));
       };
       apply_map(local_bids,&bid_updates);apply_map(local_asks,&ask_updates);
       let book=coinjar_book(market,local_bids,local_asks,received);
       if let Err(error)=book.validate(2_000,received){return Err(fault(venue,"invalid_delta",error));}
       tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:None,received_at_ms:received,
        sequence:None,previous_sequence:None,bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(v.clone())}).await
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

fn checksum_level(v:Decimal)->String{v.to_string().replace('.',"").trim_start_matches('0').to_string()}
fn btc_checksum(bids:&BTreeMap<Decimal,Decimal>,asks:&BTreeMap<Decimal,Decimal>)->u32{
 let mut s=String::new();
 for (p,q) in bids.iter().rev().take(10){s.push_str(&checksum_level(*p));s.push_str(&checksum_level(*q));}
 for (p,q) in asks.iter().take(10){s.push_str(&checksum_level(*p));s.push_str(&checksum_level(*q));}
 crc32fast::hash(s.as_bytes())
}
fn apply_map(book:&mut BTreeMap<Decimal,Decimal>,changes:&[LevelUpdate]){
 for u in changes{if u.amount<=Decimal::ZERO{book.remove(&u.price);}else{book.insert(u.price,u.amount);}}
}
async fn btcmarkets_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="btcmarkets";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.market.native_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://socket.btcmarkets.net/v2").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let ids:Vec<String>=lookup.keys().cloned().collect();
 let sub=json!({"messageType":"subscribe","channels":["orderbookUpdate"],"marketIds":ids});
 write.send(Message::Text(sub.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>,u64)>=BTreeMap::new();
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    let kind=v["messageType"].as_str().unwrap_or("");
    if kind=="error"{return Err(fault(venue,"exchange_error",v.to_string()));}
    if kind!="orderbookUpdate"{continue;}
    let id=v["marketId"].as_str().unwrap_or("");
    let Some(market)=lookup.get(id)else{continue;};
    let seq=v["snapshotId"].as_u64().or_else(||v["snapshotId"].as_str().and_then(|s|s.parse().ok()))
      .ok_or_else(||fault(venue,"sequence","missing snapshotId"))?;
    let exchange_ts=timestamp(&v["timestamp"]);
    let received=Utc::now().timestamp_millis();
    if v["snapshot"].as_bool()==Some(true){
     let bids_vec=levels(&v["bids"]);let asks_vec=levels(&v["asks"]);
     let bids:BTreeMap<Decimal,Decimal>=bids_vec.iter().map(|l|(l.price,l.amount)).collect();
     let asks:BTreeMap<Decimal,Decimal>=asks_vec.iter().map(|l|(l.price,l.amount)).collect();
     local.insert(id.into(),(bids,asks,seq));
     let book=Book{market:market.clone(),bids:bids_vec,asks:asks_vec,received_at_ms:received,sequence:Some(seq),health:BookHealth::Online};
     let complete=!book.bids.is_empty()&&!book.asks.is_empty();
     tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:Some(exchange_ts),complete,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }else{
     if !local.contains_key(id){return Err(fault(venue,"snapshot_missing",format!("incremental update before snapshot for {id}")));}
     let Some((bids,asks,previous))=local.get_mut(id)else{continue;};
     if seq<=*previous{continue;}
     let bid_updates=updates(&v["bids"]);let ask_updates=updates(&v["asks"]);
     apply_map(bids,&bid_updates);apply_map(asks,&ask_updates);
     let expected=v["checksum"].as_str().and_then(|s|s.parse::<u32>().ok()).or_else(||v["checksum"].as_u64().map(|n|n as u32))
      .ok_or_else(||fault(venue,"checksum","missing checksum"))?;
     let actual=btc_checksum(bids,asks);
     if actual!=expected{return Err(fault(venue,"checksum_mismatch",format!("{id}: expected {expected}, computed {actual}")));}
     let prev=*previous;*previous=seq;
     tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:Some(exchange_ts),received_at_ms:received,
      sequence:Some(seq),previous_sequence:Some(prev),bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}


fn object_level_map(v:&Value)->BTreeMap<Decimal,Decimal>{
 let mut out=BTreeMap::new();
 for row in v.as_array().into_iter().flatten(){
  let (Some(price),Some(qty))=(dec(&row["price"]),dec(&row["qty"]))else{continue;};
  if qty>Decimal::ZERO{out.insert(price,qty);}
 }
 out
}
fn object_updates(v:&Value)->Vec<LevelUpdate>{
 v.as_array().into_iter().flatten().filter_map(|row|{
  Some(LevelUpdate{price:dec(&row["price"])?,amount:dec(&row["qty"])?})
 }).collect()
}
fn kraken_checksum(bids:&BTreeMap<Decimal,Decimal>,asks:&BTreeMap<Decimal,Decimal>)->u32{
 let mut input=String::new();
 // Kraken v2 checksum order: best 10 asks, then best 10 bids.
 for (price,qty) in asks.iter().take(10){input.push_str(&checksum_level(*price));input.push_str(&checksum_level(*qty));}
 for (price,qty) in bids.iter().rev().take(10){input.push_str(&checksum_level(*price));input.push_str(&checksum_level(*qty));}
 crc32fast::hash(input.as_bytes())
}
fn checksum_value(v:&Value)->Option<u32>{
 v.as_u64().map(|n|n as u32).or_else(||v.as_str().and_then(|s|s.parse().ok()))
}
fn trim_kraken_depth(
 bids:&mut BTreeMap<Decimal,Decimal>,asks:&mut BTreeMap<Decimal,Decimal>,depth:usize,
 bid_updates:&mut Vec<LevelUpdate>,ask_updates:&mut Vec<LevelUpdate>
){
 while bids.len()>depth{
  if let Some((price,_))=bids.pop_first(){bid_updates.push(LevelUpdate{price,amount:Decimal::ZERO});}
 }
 while asks.len()>depth{
  if let Some((price,_))=asks.pop_last(){ask_updates.push(LevelUpdate{price,amount:Decimal::ZERO});}
 }
}
async fn kraken_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="kraken";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.ccxt_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://ws.kraken.com/v2").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let symbols:Vec<String>=lookup.keys().cloned().collect();
 let subscribe=json!({"method":"subscribe","params":{"channel":"book","symbol":symbols,"depth":100,"snapshot":true}});
 write.send(Message::Text(subscribe.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>)>=BTreeMap::new();
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    if v["success"].as_bool()==Some(false){return Err(fault(venue,"subscription_rejected",v.to_string()));}
    if v["channel"].as_str()!=Some("book"){continue;}
    let kind=v["type"].as_str().unwrap_or("");
    if kind!="snapshot"&&kind!="update"{continue;}
    let rows=v["data"].as_array().ok_or_else(||fault(venue,"decode","book data is not an array"))?;
    for row in rows{
     let symbol=row["symbol"].as_str().unwrap_or("");
     let Some(market)=lookup.get(symbol)else{continue;};
     let received=Utc::now().timestamp_millis();
     let exchange_ts=timestamp(&row["timestamp"]);
     let expected=checksum_value(&row["checksum"]).ok_or_else(||fault(venue,"checksum","missing or invalid checksum"))?;
     if kind=="snapshot"{
      let bids=object_level_map(&row["bids"]);let asks=object_level_map(&row["asks"]);
      if kraken_checksum(&bids,&asks)!=expected{return Err(fault(venue,"checksum_mismatch",format!("{symbol}: snapshot checksum mismatch")));}
      let book=Book{market:market.clone(),bids:ordered_levels(&bids,true),asks:ordered_levels(&asks,false),
       received_at_ms:received,sequence:None,health:BookHealth::Online};
      book.validate(2_000,received).map_err(|e|fault(venue,"invalid_snapshot",e))?;
      local.insert(symbol.to_string(),(bids,asks));
      tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:Some(exchange_ts),complete:true,checksum_valid:true,raw_payload:Some(row.clone())}).await
       .map_err(|e|fault(venue,"event_channel",e))?;
     }else{
      let Some((bids,asks))=local.get_mut(symbol)else{return Err(fault(venue,"update_before_snapshot",symbol));};
      let mut bid_updates=object_updates(&row["bids"]);let mut ask_updates=object_updates(&row["asks"]);
      apply_map(bids,&bid_updates);apply_map(asks,&ask_updates);
      trim_kraken_depth(bids,asks,100,&mut bid_updates,&mut ask_updates);
      if kraken_checksum(bids,asks)!=expected{return Err(fault(venue,"checksum_mismatch",format!("{symbol}: update checksum mismatch")));}
      let check=Book{market:market.clone(),bids:ordered_levels(bids,true),asks:ordered_levels(asks,false),
       received_at_ms:received,sequence:None,health:BookHealth::Online};
      check.validate(2_000,received).map_err(|e|fault(venue,"invalid_update",e))?;
      tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:Some(exchange_ts),received_at_ms:received,
       sequence:None,previous_sequence:None,bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(row.clone())}).await
       .map_err(|e|fault(venue,"event_channel",e))?;
     }
    }
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}




async fn coinbase_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="coinbase";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.market.native_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://ws-feed.exchange.coinbase.com").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let products:Vec<String>=lookup.keys().cloned().collect();
 let subscribe=json!({"type":"subscribe","product_ids":products,"channels":["level2","heartbeats"]});
 write.send(Message::Text(subscribe.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>)>=BTreeMap::new();
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    let kind=v["type"].as_str().unwrap_or("");
    if kind=="error"{return Err(fault(venue,"exchange_error",v.to_string()));}
    if kind=="subscriptions"{continue;}
    if kind=="heartbeat"{
     let _=tx.send(MarketEvent::Heartbeat{venue:venue.into(),received_at_ms:Utc::now().timestamp_millis()}).await;
     continue;
    }
    let product=v["product_id"].as_str().unwrap_or("");
    let Some(market)=lookup.get(product)else{continue;};
    let received=Utc::now().timestamp_millis();
    let exchange_ts=v["time"].as_str().map(|s|timestamp(&Value::String(s.to_string())));
    if kind=="snapshot"{
     let bids=level_map(&v["bids"]);let asks=level_map(&v["asks"]);
     let book=coinjar_book(market,&bids,&asks,received);
     book.validate(2_000,received).map_err(|e|fault(venue,"invalid_snapshot",format!("{product}: {e}")))?;
     local.insert(product.to_string(),(bids,asks));
     tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:exchange_ts,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }else if kind=="l2update"{
     let Some((bids,asks))=local.get_mut(product)else{return Err(fault(venue,"update_before_snapshot",product));};
     let mut bid_updates=Vec::new();let mut ask_updates=Vec::new();
     for change in v["changes"].as_array().into_iter().flatten(){
      let Some(parts)=change.as_array()else{continue;};
      let (Some(side),Some(price),Some(amount))=(parts.first().and_then(Value::as_str),parts.get(1).and_then(dec),parts.get(2).and_then(dec))else{continue;};
      let update=LevelUpdate{price,amount};
      match side{"buy"=>bid_updates.push(update),"sell"=>ask_updates.push(update),_=>{}}
     }
     apply_map(bids,&bid_updates);apply_map(asks,&ask_updates);
     let book=coinjar_book(market,bids,asks,received);
     book.validate(2_000,received).map_err(|e|fault(venue,"invalid_delta",format!("{product}: {e}")))?;
     tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:exchange_ts,received_at_ms:received,
      sequence:None,previous_sequence:None,bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}

async fn bitstamp_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="bitstamp";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|{
  let id=s.market.native_symbol.chars().filter(|c|c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
  (format!("order_book_{id}"),s.market.clone())
 }).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://ws.bitstamp.net").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 for channel in lookup.keys(){
  let request=json!({"event":"bts:subscribe","data":{"channel":channel}});
  write.send(Message::Text(request.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 }
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    if v["event"].as_str()==Some("bts:subscription_succeeded"){continue;}
    if v["event"].as_str()==Some("bts:error"){return Err(fault(venue,"subscription_error",v.to_string()));}
    let channel=v["channel"].as_str().unwrap_or("");
    let Some(market)=lookup.get(channel)else{continue;};
    let data=&v["data"];
    let mut bids=levels(&data["bids"]);let mut asks=levels(&data["asks"]);
    bids.sort_by(|a,b|b.price.cmp(&a.price));asks.sort_by(|a,b|a.price.cmp(&b.price));
    let received=Utc::now().timestamp_millis();
    let exchange_ts=data["microtimestamp"].as_str().and_then(|s|s.parse::<i64>().ok())
     .map(|us|us/1_000).or_else(||data["timestamp"].as_str().and_then(|s|s.parse::<i64>().ok()).map(|s|s*1_000));
    let book=Book{market:market.clone(),bids,asks,received_at_ms:received,sequence:None,health:BookHealth::Online};
    book.validate(2_000,received).map_err(|e|fault(venue,"invalid_snapshot",format!("{channel}: {e}")))?;
    tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:exchange_ts,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
     .map_err(|e|fault(venue,"event_channel",e))?;
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}

async fn gate_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="gate";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.market.native_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://api.gateio.ws/ws/v4/").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let now=Utc::now().timestamp() as u64;
 for (i,symbol) in lookup.keys().enumerate(){
  let request=json!({"time":now,"id":i+1,"channel":"spot.order_book","event":"subscribe",
   "payload":[symbol,"100","100ms"]});
  write.send(Message::Text(request.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 }
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    if v["error"].is_object(){return Err(fault(venue,"subscription_or_exchange_error",v.to_string()));}
    if v["channel"].as_str()!=Some("spot.order_book")||v["event"].as_str()!=Some("update"){continue;}
    let row=&v["result"];
    let symbol=row["s"].as_str().unwrap_or("");
    let Some(market)=lookup.get(symbol)else{continue;};
    let bids=levels(&row["bids"]);let asks=levels(&row["asks"]);
    let mut book=Book{market:market.clone(),bids,asks,received_at_ms:Utc::now().timestamp_millis(),
     sequence:row["lastUpdateId"].as_u64().or_else(||row["lastUpdateId"].as_str().and_then(|s|s.parse().ok())),
     health:BookHealth::Online};
    book.bids.sort_by(|a,b|b.price.cmp(&a.price));
    book.asks.sort_by(|a,b|a.price.cmp(&b.price));
    if let Err(error)=book.validate(2_000,book.received_at_ms){return Err(fault(venue,"invalid_snapshot",format!("{symbol}: {error}")));}
    let exchange_ts=row["t"].as_i64().or_else(||row["t"].as_u64().map(|n|n as i64));
    tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:exchange_ts,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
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
  let run=runner(subs.clone(),tx.clone());
  tokio::pin!(run);
  let mut heartbeat=tokio::time::interval(Duration::from_secs(10));
  heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
  let e=loop{
   tokio::select!{
    result=&mut run=>{
     break result.err().unwrap_or_else(||fault(&venue,"stream_ended","native feed ended"));
    }
    _=heartbeat.tick()=>{
     let _=tx.send(MarketEvent::Heartbeat{venue:venue.clone(),received_at_ms:Utc::now().timestamp_millis()}).await;
    }
   }
  };
  let _=tx.send(MarketEvent::Fault{venue:venue.clone(),category:e.category,detail:e.detail,received_at_ms:Utc::now().timestamp_millis()}).await;
  tokio::time::sleep(delay).await;delay=(delay*2).min(Duration::from_secs(30));
 }
}
fn native_chunk_size(venue:&str)->usize{
 let key=format!("ARB_FEED_CHUNK_{}",venue.to_ascii_uppercase());
 std::env::var(key).ok().and_then(|v|v.parse::<usize>().ok())
  .filter(|v|(1..=100).contains(v)).unwrap_or(20)
}
pub fn launch_native_feeds(markets:&MarketRegistry,assets:&AssetRegistry,tx:mpsc::Sender<MarketEvent>)->Vec<JoinHandle<()>>{
 let mut handles=Vec::new();
 let coinjar=markets.subscriptions_for_venue("coinjar",assets);
 if !coinjar.is_empty(){
  eprintln!("FEED_PLAN venue=coinjar markets={} mode=native_phoenix_full_book connections=1",coinjar.len());
  handles.push(tokio::spawn(supervise_native("coinjar".into(),coinjar,tx.clone(),coinjar_stream)));
 }
 macro_rules! launch_native_chunks{
  ($venue:literal,$runner:ident)=>{
   let subscriptions=markets.subscriptions_for_venue($venue,assets);
   let chunk_size=native_chunk_size($venue);
   let mut connections=0usize;
   for chunk in subscriptions.chunks(chunk_size){
    handles.push(tokio::spawn(supervise_native($venue.into(),chunk.to_vec(),tx.clone(),$runner)));
    connections+=1;
   }
   eprintln!("FEED_PLAN venue={} markets={} mode=native_websocket chunk_size={} connections={}",
    $venue,subscriptions.len(),chunk_size,connections);
  }
 }
 launch_native_chunks!("kraken",kraken_stream);
 launch_native_chunks!("coinbase",coinbase_stream);
 launch_native_chunks!("bitstamp",bitstamp_stream);
 launch_native_chunks!("gate",gate_stream);
 let btcmarkets=markets.subscriptions_for_venue("btcmarkets",assets);
 if !btcmarkets.is_empty(){
  eprintln!("FEED_PLAN venue=btcmarkets markets={} mode=native_websocket connections=1",btcmarkets.len());
  handles.push(tokio::spawn(supervise_native("btcmarkets".into(),btcmarkets,tx.clone(),btcmarkets_stream)));
 }
 handles
}se chrono::{DateTime,Utc};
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

fn level_map(v:&Value)->BTreeMap<Decimal,Decimal>{
 let mut out=BTreeMap::new();
 for row in v.as_array().into_iter().flatten(){
  let Some(pair)=row.as_array()else{continue;};
  let (Some(price),Some(amount))=(pair.first().and_then(dec),pair.get(1).and_then(dec))else{continue;};
  if amount>Decimal::ZERO{out.insert(price,amount);}
 }
 out
}
fn ordered_levels(map:&BTreeMap<Decimal,Decimal>,descending:bool)->Vec<Level>{
 if descending{map.iter().rev().map(|(price,amount)|Level{price:*price,amount:*amount}).collect()}
 else{map.iter().map(|(price,amount)|Level{price:*price,amount:*amount}).collect()}
}
fn coinjar_book(market:&MarketKey,bids:&BTreeMap<Decimal,Decimal>,asks:&BTreeMap<Decimal,Decimal>,received:i64)->Book{
 Book{market:market.clone(),bids:ordered_levels(bids,true),asks:ordered_levels(asks,false),
  received_at_ms:received,sequence:None,health:BookHealth::Online}
}

async fn coinjar_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="coinjar";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(format!("native_book:{}",s.market.native_symbol.chars().filter(|c|c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase()),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://feed.exchange.coinjar.com/socket/websocket").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let mut ref_id=1u64;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>)>=BTreeMap::new();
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
       let bids=level_map(&payload["bids"]);let asks=level_map(&payload["asks"]);
       let book=coinjar_book(market,&bids,&asks,received);
       if let Err(error)=book.validate(2_000,received){return Err(fault(venue,"invalid_snapshot",error));}
       let complete=!book.bids.is_empty()&&!book.asks.is_empty();
       if !complete{return Err(fault(venue,"incomplete_snapshot",topic));}
       local.insert(topic.to_string(),(bids,asks));
       tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:None,complete,checksum_valid:true,raw_payload:Some(v.clone())}).await
        .map_err(|e|fault(venue,"event_channel",e))?;
      }else if event=="update"{
       let bid_updates=updates(&payload["bids"]);let ask_updates=updates(&payload["asks"]);
       let Some((local_bids,local_asks))=local.get_mut(topic)else{
        return Err(fault(venue,"update_before_snapshot",topic));
       };
       apply_map(local_bids,&bid_updates);apply_map(local_asks,&ask_updates);
       let book=coinjar_book(market,local_bids,local_asks,received);
       if let Err(error)=book.validate(2_000,received){return Err(fault(venue,"invalid_delta",error));}
       tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:None,received_at_ms:received,
        sequence:None,previous_sequence:None,bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(v.clone())}).await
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

fn checksum_level(v:Decimal)->String{v.to_string().replace('.',"").trim_start_matches('0').to_string()}
fn btc_checksum(bids:&BTreeMap<Decimal,Decimal>,asks:&BTreeMap<Decimal,Decimal>)->u32{
 let mut s=String::new();
 for (p,q) in bids.iter().rev().take(10){s.push_str(&checksum_level(*p));s.push_str(&checksum_level(*q));}
 for (p,q) in asks.iter().take(10){s.push_str(&checksum_level(*p));s.push_str(&checksum_level(*q));}
 crc32fast::hash(s.as_bytes())
}
fn apply_map(book:&mut BTreeMap<Decimal,Decimal>,changes:&[LevelUpdate]){
 for u in changes{if u.amount<=Decimal::ZERO{book.remove(&u.price);}else{book.insert(u.price,u.amount);}}
}
async fn btcmarkets_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="btcmarkets";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.market.native_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://socket.btcmarkets.net/v2").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let ids:Vec<String>=lookup.keys().cloned().collect();
 let sub=json!({"messageType":"subscribe","channels":["orderbookUpdate"],"marketIds":ids});
 write.send(Message::Text(sub.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>,u64)>=BTreeMap::new();
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    let kind=v["messageType"].as_str().unwrap_or("");
    if kind=="error"{return Err(fault(venue,"exchange_error",v.to_string()));}
    if kind!="orderbookUpdate"{continue;}
    let id=v["marketId"].as_str().unwrap_or("");
    let Some(market)=lookup.get(id)else{continue;};
    let seq=v["snapshotId"].as_u64().or_else(||v["snapshotId"].as_str().and_then(|s|s.parse().ok()))
      .ok_or_else(||fault(venue,"sequence","missing snapshotId"))?;
    let exchange_ts=timestamp(&v["timestamp"]);
    let received=Utc::now().timestamp_millis();
    if v["snapshot"].as_bool()==Some(true){
     let bids_vec=levels(&v["bids"]);let asks_vec=levels(&v["asks"]);
     let bids:BTreeMap<Decimal,Decimal>=bids_vec.iter().map(|l|(l.price,l.amount)).collect();
     let asks:BTreeMap<Decimal,Decimal>=asks_vec.iter().map(|l|(l.price,l.amount)).collect();
     local.insert(id.into(),(bids,asks,seq));
     let book=Book{market:market.clone(),bids:bids_vec,asks:asks_vec,received_at_ms:received,sequence:Some(seq),health:BookHealth::Online};
     let complete=!book.bids.is_empty()&&!book.asks.is_empty();
     tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:Some(exchange_ts),complete,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }else{
     if !local.contains_key(id){return Err(fault(venue,"snapshot_missing",format!("incremental update before snapshot for {id}")));}
     let Some((bids,asks,previous))=local.get_mut(id)else{continue;};
     if seq<=*previous{continue;}
     let bid_updates=updates(&v["bids"]);let ask_updates=updates(&v["asks"]);
     apply_map(bids,&bid_updates);apply_map(asks,&ask_updates);
     let expected=v["checksum"].as_str().and_then(|s|s.parse::<u32>().ok()).or_else(||v["checksum"].as_u64().map(|n|n as u32))
      .ok_or_else(||fault(venue,"checksum","missing checksum"))?;
     let actual=btc_checksum(bids,asks);
     if actual!=expected{return Err(fault(venue,"checksum_mismatch",format!("{id}: expected {expected}, computed {actual}")));}
     let prev=*previous;*previous=seq;
     tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:Some(exchange_ts),received_at_ms:received,
      sequence:Some(seq),previous_sequence:Some(prev),bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}


fn object_level_map(v:&Value)->BTreeMap<Decimal,Decimal>{
 let mut out=BTreeMap::new();
 for row in v.as_array().into_iter().flatten(){
  let (Some(price),Some(qty))=(dec(&row["price"]),dec(&row["qty"]))else{continue;};
  if qty>Decimal::ZERO{out.insert(price,qty);}
 }
 out
}
fn object_updates(v:&Value)->Vec<LevelUpdate>{
 v.as_array().into_iter().flatten().filter_map(|row|{
  Some(LevelUpdate{price:dec(&row["price"])?,amount:dec(&row["qty"])?})
 }).collect()
}
fn kraken_checksum(bids:&BTreeMap<Decimal,Decimal>,asks:&BTreeMap<Decimal,Decimal>)->u32{
 let mut input=String::new();
 // Kraken v2 checksum order: best 10 asks, then best 10 bids.
 for (price,qty) in asks.iter().take(10){input.push_str(&checksum_level(*price));input.push_str(&checksum_level(*qty));}
 for (price,qty) in bids.iter().rev().take(10){input.push_str(&checksum_level(*price));input.push_str(&checksum_level(*qty));}
 crc32fast::hash(input.as_bytes())
}
fn checksum_value(v:&Value)->Option<u32>{
 v.as_u64().map(|n|n as u32).or_else(||v.as_str().and_then(|s|s.parse().ok()))
}
fn trim_kraken_depth(
 bids:&mut BTreeMap<Decimal,Decimal>,asks:&mut BTreeMap<Decimal,Decimal>,depth:usize,
 bid_updates:&mut Vec<LevelUpdate>,ask_updates:&mut Vec<LevelUpdate>
){
 while bids.len()>depth{
  if let Some((price,_))=bids.pop_first(){bid_updates.push(LevelUpdate{price,amount:Decimal::ZERO});}
 }
 while asks.len()>depth{
  if let Some((price,_))=asks.pop_last(){ask_updates.push(LevelUpdate{price,amount:Decimal::ZERO});}
 }
}
async fn kraken_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="kraken";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.ccxt_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://ws.kraken.com/v2").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let symbols:Vec<String>=lookup.keys().cloned().collect();
 let subscribe=json!({"method":"subscribe","params":{"channel":"book","symbol":symbols,"depth":100,"snapshot":true}});
 write.send(Message::Text(subscribe.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>)>=BTreeMap::new();
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    if v["success"].as_bool()==Some(false){return Err(fault(venue,"subscription_rejected",v.to_string()));}
    if v["channel"].as_str()!=Some("book"){continue;}
    let kind=v["type"].as_str().unwrap_or("");
    if kind!="snapshot"&&kind!="update"{continue;}
    let rows=v["data"].as_array().ok_or_else(||fault(venue,"decode","book data is not an array"))?;
    for row in rows{
     let symbol=row["symbol"].as_str().unwrap_or("");
     let Some(market)=lookup.get(symbol)else{continue;};
     let received=Utc::now().timestamp_millis();
     let exchange_ts=timestamp(&row["timestamp"]);
     let expected=checksum_value(&row["checksum"]).ok_or_else(||fault(venue,"checksum","missing or invalid checksum"))?;
     if kind=="snapshot"{
      let bids=object_level_map(&row["bids"]);let asks=object_level_map(&row["asks"]);
      if kraken_checksum(&bids,&asks)!=expected{return Err(fault(venue,"checksum_mismatch",format!("{symbol}: snapshot checksum mismatch")));}
      let book=Book{market:market.clone(),bids:ordered_levels(&bids,true),asks:ordered_levels(&asks,false),
       received_at_ms:received,sequence:None,health:BookHealth::Online};
      book.validate(2_000,received).map_err(|e|fault(venue,"invalid_snapshot",e))?;
      local.insert(symbol.to_string(),(bids,asks));
      tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:Some(exchange_ts),complete:true,checksum_valid:true,raw_payload:Some(row.clone())}).await
       .map_err(|e|fault(venue,"event_channel",e))?;
     }else{
      let Some((bids,asks))=local.get_mut(symbol)else{return Err(fault(venue,"update_before_snapshot",symbol));};
      let mut bid_updates=object_updates(&row["bids"]);let mut ask_updates=object_updates(&row["asks"]);
      apply_map(bids,&bid_updates);apply_map(asks,&ask_updates);
      trim_kraken_depth(bids,asks,100,&mut bid_updates,&mut ask_updates);
      if kraken_checksum(bids,asks)!=expected{return Err(fault(venue,"checksum_mismatch",format!("{symbol}: update checksum mismatch")));}
      let check=Book{market:market.clone(),bids:ordered_levels(bids,true),asks:ordered_levels(asks,false),
       received_at_ms:received,sequence:None,health:BookHealth::Online};
      check.validate(2_000,received).map_err(|e|fault(venue,"invalid_update",e))?;
      tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:Some(exchange_ts),received_at_ms:received,
       sequence:None,previous_sequence:None,bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(row.clone())}).await
       .map_err(|e|fault(venue,"event_channel",e))?;
     }
    }
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}




async fn coinbase_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="coinbase";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.market.native_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://ws-feed.exchange.coinbase.com").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let products:Vec<String>=lookup.keys().cloned().collect();
 let subscribe=json!({"type":"subscribe","product_ids":products,"channels":["level2","heartbeats"]});
 write.send(Message::Text(subscribe.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 let mut local:BTreeMap<String,(BTreeMap<Decimal,Decimal>,BTreeMap<Decimal,Decimal>)>=BTreeMap::new();
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    let kind=v["type"].as_str().unwrap_or("");
    if kind=="error"{return Err(fault(venue,"exchange_error",v.to_string()));}
    if kind=="subscriptions"{continue;}
    if kind=="heartbeat"{
     let _=tx.send(MarketEvent::Heartbeat{venue:venue.into(),received_at_ms:Utc::now().timestamp_millis()}).await;
     continue;
    }
    let product=v["product_id"].as_str().unwrap_or("");
    let Some(market)=lookup.get(product)else{continue;};
    let received=Utc::now().timestamp_millis();
    let exchange_ts=v["time"].as_str().map(|s|timestamp(&Value::String(s.to_string())));
    if kind=="snapshot"{
     let bids=level_map(&v["bids"]);let asks=level_map(&v["asks"]);
     let book=coinjar_book(market,&bids,&asks,received);
     book.validate(2_000,received).map_err(|e|fault(venue,"invalid_snapshot",format!("{product}: {e}")))?;
     local.insert(product.to_string(),(bids,asks));
     tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:exchange_ts,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }else if kind=="l2update"{
     let Some((bids,asks))=local.get_mut(product)else{return Err(fault(venue,"update_before_snapshot",product));};
     let mut bid_updates=Vec::new();let mut ask_updates=Vec::new();
     for change in v["changes"].as_array().into_iter().flatten(){
      let Some(parts)=change.as_array()else{continue;};
      let (Some(side),Some(price),Some(amount))=(parts.first().and_then(Value::as_str),parts.get(1).and_then(dec),parts.get(2).and_then(dec))else{continue;};
      let update=LevelUpdate{price,amount};
      match side{"buy"=>bid_updates.push(update),"sell"=>ask_updates.push(update),_=>{}}
     }
     apply_map(bids,&bid_updates);apply_map(asks,&ask_updates);
     let book=coinjar_book(market,bids,asks,received);
     book.validate(2_000,received).map_err(|e|fault(venue,"invalid_delta",format!("{product}: {e}")))?;
     tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:exchange_ts,received_at_ms:received,
      sequence:None,previous_sequence:None,bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(v.clone())}).await
      .map_err(|e|fault(venue,"event_channel",e))?;
    }
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}

async fn bitstamp_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="bitstamp";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|{
  let id=s.market.native_symbol.chars().filter(|c|c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
  (format!("order_book_{id}"),s.market.clone())
 }).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://ws.bitstamp.net").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 for channel in lookup.keys(){
  let request=json!({"event":"bts:subscribe","data":{"channel":channel}});
  write.send(Message::Text(request.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 }
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    if v["event"].as_str()==Some("bts:subscription_succeeded"){continue;}
    if v["event"].as_str()==Some("bts:error"){return Err(fault(venue,"subscription_error",v.to_string()));}
    let channel=v["channel"].as_str().unwrap_or("");
    let Some(market)=lookup.get(channel)else{continue;};
    let data=&v["data"];
    let mut bids=levels(&data["bids"]);let mut asks=levels(&data["asks"]);
    bids.sort_by(|a,b|b.price.cmp(&a.price));asks.sort_by(|a,b|a.price.cmp(&b.price));
    let received=Utc::now().timestamp_millis();
    let exchange_ts=data["microtimestamp"].as_str().and_then(|s|s.parse::<i64>().ok())
     .map(|us|us/1_000).or_else(||data["timestamp"].as_str().and_then(|s|s.parse::<i64>().ok()).map(|s|s*1_000));
    let book=Book{market:market.clone(),bids,asks,received_at_ms:received,sequence:None,health:BookHealth::Online};
    book.validate(2_000,received).map_err(|e|fault(venue,"invalid_snapshot",format!("{channel}: {e}")))?;
    tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:exchange_ts,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
     .map_err(|e|fault(venue,"event_channel",e))?;
   }
   Message::Ping(p)=>write.send(Message::Pong(p)).await.map_err(|e|fault(venue,"pong",e))?,
   Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
   _=>{}
  }
 }
}

async fn gate_stream(subs:Vec<MarketSubscription>,tx:mpsc::Sender<MarketEvent>)->std::result::Result<(),AdapterFault>{
 let venue="gate";
 let lookup:BTreeMap<String,MarketKey>=subs.iter().map(|s|(s.market.native_symbol.clone(),s.market.clone())).collect();
 if lookup.is_empty(){return Ok(());}
 let (socket,_)=connect_async("wss://api.gateio.ws/ws/v4/").await.map_err(|e|fault(venue,"connect",e))?;
 let (mut write,mut read)=socket.split();
 let now=Utc::now().timestamp() as u64;
 for (i,symbol) in lookup.keys().enumerate(){
  let request=json!({"time":now,"id":i+1,"channel":"spot.order_book","event":"subscribe",
   "payload":[symbol,"100","100ms"]});
  write.send(Message::Text(request.to_string().into())).await.map_err(|e|fault(venue,"subscribe",e))?;
 }
 loop{
  let Some(msg)=read.next().await else{return Err(fault(venue,"disconnect","socket closed"));};
  match msg.map_err(|e|fault(venue,"read",e))?{
   Message::Text(text)=>{
    let v:Value=serde_json::from_str(&text).map_err(|e|fault(venue,"decode",e))?;
    if v["error"].is_object(){return Err(fault(venue,"subscription_or_exchange_error",v.to_string()));}
    if v["channel"].as_str()!=Some("spot.order_book")||v["event"].as_str()!=Some("update"){continue;}
    let row=&v["result"];
    let symbol=row["s"].as_str().unwrap_or("");
    let Some(market)=lookup.get(symbol)else{continue;};
    let bids=levels(&row["bids"]);let asks=levels(&row["asks"]);
    let mut book=Book{market:market.clone(),bids,asks,received_at_ms:Utc::now().timestamp_millis(),
     sequence:row["lastUpdateId"].as_u64().or_else(||row["lastUpdateId"].as_str().and_then(|s|s.parse().ok())),
     health:BookHealth::Online};
    book.bids.sort_by(|a,b|b.price.cmp(&a.price));
    book.asks.sort_by(|a,b|a.price.cmp(&b.price));
    if let Err(error)=book.validate(2_000,book.received_at_ms){return Err(fault(venue,"invalid_snapshot",format!("{symbol}: {error}")));}
    let exchange_ts=row["t"].as_i64().or_else(||row["t"].as_u64().map(|n|n as i64));
    tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:exchange_ts,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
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
  let run=runner(subs.clone(),tx.clone());
  tokio::pin!(run);
  let mut heartbeat=tokio::time::interval(Duration::from_secs(10));
  heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
  let e=loop{
   tokio::select!{
    result=&mut run=>{
     break result.err().unwrap_or_else(||fault(&venue,"stream_ended","native feed ended"));
    }
    _=heartbeat.tick()=>{
     let _=tx.send(MarketEvent::Heartbeat{venue:venue.clone(),received_at_ms:Utc::now().timestamp_millis()}).await;
    }
   }
  };
  let _=tx.send(MarketEvent::Fault{venue:venue.clone(),category:e.category,detail:e.detail,received_at_ms:Utc::now().timestamp_millis()}).await;
  tokio::time::sleep(delay).await;delay=(delay*2).min(Duration::from_secs(30));
 }
}
fn native_chunk_size(venue:&str)->usize{
 let key=format!("ARB_FEED_CHUNK_{}",venue.to_ascii_uppercase());
 std::env::var(key).ok().and_then(|v|v.parse::<usize>().ok())
  .filter(|v|(1..=100).contains(v)).unwrap_or(20)
}
pub fn launch_native_feeds(markets:&MarketRegistry,assets:&AssetRegistry,tx:mpsc::Sender<MarketEvent>)->Vec<JoinHandle<()>>{
 let mut handles=Vec::new();
 let coinjar=markets.subscriptions_for_venue("coinjar",assets);
 if !coinjar.is_empty(){handles.push(tokio::spawn(supervise_native("coinjar".into(),coinjar,tx.clone(),coinjar_stream)));}
 let kraken=markets.subscriptions_for_venue("kraken",assets);
 for chunk in kraken.chunks(20){
  handles.push(tokio::spawn(supervise_native("kraken".into(),chunk.to_vec(),tx.clone(),kraken_stream)));
 }
 let coinbase=markets.subscriptions_for_venue("coinbase",assets);
 for chunk in coinbase.chunks(20){
  handles.push(tokio::spawn(supervise_native("coinbase".into(),chunk.to_vec(),tx.clone(),coinbase_stream)));
 }
 let bitstamp=markets.subscriptions_for_venue("bitstamp",assets);
 for chunk in bitstamp.chunks(20){
  handles.push(tokio::spawn(supervise_native("bitstamp".into(),chunk.to_vec(),tx.clone(),bitstamp_stream)));
 }
 let gate=markets.subscriptions_for_venue("gate",assets);
 for chunk in gate.chunks(20){
  handles.push(tokio::spawn(supervise_native("gate".into(),chunk.to_vec(),tx.clone(),gate_stream)));
 }
 let btcmarkets=markets.subscriptions_for_venue("btcmarkets",assets);
 if !btcmarkets.is_empty(){handles.push(tokio::spawn(supervise_native("btcmarkets".into(),btcmarkets,tx.clone(),btcmarkets_stream)));}
 handles
}


#[cfg(test)]
mod btcmarkets_checksum_tests {
 use super::btc_checksum;
 use rust_decimal::Decimal;
 use std::collections::BTreeMap;
 fn d(s:&str)->Decimal{s.parse().unwrap()}
 #[test]
 fn matches_published_btc_markets_checksum_vector(){
  let bids=BTreeMap::from([(d("0.99"),d("1"))]);
  let asks=BTreeMap::from([(d("1.01"),d("2"))]);
  assert_eq!(btc_checksum(&bids,&asks),2_111_165_642);
 }
 #[test]
 fn preserves_exchange_decimal_scale_in_checksum_input(){
  let bids=BTreeMap::from([(d("0.396"),d("51.0")),(d("0.3958"),d("18570.0"))]);
  let asks=BTreeMap::from([(d("0.3965"),d("44149.815")),(d("0.3967"),d("16000.0"))]);
  assert_eq!(btc_checksum(&bids,&asks),2_254_383_345);
 }
}


#[cfg(test)]
mod kraken_v2_tests {
 use super::*;
 fn d(s:&str)->Decimal{s.parse().unwrap()}
 #[test]
 fn checksum_uses_asks_before_bids_and_top_of_book_order(){
  let bids=BTreeMap::from([(d("0.99"),d("1"))]);
  let asks=BTreeMap::from([(d("1.01"),d("2"))]);
  assert_eq!(kraken_checksum(&bids,&asks),629_245_110);
 }
 #[test]
 fn depth_trimming_emits_deletions_for_the_downstream_book(){
  let mut bids=BTreeMap::from([(d("99"),d("1")),(d("100"),d("1")),(d("101"),d("1"))]);
  let mut asks=BTreeMap::from([(d("102"),d("1")),(d("103"),d("1")),(d("104"),d("1"))]);
  let mut bid_updates=Vec::new();let mut ask_updates=Vec::new();
  trim_kraken_depth(&mut bids,&mut asks,2,&mut bid_updates,&mut ask_updates);
  assert_eq!(bids.len(),2);assert_eq!(asks.len(),2);
  assert_eq!(bid_updates,vec![LevelUpdate{price:d("99"),amount:Decimal::ZERO}]);
  assert_eq!(ask_updates,vec![LevelUpdate{price:d("104"),amount:Decimal::ZERO}]);
 }
}
