use anyhow::{bail, Context, Result};
use reqwest::Client;
use serde_json::Value;
use std::{collections::BTreeSet, env, fs, path::PathBuf, process::Command, time::Duration};

struct Source { id: &'static str, file: &'static str, url: &'static str }
const SOURCES: &[Source] = &[
 Source{id:"binance",file:"binance.json",url:"https://api.binance.com/api/v3/exchangeInfo"},
 Source{id:"bybit",file:"bybit_no_limit.json",url:"https://api.bybit.com/v5/market/instruments-info?category=spot&limit=1000"},
 Source{id:"bitstamp",file:"bitstamp.json",url:"https://www.bitstamp.net/api/v2/trading-pairs-info/"},
 Source{id:"coinjar",file:"coinjar.json",url:"https://api.exchange.coinjar.com/products"},
 Source{id:"bitget",file:"bitget.json",url:"https://api.bitget.com/api/v2/spot/public/symbols"},
 Source{id:"coinbase",file:"coinbase_complete.json",url:"https://api.exchange.coinbase.com/products"},
 Source{id:"okx",file:"okx.json",url:"https://www.okx.com/api/v5/public/instruments?instType=SPOT"},
 Source{id:"kraken",file:"kraken.json",url:"https://api.kraken.com/0/public/AssetPairs"},
 Source{id:"mexc",file:"mexc.json",url:"https://api.mexc.com/api/v3/exchangeInfo"},
 Source{id:"gate",file:"gateio.json",url:"https://api.gateio.ws/api/v4/spot/currency_pairs"},
 Source{id:"kucoin",file:"kucoin.json",url:"https://api.kucoin.com/api/v2/symbols"},
 Source{id:"cryptocom",file:"cryptocom.json",url:"https://api.crypto.com/exchange/v1/public/get-instruments"},
 Source{id:"btcmarkets",file:"btc_markets.json",url:"https://api.btcmarkets.net/v3/markets"},
];
#[tokio::main]
async fn main()->Result<()> {
 let root=PathBuf::from(env::var("ARB_DATA_DIR").unwrap_or_else(|_|".".into()));
 let cfg:Value=serde_json::from_slice(&fs::read(root.join("config/setup.json")).context("read config/setup.json")?)?;
 let selected:BTreeSet<String>=cfg["exchanges"].as_array().context("exchanges must be array")?
  .iter().filter_map(Value::as_str).map(|s|s.to_ascii_lowercase().replace('.',"").replace(' ',"")).collect();
 if selected.is_empty(){bail!("no exchanges selected");}
 let dir=root.join("market_catalogues");fs::create_dir_all(&dir)?;
 let client=Client::builder().user_agent("arb14-market-catalogue/1.0").timeout(Duration::from_secs(30)).build()?;
 let mut failures=Vec::new();let mut successes=0usize;
 for source in SOURCES.iter().filter(|s|selected.contains(s.id)|| (s.id=="gate"&&selected.contains("gateio"))||(s.id=="cryptocom"&&selected.contains("cryptocom"))||(s.id=="btcmarkets"&&selected.contains("btcmarkets"))) {
  match client.get(source.url).send().await {
   Ok(resp) if resp.status().is_success()=>match resp.json::<Value>().await {
    Ok(body)=>{
     // Reject API-level errors and empty responses; never replace a good snapshot with an error payload.
     let empty=body.as_array().map(|a|a.is_empty()).unwrap_or(false);
     let api_error=body.get("code").and_then(Value::as_str).map(|s|s!="0"&&s!="00000").unwrap_or(false)
      || body.get("error").and_then(Value::as_array).map(|a|!a.is_empty()).unwrap_or(false);
     if empty||api_error {failures.push(format!("{}: API returned empty/error payload",source.id));continue;}
     let path=dir.join(source.file);let tmp=path.with_extension("json.tmp");
     fs::write(&tmp,serde_json::to_vec(&body)?)?;fs::rename(tmp,path)?;
     println!("CATALOGUE_OK exchange={} file={}",source.id,source.file);successes+=1;
    },Err(e)=>failures.push(format!("{}: invalid JSON: {e}",source.id))
   },
   Ok(resp)=>failures.push(format!("{}: HTTP {}",source.id,resp.status())),
   Err(e)=>failures.push(format!("{}: request failed: {e}",source.id)),
  }
 }
 if successes==0 {bail!("no exchange catalogue downloaded; existing snapshots retained. {}",failures.join("; "));}
 // Normalise all available selected snapshots. The normaliser records missing exchanges as errors.
 let status=Command::new("python3").arg(root.join("normalize_markets.py")).current_dir(&root).status()
  .context("run normalize_markets.py (Python 3 is required)")?;
 if !status.success(){bail!("market normalisation failed; do not start scanner");}
 let registry_status=Command::new("python3").arg(root.join("build_exchange_asset_registry.py")).current_dir(&root).status()
  .context("build exchange asset registry")?;
 if !registry_status.success(){bail!("exchange asset registry build failed; do not start scanner");}
 let report=serde_json::json!({"generated_at_utc":chrono::Utc::now().to_rfc3339(),"successful_downloads":successes,"failures":failures,"selected_exchanges":selected});
 fs::write(root.join("market_catalogues/download_report.json"),serde_json::to_vec_pretty(&report)?)?;
 println!("Downloaded {successes} exchange catalogues. Review market_catalogues/download_report.json before proceeding.");
 Ok(())
}
