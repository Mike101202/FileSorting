use crate::engine::{
    assets::AssetRegistry,
    feed::{AdapterFault, LevelUpdate, MarketEvent},
    market_registry::{MarketRegistry, MarketSubscription},
    Book, BookHealth, Level, MarketKey,
};
use chrono::{DateTime, Utc};
use futures_util::{FutureExt, SinkExt, StreamExt};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::BTreeMap, future::Future, panic::AssertUnwindSafe, str::FromStr, time::Duration};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::{connect_async, tungstenite::Message};

fn dec(v: &Value) -> Option<Decimal> {
    v.as_str()
        .map(str::to_owned)
        .or_else(|| v.as_number().map(|n| n.to_string()))
        .and_then(|s| Decimal::from_str(&s).ok())
}
fn timestamp(v: &Value) -> i64 {
    if let Some(n) = v.as_i64() {
        return n;
    }
    v.as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis())
}
fn levels(v: &Value) -> Vec<Level> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| {
            let a = x.as_array()?;
            Some(Level {
                price: dec(a.first()?)?,
                amount: dec(a.get(1)?)?,
            })
        })
        .collect()
}
fn updates(v: &Value) -> Vec<LevelUpdate> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| {
            let a = x.as_array()?;
            Some(LevelUpdate {
                price: dec(a.first()?)?,
                amount: dec(a.get(1)?)?,
            })
        })
        .collect()
}
fn fault(venue: &str, category: &str, e: impl ToString) -> AdapterFault {
    AdapterFault {
        venue: venue.into(),
        category: category.into(),
        detail: e.to_string(),
    }
}

#[derive(Clone, Debug)]
struct MexcDepthDelta {
    symbol: String,
    from_version: u64,
    to_version: u64,
    send_time_ms: Option<i64>,
    bids: Vec<LevelUpdate>,
    asks: Vec<LevelUpdate>,
}
#[derive(Clone, Debug)]
struct MexcBookState {
    book: Book,
    version: u64,
    awaiting_first_update: bool,
}
static MEXC_SNAPSHOT_LIMIT: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::OnceLock::new();

fn pb_varint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *data.get(*pos)?;
        *pos += 1;
        value |= ((byte & 0x7f) as u64).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}
