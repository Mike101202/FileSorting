use anyhow::{Context,Result};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::BTreeMap,fs::File,io::{BufRead,BufReader},str::FromStr};
use arb14_exchange_sweep::engine::{
 Book,FeeRate,Level,MarketKey,VenueFee,execution::MarketRules,fees::FeeRegistry,
 direct::scan_direct,route::find_cycles,ripple::{RippleEngine,RippleConfig},
 treasury::Treasury,journal::{EventJournal,JournalEvent},
};
fn dec(v:&Value)->Result<Decimal>{Ok(Decimal::from_str(v.as_str().unwrap_or(&v.to_string()))?)}
fn load_books(path:&str)->Result<Vec<Book>>{
 let f=File::open(path).with_context(||format!("open {path}"))?;let mut out=Vec::new();
 for (i,line) in BufReader::new(f).lines().enumerate(){
  let line=line?;if line.trim().is_empty(){continue;}
  let v:Value=serde_json::from_str(&line).with_context(||format!("JSON line {}",i+1))?;
  let m:MarketKey=serde_json::from_value(v.get("market").cloned().context("market missing")?)?;
  let levels=|key:&str|->Result<Vec<Level>>{v[key].as_array().context("book side missing")?.iter().map(|l|Ok(Level{price:dec(&l["price"])?,amount:dec(&l["amount"])?})).collect()};
  out.push(Book{market:m,bids:levels("bids")?,asks:levels("asks")?,
   received_at_ms:v.get("received_at_ms").and_then(Value::as_i64).unwrap_or(0),
   sequence:v.get("sequence").and_then(Value::as_u64),
   health:serde_json::from_value(v.get("health").cloned().unwrap_or(Value::String("online".into())))?});
 }
 Ok(out)
}
fn load_treasury(path:&str)->Result<Treasury>{
 let raw=std::fs::read_to_string(path).with_context(||format!("read {path}"))?;
 Ok(serde_json::from_str(&raw)?)
}
fn main()->Result<()>{
 let args:Vec<String>=std::env::args().collect();
 let books_path=args.get(1).map(String::as_str).unwrap_or("normalized_market_data/live_books.jsonl");
 let fee_path=args.get(2).map(String::as_str).unwrap_or("fee_registry.json");
 let treasury_path=args.get(3).map(String::as_str).unwrap_or("treasury.json");
 let now=chrono::Utc::now().timestamp_millis();
 let history=load_books(books_path)?;
 let mut latest:BTreeMap<(String,String),Book>=BTreeMap::new();
 for b in &history{latest.insert((b.market.venue.clone(),b.market.native_symbol.clone()),b.clone());}
 let books:Vec<Book>=latest.into_values().collect();
 let registry=FeeRegistry::load(fee_path)?;
 let mut fees=BTreeMap::new();
 for (venue,r) in &registry.venues{
  if let Some(rate)=registry.verified_taker(venue,now){
   fees.insert(venue.clone(),VenueFee{maker:r.maker_rate.map(|x|FeeRate{rate:x,verified:r.verified}),
    taker:Some(FeeRate{rate,verified:true})});
  }
 }
 let treasury=load_treasury(treasury_path)?;
 let rules:BTreeMap<(String,String),MarketRules>=BTreeMap::new();
 let direct=scan_direct(&books,&fees,&rules,&treasury,2_000,now,Decimal::ZERO);
 let cycles=find_cycles(&books,&fees,&rules,2_000,now,5,Decimal::ONE,Decimal::ZERO);
 println!("ARBITRAGE ENGINE — MONITOR / REPLAY MODE");
 println!("Historical book events: {} | latest books: {} | verified fee venues: {} | treasury nodes: {}",history.len(),books.len(),fees.len(),treasury.balances.len());
 println!("Executable direct cross-exchange candidates: {}",direct.len());
 for o in direct.iter().take(30){println!("{:>10}% {} {} -> {} qty={} profit={} {}",o.net_return_pct,o.base,o.buy_venue,o.sell_venue,o.base_quantity,o.profit,o.quote);}
 println!("Executable same-venue cycles (2–5 legs): {}",cycles.len());
 for o in cycles.iter().take(30){println!("{:>10}% {} -> {} legs={}",o.net_return_pct,o.start_asset,o.output_amount,o.conversions.len());}
 // Independent historical event pass. Every raw book and detected shock is journalled.
 let mut ripple=RippleEngine::default();let cfg=RippleConfig::default();
 let mut journal=EventJournal::open("data/market_events.jsonl")?;
 let mut shocks=0usize;
 for b in &history{
  journal.append(&JournalEvent{schema:1,event_id:format!("book:{}:{}:{}",b.market.venue,b.market.native_symbol,b.received_at_ms),
   event_type:"book_snapshot".into(),venue:Some(b.market.venue.clone()),market:Some(b.market.native_symbol.clone()),
   exchange_ts_ms:None,received_ts_ms:b.received_at_ms,sequence:b.sequence,payload:serde_json::to_value(b)?})?;
  if let Some(s)=ripple.on_book(b,b.received_at_ms,&cfg){shocks+=1;
   journal.append(&JournalEvent{schema:1,event_id:format!("shock:{}:{}:{}",s.venue,s.market,s.received_ts_ms),
    event_type:"market_shock".into(),venue:Some(s.venue.clone()),market:Some(s.market.clone()),
    exchange_ts_ms:s.exchange_ts_ms,received_ts_ms:s.received_ts_ms,sequence:b.sequence,payload:serde_json::to_value(&s)?})?;
  }
 }
 println!("Ripple shocks detected in historical stream: {}",shocks);
 Ok(())
}
