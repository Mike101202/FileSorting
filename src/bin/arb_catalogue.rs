use anyhow::{bail, Context, Result};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{collections::{BTreeSet, HashSet}, env, fs, path::PathBuf, process::Command, time::Duration};

#[derive(Clone, Copy)]
enum Pagination { None, BybitCursor, OkxAfter, CoinbaseAfter }
struct Source { id: &'static str, file: &'static str, url: &'static str, pagination: Pagination }
const SOURCES: &[Source] = &[
 Source{id:"binance",file:"binance.json",url:"https://api.binance.com/api/v3/exchangeInfo",pagination:Pagination::None},
 Source{id:"bybit",file:"bybit_no_limit.json",url:"https://api.bybit.com/v5/market/instruments-info?category=spot&limit=1000",pagination:Pagination::BybitCursor},
 Source{id:"bitstamp",file:"bitstamp.json",url:"https://www.bitstamp.net/api/v2/trading-pairs-info/",pagination:Pagination::None},
 Source{id:"coinjar",file:"coinjar.json",url:"https://api.exchange.coinjar.com/products",pagination:Pagination::None},
 Source{id:"bitget",file:"bitget.json",url:"https://api.bitget.com/api/v2/spot/public/symbols",pagination:Pagination::None},
 Source{id:"coinbase",file:"coinbase_complete.json",url:"https://api.exchange.coinbase.com/products?limit=1000",pagination:Pagination::CoinbaseAfter},
 Source{id:"okx",file:"okx.json",url:"https://www.okx.com/api/v5/public/instruments?instType=SPOT&limit=100",pagination:Pagination::OkxAfter},
 Source{id:"kraken",file:"kraken.json",url:"https://api.kraken.com/0/public/AssetPairs",pagination:Pagination::None},
 Source{id:"mexc",file:"mexc.json",url:"https://api.mexc.com/api/v3/exchangeInfo",pagination:Pagination::None},
 Source{id:"gate",file:"gateio.json",url:"https://api.gateio.ws/api/v4/spot/currency_pairs",pagination:Pagination::None},
 Source{id:"kucoin",file:"kucoin.json",url:"https://api.kucoin.com/api/v2/symbols",pagination:Pagination::None},
 Source{id:"cryptocom",file:"cryptocom.json",url:"https://api.crypto.com/exchange/v1/public/get-instruments",pagination:Pagination::None},
 Source{id:"btcmarkets",file:"btc_markets.json",url:"https://api.btcmarkets.net/v3/markets",pagination:Pagination::None},
];

fn venue_id(s: &str) -> String {
 match s.to_ascii_lowercase().as_str() {
  "gate.io"|"gateio"=>"gate".into(), "crypto.com"|"cryptocom"=>"cryptocom".into(),
  "btc markets"|"btcmarkets"=>"btcmarkets".into(), "coinbase exchange"|"coinbase"=>"coinbase".into(),
  other=>other.replace('.',"").replace(' ',""),
 }
}
fn selected_source(id: &str, selected: &BTreeSet<String>) -> bool { selected.contains(&venue_id(id)) }
fn rows_mut<'a>(body: &'a mut Value, pagination: Pagination) -> Result<&'a mut Vec<Value>> {
 let path: &[&str] = match pagination {
  Pagination::BybitCursor=>&["result","list"], Pagination::OkxAfter=>&["data"],
  Pagination::CoinbaseAfter|Pagination::None=>&[],
 };
 let mut at=body;
 for key in path { at=at.get_mut(*key).with_context(||format!("missing response field {key}"))?; }
 at.as_array_mut().context("market response rows are not an array")
}
fn rows(body: &Value, pagination: Pagination) -> Result<&Vec<Value>> {
 let path: &[&str] = match pagination {
  Pagination::BybitCursor=>&["result","list"], Pagination::OkxAfter=>&["data"],
  Pagination::CoinbaseAfter|Pagination::None=>&[],
 };
 let mut at=body;
 for key in path { at=at.get(*key).with_context(||format!("missing response field {key}"))?; }
 at.as_array().context("market response rows are not an array")
}
fn api_error(body: &Value) -> bool {
 if let Some(code)=body.get("retCode").and_then(Value::as_i64) { if code!=0 {return true;} }
 if let Some(code)=body.get("code") {
  if let Some(n)=code.as_i64() { if n!=0 {return true;} }
  if let Some(s)=code.as_str() { if !matches!(s,"0"|"00000"|"") {return true;} }
 }
 body.get("error").and_then(Value::as_array).is_some_and(|a|!a.is_empty())
}
fn next_url(base: &str, key: &str, value: &str) -> Result<Url> {
 let mut url=Url::parse(base)?;
 url.query_pairs_mut().append_pair(key,value);
 Ok(url)
}
async fn fetch_source(client: &Client, source: &Source) -> Result<(Value, usize, usize)> {
 let mut body: Option<Value>=None;
 let mut seen=HashSet::<String>::new();
 let mut cursor: Option<String>=None;
 let mut page_count=0usize;
 let mut total_rows=0usize;
 loop {
  page_count+=1;
  if page_count>100 {bail!("{} pagination exceeded 100 pages",source.id);}
  let url=match (source.pagination,cursor.as_deref()) {
   (Pagination::BybitCursor,Some(c))=>next_url(source.url,"cursor",c)?,
   (Pagination::OkxAfter,Some(c))=>next_url(source.url,"after",c)?,
   (Pagination::CoinbaseAfter,Some(c))=>next_url(source.url,"after",c)?,
   _=>Url::parse(source.url)?,
  };
  let response=client.get(url).send().await.with_context(||format!("{} request failed",source.id))?;
  if !response.status().is_success(){bail!("{} HTTP {}",source.id,response.status());}
  let cb_after=response.headers().get("CB-AFTER").and_then(|v|v.to_str().ok()).map(str::to_owned);
  let page:Value=response.json().await.with_context(||format!("{} invalid JSON",source.id))?;
  if api_error(&page){bail!("{} API returned an error payload",source.id);}
  let page_rows=rows(&page,source.pagination)?.clone();
  if page_rows.is_empty(){\n   if matches!(source.pagination,Pagination::OkxAfter) && cursor.is_some(){break;}\n   bail!("{} returned an empty page",source.id);\n  }
  let page_len=page_rows.len();
  for row in page_rows {
   let identity=match source.pagination {
    Pagination::BybitCursor=>row.get("symbol").and_then(Value::as_str),
    Pagination::OkxAfter=>row.get("instId").and_then(Value::as_str),
    Pagination::CoinbaseAfter=>row.get("id").and_then(Value::as_str),
    Pagination::None=>row.get("symbol").or_else(||row.get("url_symbol")).or_else(||row.get("id")).and_then(Value::as_str),
   }.unwrap_or("").to_owned();
   if !identity.is_empty() && !seen.insert(identity.clone()) { continue; }
   total_rows+=1;
   if body.is_none() {
    body=Some(match source.pagination {
     Pagination::BybitCursor=>json!({"retCode":0,"retMsg":"OK","result":{"category":"spot","list":[]}}),
     Pagination::OkxAfter=>json!({"code":"0","msg":"","data":[]}),
     Pagination::CoinbaseAfter|Pagination::None=>Value::Array(Vec::new()),
    });
   }
   match source.pagination {
    Pagination::BybitCursor=>rows_mut(body.as_mut().unwrap(),source.pagination)?.push(row),
    Pagination::OkxAfter=>rows_mut(body.as_mut().unwrap(),source.pagination)?.push(row),
    Pagination::CoinbaseAfter|Pagination::None=>body.as_mut().unwrap().as_array_mut().unwrap().push(row),
   }
  }
  cursor=match source.pagination {
   Pagination::BybitCursor=>page.get("result").and_then(|v|v.get("nextPageCursor")).and_then(Value::as_str).filter(|s|!s.is_empty()).map(str::to_owned),
   Pagination::OkxAfter if page_len>=100=>page_rows_last_id(&page),
   Pagination::CoinbaseAfter=>cb_after.filter(|s|!s.is_empty()),
   _=>None,
  };
  if cursor.is_none(){break;}
  if matches!(source.pagination,Pagination::OkxAfter) {
   // OKX's after cursor is the last instrument id in the current response.
   if page_len==0 {break;}
  }
 }
 let aggregate=body.context("no catalogue rows collected")?;
 let count=rows(&aggregate,source.pagination)?.len();
 if count==0 || count!=total_rows {bail!("{} failed row-count validation",source.id);}
 Ok((aggregate,count,page_count))
}
fn page_rows_last_id(page:&Value)->Option<String>{
 page.get("data")?.as_array()?.last()?.get("instId")?.as_str().map(str::to_owned)
}