fn pb_bytes<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = usize::try_from(pb_varint(data, pos)?).ok()?;
    let end = (*pos).checked_add(len)?;
    let value = data.get(*pos..end)?;
    *pos = end;
    Some(value)
}
fn pb_skip(data: &[u8], pos: &mut usize, wire: u64) -> Option<()> {
    match wire {
        0 => {
            pb_varint(data, pos)?;
        }
        1 => {
            *pos = (*pos).checked_add(8)?;
            if *pos > data.len() {
                return None;
            }
        }
        2 => {
            pb_bytes(data, pos)?;
        }
        5 => {
            *pos = (*pos).checked_add(4)?;
            if *pos > data.len() {
                return None;
            }
        }
        _ => return None,
    }
    Some(())
}
fn pb_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
fn parse_mexc_item(data: &[u8]) -> Option<LevelUpdate> {
    let mut pos = 0;
    let mut price = None;
    let mut quantity = None;
    while pos < data.len() {
        let key = pb_varint(data, &mut pos)?;
        let field = key >> 3;
        let wire = key & 7;
        match (field, wire) {
            (1, 2) => price = Some(pb_text(pb_bytes(data, &mut pos)?)),
            (2, 2) => quantity = Some(pb_text(pb_bytes(data, &mut pos)?)),
            _ => pb_skip(data, &mut pos, wire)?,
        }
    }
    Some(LevelUpdate {
        price: Decimal::from_str(&price?).ok()?,
        amount: Decimal::from_str(&quantity?).ok()?,
    })
}
fn parse_mexc_depth(
    data: &[u8],
    symbol: String,
    send_time_ms: Option<i64>,
) -> Option<MexcDepthDelta> {
    let mut pos = 0;
    let mut from = None;
    let mut to = None;
    let mut bids = Vec::new();
    let mut asks = Vec::new();
    while pos < data.len() {
        let key = pb_varint(data, &mut pos)?;
        let field = key >> 3;
        let wire = key & 7;
        match (field, wire) {
            (1, 2) => asks.push(parse_mexc_item(pb_bytes(data, &mut pos)?)?),
            (2, 2) => bids.push(parse_mexc_item(pb_bytes(data, &mut pos)?)?),
            (4, 2) => from = Some(pb_text(pb_bytes(data, &mut pos)?)),
            (5, 2) => to = Some(pb_text(pb_bytes(data, &mut pos)?)),
            _ => pb_skip(data, &mut pos, wire)?,
        }
    }
    Some(MexcDepthDelta {
        symbol,
        from_version: from?.parse().ok()?,
        to_version: to?.parse().ok()?,
        send_time_ms,
        bids,
        asks,
    })
}
fn parse_mexc_wrapper(data: &[u8]) -> Option<MexcDepthDelta> {
    let mut pos = 0;
    let mut symbol = None;
    let mut send_time = None;
    let mut depth = None;
    while pos < data.len() {
        let key = pb_varint(data, &mut pos)?;
        let field = key >> 3;
        let wire = key & 7;
        match (field, wire) {
            (3, 2) => symbol = Some(pb_text(pb_bytes(data, &mut pos)?)),
            (6, 0) => send_time = Some(i64::try_from(pb_varint(data, &mut pos)?).ok()?),
            (313, 2) => depth = Some(pb_bytes(data, &mut pos)?.to_vec()),
            _ => pb_skip(data, &mut pos, wire)?,
        }
    }
    parse_mexc_depth(&depth?, symbol?, send_time)
}
fn apply_mexc_levels(levels: &mut Vec<Level>, changes: &[LevelUpdate], descending: bool) {
    for change in changes {
        if let Some(index) = levels.iter().position(|level| level.price == change.price) {
            if change.amount <= Decimal::ZERO {
                levels.remove(index);
            } else {
                levels[index].amount = change.amount;
            }
        } else if change.amount > Decimal::ZERO {
            levels.push(Level {
                price: change.price,
                amount: change.amount,
            });
        }
    }
    levels.sort_by(|a, b| {
        if descending {
            b.price.cmp(&a.price)
        } else {
            a.price.cmp(&b.price)
        }
    });
}
fn apply_mexc_delta(book: &mut Book, delta: &MexcDepthDelta) {
    apply_mexc_levels(&mut book.bids, &delta.bids, true);
    apply_mexc_levels(&mut book.asks, &delta.asks, false);
}
fn sync_mexc_buffer(
    book: &mut Book,
    version: &mut u64,
    buffer: &mut Vec<MexcDepthDelta>,
) -> Result<bool, String> {
    buffer.sort_by_key(|d| d.from_version);
    let mut awaiting_first_update = true;
    for delta in buffer.iter() {
        if delta.to_version <= *version {
            continue;
        }
        let discontinuous = if awaiting_first_update {
            delta.from_version > version.saturating_add(1)
        } else {
            delta.from_version != version.saturating_add(1)
        };
        if discontinuous {
            return Err(format!(
                "MEXC sequence gap: current={} next fromVersion={} toVersion={}",
                *version, delta.from_version, delta.to_version
            ));
        }
        apply_mexc_delta(book, delta);
        *version = delta.to_version;
        awaiting_first_update = false;
    }
    book.sequence = Some(*version);
    Ok(awaiting_first_update)
}
async fn fetch_mexc_snapshot(
    client: reqwest::Client,
    symbol: String,
    market: MarketKey,
) -> std::result::Result<(String, Book, u64), AdapterFault> {
    let semaphore = MEXC_SNAPSHOT_LIMIT
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(1)))
        .clone();
    let _permit = semaphore
        .acquire_owned()
        .await
        .map_err(|e| fault("mexc", "snapshot_limit", e))?;
    // Public depth snapshots have a shared IP-based weight budget; space requests
    // to stay well below the documented limit during multi-market startup/resync.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let response = client
        .get("https://api.mexc.com/api/v3/depth")
        .query(&[("symbol", symbol.as_str()), ("limit", "5000")])
        .send()
        .await
        .map_err(|e| fault("mexc", "snapshot_http", e))?
        .error_for_status()
        .map_err(|e| fault("mexc", "snapshot_status", e))?;
    let value: Value = response
        .json()
        .await
        .map_err(|e| fault("mexc", "snapshot_decode", e))?;
    let version = value
        .get("lastUpdateId")
        .and_then(|v| v.as_u64())
        .or_else(|| {
            value
                .get("lastUpdateId")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
        })
        .ok_or_else(|| fault("mexc", "snapshot_version", "missing lastUpdateId"))?;
    let mut bids = levels(&value["bids"]);
    let mut asks = levels(&value["asks"]);
    bids.sort_by(|a, b| b.price.cmp(&a.price));
    asks.sort_by(|a, b| a.price.cmp(&b.price));
    let received = Utc::now().timestamp_millis();
    let book = Book {
        market,
        bids,
        asks,
        received_at_ms: received,
        sequence: Some(version),
        health: BookHealth::Online,
    };
    book.validate(2_000, received)
        .map_err(|e| fault("mexc", "invalid_snapshot", e))?;
    Ok((symbol, book, version))
}
async fn mexc_stream(
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
    let venue = "mexc";
    if subs.is_empty() {
        return Ok(());
    }
    let mut lookup = BTreeMap::new();
    let mut symbols = Vec::new();
    let mut channels = Vec::new();
    for sub in &subs {
        let symbol: String = sub
            .market
            .native_symbol
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_uppercase();
        if symbol.is_empty() {
            return Err(fault(venue, "symbol", "empty native market symbol"));
        }
        channels.push(format!("spot@public.aggre.depth.v3.api.pb@100ms@{symbol}"));
        lookup.insert(symbol.clone(), sub.market.clone());
        symbols.push(symbol);
    }
    let (socket, _) = connect_async("wss://wbs-api.mexc.com/ws")
        .await
        .map_err(|e| fault(venue, "connect", e))?;
    let (mut write, mut read) = socket.split();
    let request = json!({"method":"SUBSCRIPTION","params":channels,"id":1});
    write
        .send(Message::Text(request.to_string().into()))
        .await
        .map_err(|e| fault(venue, "subscribe", e))?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| fault(venue, "http_client", e))?;
    let mut snapshots = tokio::task::JoinSet::new();
    for symbol in symbols.iter().cloned() {
        let market = lookup
            .get(&symbol)
            .cloned()
            .ok_or_else(|| fault(venue, "market_lookup", &symbol))?;
        snapshots.spawn(fetch_mexc_snapshot(client.clone(), symbol, market));
    }
    let mut states: BTreeMap<String, MexcBookState> = BTreeMap::new();
    let mut pending: BTreeMap<String, Vec<MexcDepthDelta>> = BTreeMap::new();
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let rotate = tokio::time::sleep(Duration::from_secs(23 * 60 * 60 + 50 * 60));
    tokio::pin!(rotate);
    loop {
        tokio::select! {
         _=&mut rotate=>return Err(fault(venue,"connection_rotation","planned reconnect before 24-hour connection expiry")),
         _=ping.tick()=>{
          write.send(Message::Text(json!({"method":"PING"}).to_string().into())).await
           .map_err(|e|fault(venue,"ping",e))?;
         }
         snapshot=snapshots.join_next(),if !snapshots.is_empty()=>{
          let Some(snapshot)=snapshot else{continue;};
          let (symbol,mut book,mut version)=snapshot.map_err(|e|fault(venue,"snapshot_task",e))?
           .map_err(|e|e)?;
          let mut buffered=pending.remove(&symbol).unwrap_or_default();
          let awaiting_first_update=sync_mexc_buffer(&mut book,&mut version,&mut buffered).map_err(|e|fault(venue,"snapshot_sync",e))?;
          let received=Utc::now().timestamp_millis();book.received_at_ms=received;
          let complete=!book.bids.is_empty()&&!book.asks.is_empty();
          tx.send(MarketEvent::Snapshot{book:book.clone(),exchange_ts_ms:buffered.iter().filter_map(|d|d.send_time_ms).max(),
           complete,checksum_valid:true,raw_payload:Some(json!({"symbol":symbol,"snapshot_version":version,"buffered_updates":buffered.len()}))})
           .await.map_err(|e|fault(venue,"event_channel",e))?;
          states.insert(symbol,MexcBookState{book,version,awaiting_first_update});
         }
         message=read.next()=>{
          let Some(message)=message else{return Err(fault(venue,"disconnect","socket closed"));};
          match message.map_err(|e|fault(venue,"read",e))?{
           Message::Binary(data)=>{
            let Some(delta)=parse_mexc_wrapper(&data)else{return Err(fault(venue,"protobuf_decode","invalid MEXC depth protobuf"));};
            if !lookup.contains_key(&delta.symbol){continue;}
            if let Some(state)=states.get_mut(&delta.symbol){
             if delta.to_version<=state.version{continue;}
             let discontinuous=if state.awaiting_first_update{
              delta.from_version>state.version.saturating_add(1)
             }else{
              delta.from_version!=state.version.saturating_add(1)
             };
             if discontinuous{return Err(fault(venue,"sequence_gap",format!("{} current={} from={} to={}",delta.symbol,state.version,delta.from_version,delta.to_version)));}
             let previous=state.version;apply_mexc_delta(&mut state.book,&delta);state.version=delta.to_version;state.awaiting_first_update=false;
             state.book.sequence=Some(state.version);state.book.received_at_ms=Utc::now().timestamp_millis();
             state.book.validate(2_000,state.book.received_at_ms).map_err(|e|fault(venue,"invalid_delta",e))?;
             tx.send(MarketEvent::Delta{market:state.book.market.clone(),exchange_ts_ms:delta.send_time_ms,
              received_at_ms:state.book.received_at_ms,sequence:Some(state.version),previous_sequence:Some(previous),
              bids:delta.bids,asks:delta.asks,checksum_valid:true,
              raw_payload:Some(json!({"symbol":delta.symbol,"fromVersion":delta.from_version,"toVersion":delta.to_version}))})
              .await.map_err(|e|fault(venue,"event_channel",e))?;
            }else{
             let queue=pending.entry(delta.symbol.clone()).or_default();
             if queue.len()>=20_000{return Err(fault(venue,"snapshot_buffer_overflow",delta.symbol));}
             queue.push(delta);
            }
           }
           Message::Text(text)=>{
            if text=="PONG"{continue;}
            if let Ok(value)=serde_json::from_str::<Value>(&text){
             if value.get("code").and_then(Value::as_i64).is_some_and(|code|code!=0){
              return Err(fault(venue,"subscription_rejected",value.to_string()));
             }
            }
           }
           Message::Ping(payload)=>write.send(Message::Pong(payload)).await.map_err(|e|fault(venue,"pong",e))?,
           Message::Close(_)=>return Err(fault(venue,"disconnect","server closed socket")),
           _=>{}
          }
         }
        }
    }
}

