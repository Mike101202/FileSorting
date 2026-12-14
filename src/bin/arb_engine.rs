use anyhow::{Context,Result};
use chrono::DateTime;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::BTreeMap,fs::File,io::{BufRead,BufReader},str::FromStr};
use arb14_exchange_sweep::engine::{
 Book,BookHealth,Level,MarketKey,assets::AssetRegistry,
 fees::{FeeRegistry,FeePolicy},market_registry::MarketRegistry,direct::scan_direct,route::find_cycles,
 ripple::{RippleEngine,RippleConfig},treasury::Treasury,journal::{EventJournal,JournalEvent},
};
fn dec(v:&Value)->Result<Decimal>{Ok(Decimal::from_str(v.as_str().unwrap_or(&v.to_string()))?)}
fn venue_id(v:&str)->String{match v.to_ascii_lowercase().as_str(){
 "btc markets"|"btcmarkets"=>"btcmarkets".into(),"gate.io"|"gateio"=>"gate".into(),
 "crypto.com"|"cryptocom"=>"cryptocom".into(),other=>other.replace(' ',"").replace('.',"")
}}
fn parse_levels(v:&Value)->Result<Vec<Level>>{
 let rows=v.as_array().context("book side is not an array")?;
 rows.iter().map(|row|{
  if let Some(a)=row.as_array(){Ok(Level{price:dec(a.get(0).context("level price missing")?)?,amount:dec(a.get(1).context("level quantity missing")?)?})}
  else{Ok(Level{price:dec(&row["price"])?,amount:dec(&row["amount"])})}
 }).collect()
}
fn parse_book(v:&Value)->Result<Book>{
 if v.get("market").map(Value::is_object).unwrap_or(false){
  let market:MarketKey=serde_json::from_value(v["market"].clone())?;
  return Ok(Book{market,bids:parse_levels(&v["bids"])?,asks:parse_levels(&v["asks"])?,
   received_at_ms:v["received_at_ms"].as_i64().unwrap_or(0),sequence:v["sequence"].as_u64(),
   health:serde_json::from_value(v.get("health").cloned().unwrap_or(Value::String("online".into())))?});
 }
 let exchange=v["exchange"].as_str().context("exchange missing")?;
 let symbol=v["market"].as_str().context("native market symbol missing")?;
 let base=v["base"].as_str().context("base asset missing")?;
 let quote=v["quote"].as_str().context("quote asset missing")?;
 let raw=&v["raw_payload"];
 let bids=if raw["bids"].is_array(){parse_levels(&raw["bids"])?}else{parse_levels(&v["bids_top_5"])?};
 let asks=if raw["asks"].is_array(){parse_levels(&raw["asks"])?}else{parse_levels(&v["asks_top_5"])?};
 let received=if let Some(ms)=v["received_at_ms"].as_i64(){ms}else{
  DateTime::parse_from_rfc3339(v["captured_at_utc"].as_str().context("captured_at_utc missing")?)?.timestamp_millis()
 };
 let sequence=v["sequence_raw"].as_str().and_then(|s|s.parse::<u64>().ok()).or_else(||v["sequence"].as_u64());
 let valid=v["valid_shape"].as_bool().unwrap_or(true)&&v["http_status"].as_i64().unwrap_or(200)==200;
 Ok(Book{market:MarketKey{venue:venue_id(exchange),native_symbol:symbol.into(),base:base.into(),quote:quote.into()},
  bids,asks,received_at_ms:received,sequence,health:if valid{BookHealth::Online}else{BookHealth::Offline}})
}
fn load_books(path:&str)->Result<Vec<Book>>{
 let f=File::open(path).with_context(||format!("open {path}"))?;let mut out=Vec::new();
 for (i,line) in BufReader::new(f).lines().enumerate(){let line=line?;if line.trim().is_empty(){continue;}
  let v:Value=serde_json::from_str(&line).with_context(||format!("JSON line {}",i+1))?;
  out.push(parse_book(&v).with_context(||format!("parse book line {}",i+1))?);
 }Ok(out)
}
fn load_treasury(path:&str)->Result<Treasury>{
 let raw=std::fs::read_to_string(path).with_context(||format!("read {path}"))?;Ok(serde_json::from_str(&raw)?)
}
fn main()->Result<()>{
 let args:Vec<String>=std::env::args().collect();
 let books_path=args.get(1).map(String::as_str).unwrap_or("orderbooks.jsonl");
 let fee_path=args.get(2).map(String::as_str).unwrap_or("fee_registry.json");
 let treasury_path=args.get(3).map(String::as_str).unwrap_or("treasury.json");
 let asset_path=args.get(4).map(String::as_str).unwrap_or("asset_registry.jsonl");
 let market_path=args.get(5).map(String::as_str).unwrap_or("normalized_market_data/markets.jsonl");
 let now=chrono::Utc::now().timestamp_millis();
 let history=load_books(books_path)?;
 let mut latest:BTreeMap<(String,String),Book>=BTreeMap::new();
 for b in &history{latest.insert((b.market.venue.clone(),b.market.native_symbol.clone()),b.clone());}
 let assets=AssetRegistry::load_jsonl(asset_path)?;
 let market_registry=MarketRegistry::load_jsonl(market_path)?;
 let books:Vec<Book>=latest.into_values().filter(|b|
  market_registry.eligible(&b.market.venue,&b.market.native_symbol)&&
  assets.market_is_crypto_crypto(&b.market.venue,&b.market.base,&b.market.quote)).collect();
 let registry=FeeRegistry::load(fee_path)?;
 let treasury=load_treasury(treasury_path)?;
 let mut fees:BTreeMap<(String,String),FeePolicy>=BTreeMap::new();
 for b in &books{
  let fee_token=registry.venues.get(&b.market.venue).and_then(|r|r.third_token.clone().or_else(||r.fee_currency.get(6..).filter(|_|r.fee_currency.to_ascii_lowercase().starts_with("third:")).map(str::to_owned)))
   .map(|token|treasury.available(&b.market.venue,&token));
  if let Some(policy)=registry.resolve_taker(&b.market.venue,&b.market.native_symbol,now,fee_token){
   fees.insert((b.market.venue.clone(),b.market.native_symbol.clone()),policy);
  }
 }
 let rules=market_registry.rules_map();
 let book_time=books.iter().map(|b|b.received_at_ms).max().unwrap_or(now);
 let direct=scan_direct(&books,&fees,&rules,&assets,&treasury,2_000,book_time,Decimal::ZERO);
 let cycles=find_cycles(&books,&fees,&rules,&treasury,2_000,book_time,5,Decimal::ONE,Decimal::ZERO);
 println!("ARBITRAGE ENGINE — MONITOR / REPLAY MODE");
 println!("Historical book events: {} | latest eligible books: {} | verified market fee policies: {} | asset mappings: {} | market records: {} | treasury nodes: {}",history.len(),books.len(),fees.len(),assets.len(),market_registry.len(),treasury.balances.len());
 println!("Executable direct cross-exchange candidates: {}",direct.len());
 for o in direct.iter().take(30){println!("{:>10}% {} {} -> {} qty={} profit={} {}",o.net_return_pct,o.base,o.buy_venue,o.sell_venue,o.base_quantity,o.profit,o.quote);}
 println!("Executable same-venue cycles (2–5 legs): {}",cycles.len());
 for o in cycles.iter().take(30){println!("{:>10}% {} {} -> {} legs={}",o.net_return_pct,o.venue,o.start_asset,o.output_amount,o.conversions.len());}
 let mut ripple=RippleEngine::default();let cfg=RippleConfig::default();
 let mut journal=EventJournal::open("data/market_events.jsonl")?;let mut shocks=0usize;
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
 println!("Ripple shocks detected in historical stream: {}",shocks);Ok(())
}