#[tokio::main]
async fn main()->Result<()> {
 let root=PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_|".".into()));
 let cfg:Value=serde_json::from_slice(&fs::read(root.join("config/setup.json")).context("read config/setup.json")?)?;
 let selected:BTreeSet<String>=cfg["exchanges"].as_array().context("exchanges must be array")?
  .iter().filter_map(Value::as_str).map(venue_id).collect();
 if selected.is_empty(){bail!("no exchanges selected");}
 let dir=root.join("market_catalogues");fs::create_dir_all(&dir)?;
 let client=Client::builder().user_agent("arb14-market-catalogue/2.0").timeout(Duration::from_secs(45)).build()?;
 let mut failures=Vec::new();let mut successes=Vec::new();
 for source in SOURCES.iter().filter(|s|selected_source(s.id,&selected)) {
  match fetch_source(&client,source).await {
   Ok((body,count,pages))=>{
    let path=dir.join(source.file);let tmp=path.with_extension("json.tmp");
    fs::write(&tmp,serde_json::to_vec(&body)?)?;fs::rename(tmp,path)?;
    successes.push(json!({"exchange":source.id,"file":source.file,"markets":count,"pages":pages,
     "pagination_complete":true,"collected_at_utc":chrono::Utc::now().to_rfc3339()}));
    println!("CATALOGUE_OK exchange={} markets={} pages={}",source.id,count,pages);
   },
   Err(e)=>{failures.push(json!({"exchange":source.id,"error":e.to_string()}));eprintln!("CATALOGUE_FAIL exchange={} error={e:#}",source.id);}
  }
 }
 let missing:Vec<String>=selected.iter().filter(|id|!SOURCES.iter().any(|s|venue_id(s.id)==**id)).cloned().collect();
 let report=json!({"schema_version":2,"generated_at_utc":chrono::Utc::now().to_rfc3339(),
  "selected_exchanges":selected,"successful_downloads":successes,"failures":failures,"unsupported_selected_exchanges":missing});
 fs::write(dir.join("download_report.json"),serde_json::to_vec_pretty(&report)?)?;
 if !report["failures"].as_array().unwrap().is_empty() || !missing.is_empty() {
  bail!("catalogue collection incomplete; successful snapshots were saved, failed venues retain their last good snapshots. Do not run setup until every selected exchange is collected. See market_catalogues/download_report.json");
 }
 let status=Command::new("python3").arg(root.join("normalize_markets.py")).current_dir(&root).status()
  .context("run normalize_markets.py (Python 3 is required)")?;
 if !status.success(){bail!("market normalisation failed; do not start scanner");}
 let registry_status=Command::new("python3").arg(root.join("build_exchange_asset_registry.py")).current_dir(&root).status()
  .context("build exchange asset registry")?;
 if !registry_status.success(){bail!("exchange asset registry build failed; do not start scanner");}
 println!("All selected exchange catalogues collected and normalised. Review market_catalogues/download_report.json.");
 Ok(())
}