fn level_map(v: &Value) -> BTreeMap<Decimal, Decimal> {
    let mut out = BTreeMap::new();
    for row in v.as_array().into_iter().flatten() {
        let Some(pair) = row.as_array() else {
            continue;
        };
        let (Some(price), Some(amount)) = (pair.first().and_then(dec), pair.get(1).and_then(dec))
        else {
            continue;
        };
        if amount > Decimal::ZERO {
            out.insert(price, amount);
        }
    }
    out
}
fn ordered_levels(map: &BTreeMap<Decimal, Decimal>, descending: bool) -> Vec<Level> {
    if descending {
        map.iter()
            .rev()
            .map(|(price, amount)| Level {
                price: *price,
                amount: *amount,
            })
            .collect()
    } else {
        map.iter()
            .map(|(price, amount)| Level {
                price: *price,
                amount: *amount,
            })
            .collect()
    }
}
fn coinjar_book(
    market: &MarketKey,
    bids: &BTreeMap<Decimal, Decimal>,
    asks: &BTreeMap<Decimal, Decimal>,
    received: i64,
) -> Book {
    Book {
        market: market.clone(),
        bids: ordered_levels(bids, true),
        asks: ordered_levels(asks, false),
        received_at_ms: received,
        sequence: None,
        health: BookHealth::Online,
    }
}

async fn coinjar_stream(
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
    let venue = "coinjar";
    let lookup: BTreeMap<String, MarketKey> = subs
        .iter()
        .map(|s| {
            (
                format!(
                    "native_book:{}",
                    s.market
                        .native_symbol
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .collect::<String>()
                        .to_ascii_uppercase()
                ),
                s.market.clone(),
            )
        })
        .collect();
    if lookup.is_empty() {
        return Ok(());
    }
    let (socket, _) = connect_async("wss://feed.exchange.coinjar.com/socket/websocket")
        .await
        .map_err(|e| fault(venue, "connect", e))?;
    let (mut write, mut read) = socket.split();
    let mut ref_id = 1u64;
    let mut local: BTreeMap<
        String,
        (BTreeMap<Decimal, Decimal>, BTreeMap<Decimal, Decimal>, bool),
    > = BTreeMap::new();
    for topic in lookup.keys() {
        let msg = json!({"topic":topic,"event":"phx_join","payload":{},"ref":ref_id});
        write
            .send(Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| fault(venue, "subscribe", e))?;
        ref_id += 1;
    }
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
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
             let complete=!bids.is_empty()&&!asks.is_empty();
             let book=coinjar_book(market,&bids,&asks,received);
             // CoinJar can publish a one-sided initial book for an illiquid market.
             // Keep its local state and wait for the missing side instead of
             // restarting the entire venue connection.
             local.insert(topic.to_string(),(bids,asks,complete));
             if complete {
              if let Err(error)=book.validate(2_000,received){return Err(fault(venue,"invalid_snapshot",error));}
              tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:None,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
               .map_err(|e|fault(venue,"event_channel",e))?;
             }
            }else if event=="update"{
             let bid_updates=updates(&payload["bids"]);let ask_updates=updates(&payload["asks"]);
             let Some((local_bids,local_asks,published))=local.get_mut(topic)else{
              // This product is awaiting a fresh snapshot after a market fault.
              continue;
             };
             apply_map(local_bids,&bid_updates);apply_map(local_asks,&ask_updates);
             let book=coinjar_book(market,local_bids,local_asks,received);
             let complete=!book.bids.is_empty()&&!book.asks.is_empty();
             if !complete {
              if *published {
               // Invalidate the previous book until both sides are available again.
               tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:None,complete:false,checksum_valid:true,raw_payload:Some(v.clone())}).await
                .map_err(|e|fault(venue,"event_channel",e))?;
               *published=false;
              }
              continue;
             }
             if let Err(error)=book.validate(2_000,received){
              // The update is isolated to this product. Drop its local depth
              // and wait for a fresh init/snapshot; keep sibling topics alive.
              local.remove(topic);
              tx.send(MarketEvent::MarketFault{market:market.clone(),category:"invalid_delta".into(),detail:error,received_at_ms:received})
               .await.map_err(|e|fault(venue,"event_channel",e))?;
              continue;
             }
             if !*published {
              tx.send(MarketEvent::Snapshot{book,exchange_ts_ms:None,complete:true,checksum_valid:true,raw_payload:Some(v.clone())}).await
               .map_err(|e|fault(venue,"event_channel",e))?;
              *published=true;
             } else {
              tx.send(MarketEvent::Delta{market:market.clone(),exchange_ts_ms:None,received_at_ms:received,
               sequence:None,previous_sequence:None,bids:bid_updates,asks:ask_updates,checksum_valid:true,raw_payload:Some(v.clone())}).await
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
    }
}

