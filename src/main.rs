use anyhow::{anyhow, Result};
use chrono::Utc;
use futures::future::join_all;
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use std::{env, fs::OpenOptions, io::Write, time::Instant};

#[derive(Clone)]
struct Job {
    exchange: &'static str,
    coin: &'static str,
    quote: &'static str,
    url: String,
    parser: &'static str,
}
#[derive(Serialize, Clone)]
struct Level {
    price: String,
    qty: String,
}
#[derive(Serialize)]
struct Record {
    exchange: String,
    coin: String,
    quote: String,
    requested_at: String,
    received_at: String,
    elapsed_ms: u128,
    ok: bool,
    bid: Option<Level>,
    ask: Option<Level>,
    bids: Vec<Level>,
    asks: Vec<Level>,
    error: Option<String>,
    raw: Value,
}
fn pair(c: &str, q: &str, style: &str) -> String {
    match style {
        "dash" => format!("{c}-{q}"),
        "under" => format!("{c}_{q}"),
        "slash" => format!("{c}/{q}"),
        _ => format!("{c}{q}"),
    }
}
fn jobs() -> Vec<Job> {
    let coins = ["BTC", "ETH", "SOL", "XRP", "DOGE", "ADA", "LTC"];
    let mut v = Vec::new();
    for c in coins {
        // Original venues and their quote conventions from the earlier sweep.
        for (e, q, p, parser) in [
            ("Binance", "USDT", "plain", "binance"),
            ("Bybit", "USDT", "plain", "bybit"),
            ("Bitstamp", "USD", "plain", "bitstamp"),
            ("CoinJar", "AUD", "plain", "coinjar"),
            ("Bitget", "USDT", "plain", "bitget"),
            ("Coinbase", "USD", "dash", "coinbase"),
            ("OKX", "USDT", "dash", "okx"),
            ("Kraken", "USD", "plain", "kraken"),
            // New venues
            ("MEXC", "USDT", "plain", "mexc"),
            ("Gate.io", "USDT", "under", "gate"),
            ("KuCoin", "USDT", "dash", "kucoin"),
            ("Crypto.com", "USDT", "under", "cryptocom"),
            ("BTC Markets", "AUD", "plain", "btcmarkets"),
            ("Independent Reserve", "USD", "plain", "independent"),
        ] {
            let s = pair(c, q, p);
            let url=match parser {
    "binance"=>format!("https://api.binance.com/api/v3/depth?symbol={s}&limit=100"),
    "bybit"=>format!("https://api.bybit.com/v5/market/orderbook?category=spot&symbol={s}&limit=100"),
    "bitstamp"=>format!("https://www.bitstamp.net/api/v2/order_book/{}/?group=1",format!("{}{}",c.to_lowercase(),q.to_lowercase())),
    "coinjar"=>format!("https://data.exchange.coinjar.com/products/{s}/book"),
    "bitget"=>format!("https://api.bitget.com/api/v2/spot/market/orderbook?symbol={s}&type=step0&limit=100"),
    "coinbase"=>format!("https://api.coinbase.com/api/v3/brokerage/market/product_book?product_id={s}&limit=100"),
    "okx"=>format!("https://www.okx.com/api/v5/market/books?instId={s}&sz=100"),
    "kraken"=>{let base=if c=="BTC"{"XBT"}else{c};format!("https://api.kraken.com/0/public/Depth?pair={base}{q}&count=100")},
    "mexc"=>format!("https://api.mexc.com/api/v3/depth?symbol={s}&limit=100"),
    "gate"=>format!("https://api.gateio.ws/api/v4/spot/order_book?currency_pair={s}&limit=100"),
    "kucoin"=>format!("https://api.kucoin.com/api/v1/market/orderbook/level2_100?symbol={s}"),
    "cryptocom"=>format!("https://api.crypto.com/exchange/v1/public/get-book?instrument_name={s}&depth=50"),
    "btcmarkets"=>format!("https://api.btcmarkets.net/v3/markets/{c}-{q}/orderbook?level=1"),
    "independent" => {
        let primary = if c == "BTC" {
            "xbt".to_string()
        } else {
            c.to_lowercase()
        };
        format!(
            "https://api.independentreserve.com/Public/GetOrderBook?primaryCurrencyCode={}&secondaryCurrencyCode={}",
            primary,
            q.to_lowercase()
        )
    }
    _ => unreachable!(),
   };
            v.push(Job {
                exchange: e,
                coin: c,
                quote: q,
                url,
                parser,
            });
        }
    }
    v
}
fn arr<'a>(v: &'a Value, paths: &[&str]) -> Option<&'a Vec<Value>> {
    for p in paths {
        let mut x = v;
        let mut found = true;
        for k in p.split('.') {
            x = if let Ok(i) = k.parse::<usize>() {
                x.get(i)
            } else {
                x.get(k)
            }
            .unwrap_or(&Value::Null);
            if x.is_null() {
                found = false;
                break;
            }
        }
        if found {
            if let Some(a) = x.as_array() {
                return Some(a);
            }
        }
    }
    None
}
fn level(a: &Value) -> Option<Level> {
    let x = a.as_array()?;
    if x.len() < 2 {
        return None;
    }
    Some(Level {
        price: x[0]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| x[0].to_string()),
        qty: x[1]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| x[1].to_string()),
    })
}
fn scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}
fn object_level(a: &Value, price: &str, qty: &str) -> Option<Level> {
    Some(Level {
        price: scalar_string(a.get(price)?)?,
        qty: scalar_string(a.get(qty)?)?,
    })
}
fn parse(raw: &Value, parser: &str) -> Result<(Vec<Level>, Vec<Level>)> {
    let (bp, ap) = match parser {
        "binance" | "mexc" | "gate" | "bitstamp" | "coinjar" | "btcmarkets" => {
            (&["bids"][..], &["asks"][..])
        }
        "kucoin" => (&["data.bids"][..], &["data.asks"][..]),
        "bybit" => (&["result.b"][..], &["result.a"][..]),
        "bitget" => (&["data.bids"][..], &["data.asks"][..]),
        "coinbase" => (&["pricebook.bids"][..], &["pricebook.asks"][..]),
        "okx" => (&["data.0.bids"][..], &["data.0.asks"][..]),
        "kraken" => (&["result"][..], &["result"][..]),
        "cryptocom" => (&["result.data.0.bids"][..], &["result.data.0.asks"][..]),
        _ => (&["BuyOrders"][..], &["SellOrders"][..]),
    };
    let (ba, aa) = if parser == "kraken" {
        let r = raw
            .get("result")
            .and_then(Value::as_object)
            .ok_or(anyhow!("missing Kraken result"))?;
        let (_, v) = r.iter().next().ok_or(anyhow!("empty Kraken result"))?;
        (
            v.get("bids").and_then(Value::as_array),
            v.get("asks").and_then(Value::as_array),
        )
    } else {
        (arr(raw, bp), arr(raw, ap))
    };
    let bids = ba.ok_or(anyhow!("bid array not found"))?;
    let asks = aa.ok_or(anyhow!("ask array not found"))?;
    let mut b = Vec::new();
    let mut a = Vec::new();
    for x in bids {
        let l = match parser {
            "independent" => object_level(x, "Price", "Volume"),
            "coinbase" => object_level(x, "price", "size"),
            _ => level(x),
        };
        if let Some(l) = l {
            b.push(l)
        }
    }
    for x in asks {
        let l = match parser {
            "independent" => object_level(x, "Price", "Volume"),
            "coinbase" => object_level(x, "price", "size"),
            _ => level(x),
        };
        if let Some(l) = l {
            a.push(l)
        }
    }
    if b.is_empty() || a.is_empty() {
        return Err(anyhow!("empty or unsupported book format"));
    }
    Ok((b, a))
}
async fn fetch(client: &Client, j: Job) -> Record {
    let requested = Utc::now().to_rfc3339();
    let t = Instant::now();

    let response = client.get(&j.url).send().await;
    let send_ms = t.elapsed().as_millis();

    let body_start = Instant::now();

    let (ok, raw, error) = match response {
        Ok(r) => {
            let status = r.status();
            match r.json::<Value>().await {
                Ok(v) => (
                    status.is_success(),
                    v,
                    if status.is_success() {
                        None
                    } else {
                        Some(format!("HTTP {status}"))
                    },
                ),
                Err(e) => (false, Value::Null, Some(format!("JSON: {e}"))),
            }
        }
        Err(e) => (false, Value::Null, Some(format!("request: {e}"))),
    };

    let body_ms = body_start.elapsed().as_millis();

    if j.exchange == "Bitstamp" {
        println!(
            "BITSTAMP TIMING {}: headers={}ms body={}ms total={}ms",
            j.coin,
            send_ms,
            body_ms,
            t.elapsed().as_millis()
        );
    }

    let parsed = if ok {
        parse(&raw, j.parser)
    } else {
        Err(anyhow!(error.clone().unwrap_or_default()))
    };

    let (bids, asks, err) = match parsed {
        Ok((b, a)) => (b, a, None),
        Err(e) => (vec![], vec![], Some(e.to_string())),
    };

    let bid = bids.first().cloned();
    let ask = asks.first().cloned();

    Record {
        exchange: j.exchange.into(),
        coin: j.coin.into(),
        quote: j.quote.into(),
        requested_at: requested,
        received_at: Utc::now().to_rfc3339(),
        elapsed_ms: t.elapsed().as_millis(),
        ok: err.is_none(),
        bid,
        ask,
        bids,
        asks,
        error: err,
        raw,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    let rounds = args
        .get(1)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1);
    let client = Client::builder()
        .user_agent("arb14-exchange-sweep/0.1")
        .timeout(std::time::Duration::from_secs(12))
        .build()?;
    for round in 0..rounds {
        let start = Utc::now();
        let all = join_all(jobs().into_iter().map(|j| fetch(&client, j))).await;
        let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let path = format!("orderbooks_{stamp}.jsonl");
        let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
        let mut valid = 0;
        for r in &all {
            if r.ok {
                valid += 1;
            }
            writeln!(f, "{}", serde_json::to_string(r)?)?;
        }
        println!(
            "Round {}: {}/{} valid books; started {}; received {}; saved {}",
            round + 1,
            valid,
            all.len(),
            start.to_rfc3339(),
            Utc::now().to_rfc3339(),
            path
        );
        for r in all.iter().filter(|r| r.ok) {
            println!(
                "{:18} {:5}/{:4} bid={} ask={} {}ms",
                r.exchange,
                r.coin,
                r.quote,
                r.bid.as_ref().map(|x| x.price.as_str()).unwrap_or("?"),
                r.ask.as_ref().map(|x| x.price.as_str()).unwrap_or("?"),
                r.elapsed_ms
            );
        }
        // Simple top-of-book cross-venue candidates, only within identical quote currencies.
        let opp_path = format!("opportunities_{stamp}.csv");
        let mut of = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&opp_path)?;
        writeln!(
            of,
            "coin,quote,buy_exchange,sell_exchange,buy_ask,sell_bid,gross_spread_pct"
        )?;
        for coin in ["BTC", "ETH", "SOL", "XRP", "DOGE", "ADA", "LTC"] {
            let rows: Vec<&Record> = all
                .iter()
                .filter(|r| r.ok && r.coin == coin && r.bid.is_some() && r.ask.is_some())
                .collect();
            for buy in &rows {
                for sell in &rows {
                    if buy.exchange == sell.exchange || buy.quote != sell.quote {
                        continue;
                    }
                    let ask = buy
                        .ask
                        .as_ref()
                        .unwrap()
                        .price
                        .parse::<f64>()
                        .unwrap_or(0.0);
                    let bid = sell
                        .bid
                        .as_ref()
                        .unwrap()
                        .price
                        .parse::<f64>()
                        .unwrap_or(0.0);
                    if ask > 0.0 && bid > ask {
                        let spread = (bid / ask - 1.0) * 100.0;
                        writeln!(
                            of,
                            "{},{},{},{},{},{},{:.8}",
                            coin, buy.quote, buy.exchange, sell.exchange, ask, bid, spread
                        )?;
                    }
                }
            }
        }
        println!(
            "Gross top-of-book candidates saved to {} (same quote currency only; before fees)",
            opp_path
        );
    }
    Ok(())
}
