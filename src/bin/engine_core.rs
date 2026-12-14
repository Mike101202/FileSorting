use std::{collections::BTreeMap, fs::File, io::{BufRead, BufReader}, str::FromStr};
use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde_json::Value;
use arb14_exchange_sweep::engine::{cross_exchange_opportunities, planned_venues, Book, BookHealth, FeeRate, Level, VenueFee};

fn main() -> Result<()> {
    let path = std::env::args().nth(1).unwrap_or_else(|| "normalized_market_data/live_books.jsonl".into());
    let now_ms = chrono::Utc::now().timestamp_millis();
    let file = File::open(&path).with_context(|| format!("open book stream {path}"))?;
    let mut books = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() { continue; }
        let v: Value = serde_json::from_str(&line)?;
        let dec = |x: &Value| -> Result<Decimal> { Ok(Decimal::from_str(x.as_str().unwrap_or(&x.to_string()))?) };
        let market = &v["market"];
        let levels = |side: &str| -> Result<Vec<Level>> {
            v[side].as_array().unwrap_or(&Vec::new()).iter().map(|l| Ok(Level { price: dec(&l["price"] )?, amount: dec(&l["amount"])? })).collect()
        };
        books.push(Book {
            market: serde_json::from_value(market.clone())?,
            bids: levels("bids")?, asks: levels("asks")?,
            received_at_ms: v["received_at_ms"].as_i64().unwrap_or(0),
            sequence: v["sequence"].as_u64(),
            health: serde_json::from_value(v.get("health").cloned().unwrap_or(Value::String("online".into())))?,
        });
    }
    let mut fees = BTreeMap::new();
    for venue in planned_venues() {
        // No venue is silently assigned a zero fee. Populate verified account fees in fee_registry.json.
        if let Ok(text) = std::fs::read_to_string("fee_registry.json") {
            let value: Value = serde_json::from_str(&text)?;
            if let Some(v) = value.get(venue.id) {
                let rate = v["taker_rate"].as_str().and_then(|s| Decimal::from_str(s).ok());
                if let Some(rate) = rate {
                    fees.insert(venue.id.to_string(), VenueFee { maker: None, taker: Some(FeeRate { rate, verified: v["verified"].as_bool().unwrap_or(false) }) });
                }
            }
        }
    }
    let opportunities = cross_exchange_opportunities(&books, &fees, 2_000, now_ms, Decimal::ZERO);
    println!("ARBITRAGE ENGINE CORE");
    println!("Planned venues: {}", planned_venues().len());
    println!("Books loaded: {}", books.len());
    println!("Verified fee schedules: {}", fees.values().filter(|f| f.verified_taker().is_some()).count());
    println!("Net opportunities: {}", opportunities.len());
    for o in opportunities.iter().take(50) {
        println!("{:>9}%  buy {:?} sell {:?}  {}", o.net_return_pct, o.venue_buy, o.venue_sell, o.legs.iter().map(|l| l.symbol.as_str()).collect::<Vec<_>>().join(" -> "));
    }
    Ok(())
}