fn checksum_level(v: Decimal) -> String {
    v.to_string()
        .replace('.', "")
        .trim_start_matches('0')
        .to_string()
}
fn btc_checksum(bids: &BTreeMap<Decimal, Decimal>, asks: &BTreeMap<Decimal, Decimal>) -> u32 {
    let mut s = String::new();
    for (p, q) in bids.iter().rev().take(10) {
        s.push_str(&checksum_level(*p));
        s.push_str(&checksum_level(*q));
    }
    for (p, q) in asks.iter().take(10) {
        s.push_str(&checksum_level(*p));
        s.push_str(&checksum_level(*q));
    }
    crc32fast::hash(s.as_bytes())
}
fn apply_map(book: &mut BTreeMap<Decimal, Decimal>, changes: &[LevelUpdate]) {
    for u in changes {
        if u.amount <= Decimal::ZERO {
            book.remove(&u.price);
        } else {
            book.insert(u.price, u.amount);
        }
    }
}
async fn btcmarkets_stream(
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
    let venue = "btcmarkets";
    let lookup: BTreeMap<String, MarketKey> = subs
        .iter()
        .map(|s| (s.market.native_symbol.clone(), s.market.clone()))
        .collect();
    if lookup.is_empty() {
        return Ok(());
    }
    let (socket, _) = connect_async("wss://socket.btcmarkets.net/v2")
        .await
        .map_err(|e| fault(venue, "connect", e))?;
    let (mut write, mut read) = socket.split();
    let ids: Vec<String> = lookup.keys().cloned().collect();
    let sub = json!({"messageType":"subscribe","channels":["orderbookUpdate"],"marketIds":ids});
    write
        .send(Message::Text(sub.to_string().into()))
        .await
        .map_err(|e| fault(venue, "subscribe", e))?;
    let mut local: BTreeMap<String, (BTreeMap<Decimal, Decimal>, BTreeMap<Decimal, Decimal>, u64)> =
        BTreeMap::new();
    loop {
        let Some(msg) = read.next().await else {
            return Err(fault(venue, "disconnect", "socket closed"));
        };
        match msg.map_err(|e| fault(venue, "read", e))? {
            Message::Text(text) => {
                let v: Value =
                    serde_json::from_str(&text).map_err(|e| fault(venue, "decode", e))?;
                let kind = v["messageType"].as_str().unwrap_or("");
                if kind == "error" {
                    return Err(fault(venue, "exchange_error", v.to_string()));
                }
                if kind != "orderbookUpdate" {
                    continue;
                }
                let id = v["marketId"].as_str().unwrap_or("");
                let Some(market) = lookup.get(id) else {
                    continue;
                };
                let seq = v["snapshotId"]
                    .as_u64()
                    .or_else(|| v["snapshotId"].as_str().and_then(|s| s.parse().ok()))
                    .ok_or_else(|| fault(venue, "sequence", "missing snapshotId"))?;
                let exchange_ts = timestamp(&v["timestamp"]);
                let received = Utc::now().timestamp_millis();
                if v["snapshot"].as_bool() == Some(true) {
                    let bids_vec = levels(&v["bids"]);
                    let asks_vec = levels(&v["asks"]);
                    let bids: BTreeMap<Decimal, Decimal> =
                        bids_vec.iter().map(|l| (l.price, l.amount)).collect();
                    let asks: BTreeMap<Decimal, Decimal> =
                        asks_vec.iter().map(|l| (l.price, l.amount)).collect();
                    local.insert(id.into(), (bids, asks, seq));
                    let book = Book {
                        market: market.clone(),
                        bids: bids_vec,
                        asks: asks_vec,
                        received_at_ms: received,
                        sequence: Some(seq),
                        health: BookHealth::Online,
                    };
                    let complete = !book.bids.is_empty() && !book.asks.is_empty();
                    tx.send(MarketEvent::Snapshot {
                        book,
                        exchange_ts_ms: Some(exchange_ts),
                        complete,
                        checksum_valid: true,
                        raw_payload: Some(v.clone()),
                    })
                    .await
                    .map_err(|e| fault(venue, "event_channel", e))?;
                } else {
                    if !local.contains_key(id) {
                        return Err(fault(
                            venue,
                            "snapshot_missing",
                            format!("incremental update before snapshot for {id}"),
                        ));
                    }
                    let Some((bids, asks, previous)) = local.get_mut(id) else {
                        continue;
                    };
                    if seq <= *previous {
                        continue;
                    }
                    let bid_updates = updates(&v["bids"]);
                    let ask_updates = updates(&v["asks"]);
                    apply_map(bids, &bid_updates);
                    apply_map(asks, &ask_updates);
                    let expected = v["checksum"]
                        .as_str()
                        .and_then(|s| s.parse::<u32>().ok())
                        .or_else(|| v["checksum"].as_u64().map(|n| n as u32))
                        .ok_or_else(|| fault(venue, "checksum", "missing checksum"))?;
                    let actual = btc_checksum(bids, asks);
                    if actual != expected {
                        return Err(fault(
                            venue,
                            "checksum_mismatch",
                            format!("{id}: expected {expected}, computed {actual}"),
                        ));
                    }
                    let prev = *previous;
                    *previous = seq;
                    tx.send(MarketEvent::Delta {
                        market: market.clone(),
                        exchange_ts_ms: Some(exchange_ts),
                        received_at_ms: received,
                        sequence: Some(seq),
                        previous_sequence: Some(prev),
                        bids: bid_updates,
                        asks: ask_updates,
                        checksum_valid: true,
                        raw_payload: Some(v.clone()),
                    })
                    .await
                    .map_err(|e| fault(venue, "event_channel", e))?;
                }
            }
            Message::Ping(p) => write
                .send(Message::Pong(p))
                .await
                .map_err(|e| fault(venue, "pong", e))?,
            Message::Close(_) => return Err(fault(venue, "disconnect", "server closed socket")),
            _ => {}
        }
    }
}

fn object_level_map(v: &Value) -> BTreeMap<Decimal, Decimal> {
    let mut out = BTreeMap::new();
    for row in v.as_array().into_iter().flatten() {
        let (Some(price), Some(qty)) = (dec(&row["price"]), dec(&row["qty"])) else {
            continue;
        };
        if qty > Decimal::ZERO {
            out.insert(price, qty);
        }
    }
    out
}
fn object_updates(v: &Value) -> Vec<LevelUpdate> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(LevelUpdate {
                price: dec(&row["price"])?,
                amount: dec(&row["qty"])?,
            })
        })
        .collect()
}
#[cfg(test)]
mod kraken_checksum_tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn kraken_v2_checksum_matches_official_precision_sensitive_example() {
        let asks = [
            ("45285.2", "0.00100000"), ("45286.4", "1.54571953"),
            ("45286.6", "1.54571109"), ("45289.6", "1.54560911"),
            ("45290.2", "0.15890660"), ("45291.8", "1.54553491"),
            ("45294.7", "0.04454749"), ("45296.1", "0.35380000"),
            ("45297.5", "0.09945542"), ("45299.5", "0.18772827"),
        ];
        let bids = [
            ("45283.5", "0.10000000"), ("45283.4", "1.54582015"),
            ("45282.1", "0.10000000"), ("45281.0", "0.10000000"),
            ("45280.3", "1.54592586"), ("45279.0", "0.07990000"),
            ("45277.6", "0.03310103"), ("45277.5", "0.30000000"),
            ("45277.3", "1.54602737"), ("45276.6", "0.15445238"),
        ];
        let asks: BTreeMap<Decimal, Decimal> = asks.into_iter()
            .map(|(p, q)| (Decimal::from_str(p).unwrap(), Decimal::from_str(q).unwrap()))
            .collect();
        let bids: BTreeMap<Decimal, Decimal> = bids.into_iter()
            .map(|(p, q)| (Decimal::from_str(p).unwrap(), Decimal::from_str(q).unwrap()))
            .collect();
        assert_eq!(kraken_checksum(&bids, &asks), 3_310_070_434);
        assert_eq!(checksum_level(Decimal::from_str("0.10000000").unwrap()), "10000000");
    }
}

