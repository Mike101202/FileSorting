use anyhow::Result;
use rust_decimal::Decimal;
use serde::{Deserialize,Serialize};
use std::{collections::BTreeMap,future::Future,pin::Pin,time::Duration};
use tokio::sync::mpsc;
use crate::engine::{Book,BookHealth,Level,MarketKey};

#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct LevelUpdate{pub price:Decimal,pub amount:Decimal}
#[derive(Clone,Debug,Serialize,Deserialize)]
#[serde(tag="kind",rename_all="snake_case")]
pub enum MarketEvent{
 Snapshot{book:Book,exchange_ts_ms:Option<i64>,complete:bool,checksum_valid:bool},
 Delta{market:MarketKey,exchange_ts_ms:Option<i64>,received_at_ms:i64,sequence:Option<u64>,previous_sequence:Option<u64>,bids:Vec<LevelUpdate>,asks:Vec<LevelUpdate>,checksum_valid:bool},
 Heartbeat{venue:String,received_at_ms:i64},
 Fault{venue:String,category:String,detail:String,received_at_ms:i64},
}
#[derive(Clone,Debug,Default)]
pub struct BookMeta{pub exchange_ts_ms:Option<i64>,pub complete:bool,pub checksum_valid:bool,pub last_sync_ms:i64}
#[derive(Default)]
pub struct BookStore{books:BTreeMap<MarketKey,Book>,meta:BTreeMap<MarketKey,BookMeta>}
impl BookStore{
 pub fn snapshot(&mut self,mut book:Book,exchange_ts_ms:Option<i64>,complete:bool,checksum_valid:bool)->Result<(),String>{
  if !complete||!checksum_valid{book.health=BookHealth::Recovering;return Err("snapshot incomplete or checksum invalid".into());}
  book.health=BookHealth::Online;book.validate(i64::MAX,book.received_at_ms)?;
  let key=book.market.clone();self.meta.insert(key.clone(),BookMeta{exchange_ts_ms,complete,checksum_valid,last_sync_ms:book.received_at_ms});
  self.books.insert(key,book);Ok(())
 }
 pub fn delta(&mut self,market:&MarketKey,received_at_ms:i64,exchange_ts_ms:Option<i64>,sequence:Option<u64>,previous_sequence:Option<u64>,bids:&[LevelUpdate],asks:&[LevelUpdate],checksum_valid:bool)->Result<(),String>{
  let book=self.books.get_mut(market).ok_or("delta received before snapshot")?;
  let gap=match (book.sequence,previous_sequence,sequence){(Some(current),Some(prev),Some(next))=>prev!=current||next<=current,_=>false};
  if gap||!checksum_valid{book.health=BookHealth::Recovering;return Err(if gap{"sequence gap; REST resynchronisation required"}else{"checksum failure; REST resynchronisation required"}.into());}
  apply(&mut book.bids,bids,true);apply(&mut book.asks,asks,false);
  book.sequence=sequence.or(book.sequence);book.received_at_ms=received_at_ms;
  if let Err(e)=book.validate(i64::MAX,received_at_ms){book.health=BookHealth::Recovering;return Err(e);}
  if let Some(m)=self.meta.get_mut(market){m.exchange_ts_ms=exchange_ts_ms;m.checksum_valid=checksum_valid;m.last_sync_ms=received_at_ms;}
  Ok(())
 }
 pub fn get(&self,key:&MarketKey)->Option<&Book>{self.books.get(key)}
 pub fn all(&self)->Vec<Book>{self.books.values().cloned().collect()}
 pub fn mark_venue(&mut self,venue:&str,health:BookHealth){for (k,b) in self.books.iter_mut(){if k.venue==venue{b.health=health;}}}
}
fn apply(levels:&mut Vec<Level>,updates:&[LevelUpdate],descending:bool){
 for u in updates{
  if let Some(i)=levels.iter().position(|l|l.price==u.price){
   if u.amount<=Decimal::ZERO{levels.remove(i);}else{levels[i].amount=u.amount;}
  }else if u.amount>Decimal::ZERO{levels.push(Level{price:u.price,amount:u.amount});}
 }
 levels.sort_by(|a,b|if descending{b.price.cmp(&a.price)}else{a.price.cmp(&b.price)});
}

#[derive(Clone,Debug)]
pub struct AdapterFault{pub venue:String,pub category:String,pub detail:String}
pub trait ExchangeAdapter:Send{
 fn venue(&self)->&str;
 fn run<'a>(&'a mut self,tx:mpsc::Sender<MarketEvent>)->Pin<Box<dyn Future<Output=std::result::Result<(),AdapterFault>>+Send+'a>>;
}
/// One supervisor per venue: a failing adapter never blocks other venue tasks.
pub async fn supervise<A:ExchangeAdapter+'static>(mut adapter:A,tx:mpsc::Sender<MarketEvent>){
 let venue=adapter.venue().to_string();let mut delay=Duration::from_millis(500);
 loop{
  match adapter.run(tx.clone()).await{
   Ok(())=>{let _=tx.send(MarketEvent::Fault{venue:venue.clone(),category:"stream_ended".into(),detail:"adapter ended".into(),received_at_ms:chrono::Utc::now().timestamp_millis()}).await;}
   Err(e)=>{let _=tx.send(MarketEvent::Fault{venue:venue.clone(),category:e.category,detail:e.detail,received_at_ms:chrono::Utc::now().timestamp_millis()}).await;}
  }
  tokio::time::sleep(delay).await;delay=(delay*2).min(Duration::from_secs(30));
 }
}