fn kraken_checksum(bids: &BTreeMap<Decimal, Decimal>, asks: &BTreeMap<Decimal, Decimal>) -> u32 {
    let mut input = String::new();
    // Kraken v2 checksum order: best 10 asks, then best 10 bids.
    for (price, qty) in asks.iter().take(10) {
        input.push_str(&checksum_level(*price));
        input.push_str(&checksum_level(*qty));
    }
    for (price, qty) in bids.iter().rev().take(10) {
        input.push_str(&checksum_level(*price));
        input.push_str(&checksum_level(*qty));
    }
    crc32fast::hash(input.as_bytes())
}
fn checksum_value(v: &Value) -> Option<u32> {
    v.as_u64()
        .map(|n| n as u32)
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}
fn trim_kraken_depth(
    bids: &mut BTreeMap<Decimal, Decimal>,
    asks: &mut BTreeMap<Decimal, Decimal>,
    depth: usize,
    bid_updates: &mut Vec<LevelUpdate>,
    ask_updates: &mut Vec<LevelUpdate>,
) {
    while bids.len() > depth {
        if let Some((price, _)) = bids.pop_first() {
            bid_updates.push(LevelUpdate {
                price,
                amount: Decimal::ZERO,
            });
        }
    }
    while asks.len() > depth {
        if let Some((price, _)) = asks.pop_last() {
            ask_updates.push(LevelUpdate {
                price,
                amount: Decimal::ZERO,
            });
        }
    }
}
async fn kraken_stream(
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
    let venue = "kraken";
    let lookup: BTreeMap<String, MarketKey> = subs
        .iter()
        .map(|s| (s.ccxt_symbol.clone(), s.market.clone()))
        .collect();
    if lookup.is_empty() {
        return Ok(());
    }
    let (socket, _) = connect_async("wss://ws.kraken.com/v2")
        .await
        .map_err(|e| fault(venue, "connect", e))?;
    let (mut write, mut read) = socket.split();
    let symbols: Vec<String> = lookup.keys().cloned().collect();
    let subscribe = json!({"method":"subscribe","params":{"channel":"book","symbol":symbols,"depth":100,"snapshot":true}});
    write
        .send(Message::Text(subscribe.to_string().into()))
        .await
        .map_err(|e| fault(venue, "subscribe", e))?;
    let mut local: BTreeMap<String, (BTreeMap<Decimal, Decimal>, BTreeMap<Decimal, Decimal>)> =
        BTreeMap::new();
    loop {
        let Some(msg) = read.next().await else {
            return Err(fault(venue, "disconnect", "socket closed"));
        };
        match msg.map_err(|e| fault(venue, "read", e))? {
            Message::Text(text) => {
                let v: Value =
                    serde_json::from_str(&text).map_err(|e| fault(venue, "decode", e))?;
                if v["success"].as_bool() == Some(false) {
                    return Err(fault(venue, "subscription_rejected", v.to_string()));
                }
                if v["channel"].as_str() != Some("book") {
                    continue;
                }
                let kind = v["type"].as_str().unwrap_or("");
                if kind != "snapshot" && kind != "update" {
                    continue;
                }
                let rows = v["data"]
                    .as_array()
                    .ok_or_else(|| fault(venue, "decode", "book data is not an array"))?;
                for row in rows {
                    let symbol = row["symbol"].as_str().unwrap_or("");
                    let Some(market) = lookup.get(symbol) else {
                        continue;
                    };
                    let received = Utc::now().timestamp_millis();
                    let exchange_ts = timestamp(&row["timestamp"]);
                    let expected = checksum_value(&row["checksum"])
                        .ok_or_else(|| fault(venue, "checksum", "missing or invalid checksum"))?;
                    if kind == "snapshot" {
                        let bids = object_level_map(&row["bids"]);
                        let asks = object_level_map(&row["asks"]);
                        if kraken_checksum(&bids, &asks) != expected {
                            return Err(fault(
                                venue,
                                "checksum_mismatch",
                                format!("{symbol}: snapshot checksum mismatch (expected {expected}, computed {})", kraken_checksum(&bids, &asks)),
                            ));
                        }
                        let book = Book {
                            market: market.clone(),
                            bids: ordered_levels(&bids, true),
                            asks: ordered_levels(&asks, false),
                            received_at_ms: received,
                            sequence: None,
                            health: BookHealth::Online,
                        };
                        book.validate(2_000, received)
                            .map_err(|e| fault(venue, "invalid_snapshot", e))?;
                        local.insert(symbol.to_string(), (bids, asks));
                        tx.send(MarketEvent::Snapshot {
                            book,
                            exchange_ts_ms: Some(exchange_ts),
                            complete: true,
                            checksum_valid: true,
                            raw_payload: Some(row.clone()),
                        })
                        .await
                        .map_err(|e| fault(venue, "event_channel", e))?;
                    } else {
                        let Some((bids, asks)) = local.get_mut(symbol) else {
                            return Err(fault(venue, "update_before_snapshot", symbol));
                        };
                        let mut bid_updates = object_updates(&row["bids"]);
                        let mut ask_updates = object_updates(&row["asks"]);
                        apply_map(bids, &bid_updates);
                        apply_map(asks, &ask_updates);
                        trim_kraken_depth(bids, asks, 100, &mut bid_updates, &mut ask_updates);
                        if kraken_checksum(bids, asks) != expected {
                            return Err(fault(
                                venue,
                                "checksum_mismatch",
                                format!("{symbol}: update checksum mismatch (expected {expected}, computed {})", kraken_checksum(bids, asks)),
                            ));
                        }
                        let check = Book {
                            market: market.clone(),
                            bids: ordered_levels(bids, true),
                            asks: ordered_levels(asks, false),
                            received_at_ms: received,
                            sequence: None,
                            health: BookHealth::Online,
                        };
                        check
                            .validate(2_000, received)
                            .map_err(|e| fault(venue, "invalid_update", e))?;
                        tx.send(MarketEvent::Delta {
                            market: market.clone(),
                            exchange_ts_ms: Some(exchange_ts),
                            received_at_ms: received,
                            sequence: None,
                            previous_sequence: None,
                            bids: bid_updates,
                            asks: ask_updates,
                            checksum_valid: true,
                            raw_payload: Some(row.clone()),
                        })
                        .await
                        .map_err(|e| fault(venue, "event_channel", e))?;
                    }
                }
            }
            Message::Ping(p) => write
                .send(Message::Pong(p))
                .await
                .map_err(|e| fault(venue, "pong", e))?,
            Message::Close(_) => return Err(fault(venue, "disconnect", "server closed socket")),
            _ => {}
        }
    }
}

async fn coinbase_stream(
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
    let venue = "coinbase";
    let lookup: BTreeMap<String, MarketKey> = subs
        .iter()
        .map(|s| (s.market.native_symbol.clone(), s.market.clone()))
        .collect();
    if lookup.is_empty() {
        return Ok(());
    }
    let (socket, _) = connect_async("wss://ws-feed.exchange.coinbase.com")
        .await
        .map_err(|e| fault(venue, "connect", e))?;
    let (mut write, mut read) = socket.split();
    let products: Vec<String> = lookup.keys().cloned().collect();
    // level2_batch is the public, unauthenticated L2 channel; heartbeat keeps
    // quiet products active on the same connection.
    let subscribe =
        json!({"type":"subscribe","product_ids":products,"channels":["level2_batch","heartbeat"]});
    write
        .send(Message::Text(subscribe.to_string().into()))
        .await
        .map_err(|e| fault(venue, "subscribe", e))?;
    let mut local: BTreeMap<String, (BTreeMap<Decimal, Decimal>, BTreeMap<Decimal, Decimal>)> =
        BTreeMap::new();
    loop {
        let Some(msg) = read.next().await else {
            return Err(fault(venue, "disconnect", "socket closed"));
        };
        match msg.map_err(|e| fault(venue, "read", e))? {
            Message::Text(text) => {
                let v: Value =
                    serde_json::from_str(&text).map_err(|e| fault(venue, "decode", e))?;
                let kind = v["type"].as_str().unwrap_or("");
                if kind == "error" {
                    return Err(fault(venue, "exchange_error", v.to_string()));
                }
                if kind == "subscriptions" {
                    continue;
                }
                if kind == "heartbeat" {
                    let _ = tx
                        .send(MarketEvent::Heartbeat {
                            venue: venue.into(),
                            received_at_ms: Utc::now().timestamp_millis(),
                        })
                        .await;
                    continue;
                }
                let product = v["product_id"].as_str().unwrap_or("");
                let Some(market) = lookup.get(product) else {
                    continue;
                };
                let received = Utc::now().timestamp_millis();
                let exchange_ts = v["time"]
                    .as_str()
                    .map(|s| timestamp(&Value::String(s.to_string())));
                if kind == "snapshot" {
                    let bids = level_map(&v["bids"]);
                    let asks = level_map(&v["asks"]);
                    let book = coinjar_book(market, &bids, &asks, received);
                    if let Err(error) = book.validate(2_000, received) {
                        tx.send(MarketEvent::MarketFault {
                            market: market.clone(),
                            category: "invalid_snapshot".into(),
                            detail: error,
                            received_at_ms: received,
                        })
                        .await
                        .map_err(|e| fault(venue, "event_channel", e))?;
                        continue;
                    }
                    local.insert(product.to_string(), (bids, asks));
                    tx.send(MarketEvent::Snapshot {
                        book,
                        exchange_ts_ms: exchange_ts,
                        complete: true,
                        checksum_valid: true,
                        raw_payload: Some(v.clone()),
                    })
                    .await
                    .map_err(|e| fault(venue, "event_channel", e))?;
                } else if kind == "l2update" {
                    let Some((bids, asks)) = local.get_mut(product) else {
                        // This product is awaiting a fresh snapshot; other products
                        // on the multiplexed Coinbase connection remain healthy.
                        continue;
                    };
                    let mut bid_updates = Vec::new();
                    let mut ask_updates = Vec::new();
                    for change in v["changes"].as_array().into_iter().flatten() {
                        let Some(parts) = change.as_array() else {
                            continue;
                        };
                        let (Some(side), Some(price), Some(amount)) = (
                            parts.first().and_then(Value::as_str),
                            parts.get(1).and_then(dec),
                            parts.get(2).and_then(dec),
                        ) else {
                            continue;
                        };
                        let update = LevelUpdate { price, amount };
                        match side {
                            "buy" => bid_updates.push(update),
                            "sell" => ask_updates.push(update),
                            _ => {}
                        }
                    }
                    apply_map(bids, &bid_updates);
                    apply_map(asks, &ask_updates);
                    let book = coinjar_book(market, bids, asks, received);
                    if let Err(error) = book.validate(2_000, received) {
                        // The local product book is now untrustworthy. Discard it
                        // and wait for Coinbase to send a new snapshot for this
                        // product instead of restarting every product on the socket.
                        local.remove(product);
                        tx.send(MarketEvent::MarketFault {
                            market: market.clone(),
                            category: "invalid_delta".into(),
                            detail: error,
                            received_at_ms: received,
                        })
                        .await
                        .map_err(|e| fault(venue, "event_channel", e))?;
                        continue;
                    }
                    tx.send(MarketEvent::Delta {
                        market: market.clone(),
                        exchange_ts_ms: exchange_ts,
                        received_at_ms: received,
                        sequence: None,
                        previous_sequence: None,
                        bids: bid_updates,
                        asks: ask_updates,
                        checksum_valid: true,
                        raw_payload: Some(v.clone()),
                    })
                    .await
                    .map_err(|e| fault(venue, "event_channel", e))?;
                }
            }
            Message::Ping(p) => write
                .send(Message::Pong(p))
                .await
                .map_err(|e| fault(venue, "pong", e))?,
            Message::Close(_) => return Err(fault(venue, "disconnect", "server closed socket")),
            _ => {}
        }
    }
}

async fn bitstamp_stream(
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
    let venue = "bitstamp";
    let lookup: BTreeMap<String, MarketKey> = subs
        .iter()
        .map(|s| {
            let id = s
                .market
                .native_symbol
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            (format!("order_book_{id}"), s.market.clone())
        })
        .collect();
    if lookup.is_empty() {
        return Ok(());
    }
    let (socket, _) = connect_async("wss://ws.bitstamp.net")
        .await
        .map_err(|e| fault(venue, "connect", e))?;
    let (mut write, mut read) = socket.split();
    for channel in lookup.keys() {
        let request = json!({"event":"bts:subscribe","data":{"channel":channel}});
        write
            .send(Message::Text(request.to_string().into()))
            .await
            .map_err(|e| fault(venue, "subscribe", e))?;
    }
    loop {
        let Some(msg) = read.next().await else {
            return Err(fault(venue, "disconnect", "socket closed"));
        };
        match msg.map_err(|e| fault(venue, "read", e))? {
            Message::Text(text) => {
                let v: Value =
                    serde_json::from_str(&text).map_err(|e| fault(venue, "decode", e))?;
                if v["event"].as_str() == Some("bts:subscription_succeeded") {
                    continue;
                }
                if v["event"].as_str() == Some("bts:error") {
                    return Err(fault(venue, "subscription_error", v.to_string()));
                }
                let channel = v["channel"].as_str().unwrap_or("");
                let Some(market) = lookup.get(channel) else {
                    continue;
                };
                let data = &v["data"];
                let mut bids = levels(&data["bids"]);
                let mut asks = levels(&data["asks"]);
                bids.sort_by(|a, b| b.price.cmp(&a.price));
                asks.sort_by(|a, b| a.price.cmp(&b.price));
                let received = Utc::now().timestamp_millis();
                let exchange_ts = data["microtimestamp"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|us| us / 1_000)
                    .or_else(|| {
                        data["timestamp"]
                            .as_str()
                            .and_then(|s| s.parse::<i64>().ok())
                            .map(|s| s * 1_000)
                    });
                let book = Book {
                    market: market.clone(),
                    bids,
                    asks,
                    received_at_ms: received,
                    sequence: None,
                    health: BookHealth::Online,
                };
                book.validate(2_000, received)
                    .map_err(|e| fault(venue, "invalid_snapshot", format!("{channel}: {e}")))?;
                tx.send(MarketEvent::Snapshot {
                    book,
                    exchange_ts_ms: exchange_ts,
                    complete: true,
                    checksum_valid: true,
                    raw_payload: Some(v.clone()),
                })
                .await
                .map_err(|e| fault(venue, "event_channel", e))?;
            }
            Message::Ping(p) => write
                .send(Message::Pong(p))
                .await
                .map_err(|e| fault(venue, "pong", e))?,
            Message::Close(_) => return Err(fault(venue, "disconnect", "server closed socket")),
            _ => {}
        }
    }
}

async fn gate_stream(
    subs: Vec<MarketSubscription>,
    tx: mpsc::Sender<MarketEvent>,
) -> std::result::Result<(), AdapterFault> {
    let venue = "gate";
    let lookup: BTreeMap<String, MarketKey> = subs
        .iter()
        .map(|s| (s.market.native_symbol.clone(), s.market.clone()))
        .collect();
    if lookup.is_empty() {
        return Ok(());
    }
    let (socket, _) = connect_async("wss://api.gateio.ws/ws/v4/")
        .await
        .map_err(|e| fault(venue, "connect", e))?;
    let (mut write, mut read) = socket.split();
    let now = Utc::now().timestamp() as u64;
    for (i, symbol) in lookup.keys().enumerate() {
        let request = json!({"time":now,"id":i+1,"channel":"spot.order_book","event":"subscribe",
   "payload":[symbol,"100","100ms"]});
        write
            .send(Message::Text(request.to_string().into()))
            .await
            .map_err(|e| fault(venue, "subscribe", e))?;
    }
    loop {
        let Some(msg) = read.next().await else {
            return Err(fault(venue, "disconnect", "socket closed"));
        };
        match msg.map_err(|e| fault(venue, "read", e))? {
            Message::Text(text) => {
                let v: Value =
                    serde_json::from_str(&text).map_err(|e| fault(venue, "decode", e))?;
                if v["error"].is_object() {
                    return Err(fault(
                        venue,
                        "subscription_or_exchange_error",
                        v.to_string(),
                    ));
                }
                if v["channel"].as_str() != Some("spot.order_book")
                    || v["event"].as_str() != Some("update")
                {
                    continue;
                }
                let row = &v["result"];
                let symbol = row["s"].as_str().unwrap_or("");
                let Some(market) = lookup.get(symbol) else {
                    continue;
                };
                let bids = levels(&row["bids"]);
                let asks = levels(&row["asks"]);
                let mut book = Book {
                    market: market.clone(),
                    bids,
                    asks,
                    received_at_ms: Utc::now().timestamp_millis(),
                    sequence: row["lastUpdateId"]
                        .as_u64()
                        .or_else(|| row["lastUpdateId"].as_str().and_then(|s| s.parse().ok())),
                    health: BookHealth::Online,
                };
                book.bids.sort_by(|a, b| b.price.cmp(&a.price));
                book.asks.sort_by(|a, b| a.price.cmp(&b.price));
                if let Err(error) = book.validate(2_000, book.received_at_ms) {
                    return Err(fault(
                        venue,
                        "invalid_snapshot",
                        format!("{symbol}: {error}"),
                    ));
                }
                let exchange_ts = row["t"]
                    .as_i64()
                    .or_else(|| row["t"].as_u64().map(|n| n as i64));
                tx.send(MarketEvent::Snapshot {
                    book,
                    exchange_ts_ms: exchange_ts,
                    complete: true,
                    checksum_valid: true,
                    raw_payload: Some(v.clone()),
                })
                .await
                .map_err(|e| fault(venue, "event_channel", e))?;
            }
            Message::Ping(p) => write
                .send(Message::Pong(p))
                .await
                .map_err(|e| fault(venue, "pong", e))?,
            Message::Close(_) => return Err(fault(venue, "disconnect", "server closed socket")),
            _ => {}
        }
    }
}

async fn supervise_native<F, Fut>(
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
        let started = std::time::Instant::now();
        let run = AssertUnwindSafe(runner(subs.clone(), tx.clone())).catch_unwind();
        tokio::pin!(run);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let e = loop {
            tokio::select! {
             result=&mut run=>{
              break match result {
               Ok(Ok(()))=>fault(&venue,"stream_ended","native feed ended"),
               Ok(Err(error))=>error,
               Err(payload)=>fault(&venue,"task_panic",panic_detail(payload)),
              };
             }
             _=heartbeat.tick()=>{
              let _=tx.send(MarketEvent::Heartbeat{venue:venue.clone(),received_at_ms:Utc::now().timestamp_millis()}).await;
             }
            }
        };
        let _ = tx
            .send(MarketEvent::Fault {
                venue: venue.clone(),
                category: e.category,
                detail: e.detail,
                received_at_ms: Utc::now().timestamp_millis(),
            })
            .await;
        if started.elapsed() >= Duration::from_secs(60) {
            delay = Duration::from_millis(500);
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}
fn panic_detail(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "native feed panicked with a non-string payload".into()
    }
}

fn mexc_chunk_size() -> usize {
    std::env::var("ARB_FEED_CHUNK_MEXC")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| (1..=30).contains(v))
        .unwrap_or(30)
}
fn native_chunk_size(venue: &str) -> usize {
    let key = format!("ARB_FEED_CHUNK_{}", venue.to_ascii_uppercase());
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| (1..=100).contains(v))
        .unwrap_or(100)
}
pub fn launch_native_feeds(
    markets: &MarketRegistry,
    assets: &AssetRegistry,
    tx: mpsc::Sender<MarketEvent>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    let coinjar = markets.subscriptions_for_venue("coinjar", assets);
    if !coinjar.is_empty() {
        eprintln!(
            "FEED_PLAN venue=coinjar markets={} mode=native_phoenix_full_book connections=1",
            coinjar.len()
        );
        handles.push(tokio::spawn(supervise_native(
            "coinjar".into(),
            coinjar,
            tx.clone(),
            coinjar_stream,
        )));
    }
    macro_rules! launch_native_chunks {
        ($venue:literal,$runner:ident) => {
            let subscriptions = markets.subscriptions_for_venue($venue, assets);
            let chunk_size = native_chunk_size($venue);
            let mut connections = 0usize;
            for chunk in subscriptions.chunks(chunk_size) {
                handles.push(tokio::spawn(supervise_native(
                    $venue.into(),
                    chunk.to_vec(),
                    tx.clone(),
                    $runner,
                )));
                connections += 1;
            }
            eprintln!(
                "FEED_PLAN venue={} markets={} mode=native_websocket chunk_size={} connections={}",
                $venue,
                subscriptions.len(),
                chunk_size,
                connections
            );
        };
    }
    launch_native_chunks!("kraken", kraken_stream);
    launch_native_chunks!("coinbase", coinbase_stream);
    launch_native_chunks!("bitstamp", bitstamp_stream);
    launch_native_chunks!("gate", gate_stream);
    let mexc = markets.subscriptions_for_venue("mexc", assets);
    let mexc_size = mexc_chunk_size();
    let mut mexc_connections = 0usize;
    for chunk in mexc.chunks(mexc_size) {
        handles.push(tokio::spawn(supervise_native(
            "mexc".into(),
            chunk.to_vec(),
            tx.clone(),
            mexc_stream,
        )));
        mexc_connections += 1;
    }
    eprintln!("FEED_PLAN venue=mexc markets={} mode=native_protobuf_multiplexed chunk_size={} connections={}",
  mexc.len(),mexc_size,mexc_connections);
    let btcmarkets = markets.subscriptions_for_venue("btcmarkets", assets);
    if !btcmarkets.is_empty() {
        eprintln!(
            "FEED_PLAN venue=btcmarkets markets={} mode=native_websocket connections=1",
            btcmarkets.len()
        );
        handles.push(tokio::spawn(supervise_native(
            "btcmarkets".into(),
            btcmarkets,
            tx.clone(),
            btcmarkets_stream,
        )));
    }
    handles
}

#[cfg(test)]
mod btcmarkets_checksum_tests {
    use super::btc_checksum;
    use rust_decimal::Decimal;
    use std::collections::BTreeMap;
    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }
    #[test]
    fn matches_published_btc_markets_checksum_vector() {
        let bids = BTreeMap::from([(d("0.99"), d("1"))]);
        let asks = BTreeMap::from([(d("1.01"), d("2"))]);
        assert_eq!(btc_checksum(&bids, &asks), 2_111_165_642);
    }
    #[test]
    fn matches_published_decimal_precision_checksum_vector() {
        let bids = BTreeMap::new();
        let asks = BTreeMap::from([(d("16015.39"), d("0.15"))]);
        assert_eq!(btc_checksum(&bids, &asks), 3_417_282_216);
    }
}

#[cfg(test)]
mod kraken_v2_tests {
    use super::*;
    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }
    #[test]
    fn checksum_uses_asks_before_bids_and_top_of_book_order() {
        let bids = BTreeMap::from([(d("0.99"), d("1"))]);
        let asks = BTreeMap::from([(d("1.01"), d("2"))]);
        assert_eq!(kraken_checksum(&bids, &asks), 629_245_110);
    }
    #[test]
    fn depth_trimming_emits_deletions_for_the_downstream_book() {
        let mut bids = BTreeMap::from([(d("99"), d("1")), (d("100"), d("1")), (d("101"), d("1"))]);
        let mut asks = BTreeMap::from([(d("102"), d("1")), (d("103"), d("1")), (d("104"), d("1"))]);
        let mut bid_updates = Vec::new();
        let mut ask_updates = Vec::new();
        trim_kraken_depth(&mut bids, &mut asks, 2, &mut bid_updates, &mut ask_updates);
        assert_eq!(bids.len(), 2);
        assert_eq!(asks.len(), 2);
        assert_eq!(
            bid_updates,
            vec![LevelUpdate {
                price: d("99"),
                amount: Decimal::ZERO
            }]
        );
        assert_eq!(
            ask_updates,
            vec![LevelUpdate {
                price: d("104"),
                amount: Decimal::ZERO
            }]
        );
    }
}

#[cfg(test)]
mod mexc_protobuf_tests {
    use super::*;
    fn put_varint(mut value: u64, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push((value as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }
    fn field_bytes(field: u64, value: &[u8], out: &mut Vec<u8>) {
        put_varint((field << 3) | 2, out);
        put_varint(value.len() as u64, out);
        out.extend_from_slice(value);
    }
    fn field_text(field: u64, value: &str, out: &mut Vec<u8>) {
        field_bytes(field, value.as_bytes(), out);
    }
    fn field_varint(field: u64, value: u64, out: &mut Vec<u8>) {
        put_varint(field << 3, out);
        put_varint(value, out);
    }
    fn item(price: &str, quantity: &str) -> Vec<u8> {
        let mut out = Vec::new();
        field_text(1, price, &mut out);
        field_text(2, quantity, &mut out);
        out
    }
    fn sample_book() -> Book {
        Book {
            market: MarketKey {
                venue: "mexc".into(),
                native_symbol: "BTCUSDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            bids: vec![Level {
                price: Decimal::from(99),
                amount: Decimal::ONE,
            }],
            asks: vec![Level {
                price: Decimal::from(101),
                amount: Decimal::ONE,
            }],
            received_at_ms: 1,
            sequence: Some(10),
            health: BookHealth::Online,
        }
    }
    #[test]
    fn decodes_mexc_wrapper_and_aggregated_depth_versions() {
        let mut depth = Vec::new();
        field_bytes(1, &item("101", "3"), &mut depth);
        field_bytes(2, &item("99", "2"), &mut depth);
        field_text(3, "spot@public.aggre.depth.v3.api.pb@100ms", &mut depth);
        field_text(4, "10", &mut depth);
        field_text(5, "11", &mut depth);
        let mut wrapper = Vec::new();
        field_text(
            1,
            "spot@public.aggre.depth.v3.api.pb@100ms@BTCUSDT",
            &mut wrapper,
        );
        field_text(3, "BTCUSDT", &mut wrapper);
        field_varint(6, 1_700_000_000_000, &mut wrapper);
        field_bytes(313, &depth, &mut wrapper);
        let parsed = parse_mexc_wrapper(&wrapper).unwrap();
        assert_eq!(parsed.symbol, "BTCUSDT");
        assert_eq!(parsed.from_version, 10);
        assert_eq!(parsed.to_version, 11);
        assert_eq!(parsed.send_time_ms, Some(1_700_000_000_000));
        assert_eq!(
            parsed.bids[0],
            LevelUpdate {
                price: Decimal::from(99),
                amount: Decimal::from(2)
            }
        );
        assert_eq!(
            parsed.asks[0],
            LevelUpdate {
                price: Decimal::from(101),
                amount: Decimal::from(3)
            }
        );
    }
    #[test]
    fn snapshot_buffer_discards_old_updates_and_rejects_sequence_gaps() {
        let mut book = sample_book();
        let mut version = 10;
        let mut buffered = vec![
            MexcDepthDelta {
                symbol: "BTCUSDT".into(),
                from_version: 8,
                to_version: 10,
                send_time_ms: None,
                bids: vec![],
                asks: vec![],
            },
            MexcDepthDelta {
                symbol: "BTCUSDT".into(),
                from_version: 10,
                to_version: 11,
                send_time_ms: None,
                bids: vec![LevelUpdate {
                    price: Decimal::from(99),
                    amount: Decimal::from(2),
                }],
                asks: vec![],
            },
        ];
        sync_mexc_buffer(&mut book, &mut version, &mut buffered).unwrap();
        assert_eq!(version, 11);
        assert_eq!(book.bids[0].amount, Decimal::from(2));
        let mut gap = vec![MexcDepthDelta {
            symbol: "BTCUSDT".into(),
            from_version: 13,
            to_version: 14,
            send_time_ms: None,
            bids: vec![],
            asks: vec![],
        }];
        assert!(sync_mexc_buffer(&mut book, &mut version, &mut gap).is_err());
    }
}
