use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Balance {
    pub total: Decimal,
    pub available: Decimal,
    pub reserved: Decimal,
    pub in_flight: Decimal,
    pub updated_at_ms: i64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Treasury { pub balances: BTreeMap<String, Balance> }
fn venue_id(v:&str)->String{match v.to_ascii_lowercase().as_str(){
 "btc markets"|"btcmarkets"=>"btcmarkets".into(),"gate.io"|"gateio"=>"gate".into(),
 "crypto.com"|"cryptocom"=>"cryptocom".into(),"coinbase exchange"|"coinbase"=>"coinbase".into(),x=>x.replace(' ',"").replace('.',"")
}}
fn key(venue:&str,asset:&str)->String{format!("{}|{}",venue_id(venue),asset)}

impl Treasury {
    pub fn available(&self, venue: &str, asset: &str) -> Decimal {
        self.balances.get(&key(venue,asset)).map(|b| b.available).unwrap_or(Decimal::ZERO)
    }
    pub fn can_fund(&self, venue: &str, asset: &str, amount: Decimal) -> bool {
        amount > Decimal::ZERO && self.available(venue, asset) >= amount
    }
    pub fn reserve(&mut self, venue: &str, asset: &str, amount: Decimal) -> Result<(), String> {
        if amount <= Decimal::ZERO { return Err("reservation must be positive".into()); }
        let b = self.balances.get_mut(&key(venue,asset)).ok_or("balance not found")?;
        if b.available < amount { return Err("insufficient available balance".into()); }
        b.available -= amount; b.reserved += amount; Ok(())
    }
    pub fn release(&mut self, venue: &str, asset: &str, amount: Decimal) -> Result<(), String> {
        let b = self.balances.get_mut(&key(venue,asset)).ok_or("balance not found")?;
        if amount <= Decimal::ZERO || b.reserved < amount { return Err("invalid reservation release".into()); }
        b.reserved -= amount; b.available += amount; Ok(())
    }
    pub fn apply_fill(&mut self, venue: &str, spent_asset: &str, spent: Decimal,
                     received_asset: &str, received: Decimal, now_ms: i64) -> Result<(), String> {
        if spent <= Decimal::ZERO || received < Decimal::ZERO { return Err("invalid fill amounts".into()); }
        let sb = self.balances.get_mut(&key(venue,spent_asset)).ok_or("spent balance not found")?;
        if sb.available < spent { return Err("fill exceeds available balance".into()); }
        sb.available -= spent; sb.total -= spent; sb.updated_at_ms = now_ms;
        let rb = self.balances.entry(key(venue,received_asset)).or_insert(Balance {
            total: Decimal::ZERO, available: Decimal::ZERO, reserved: Decimal::ZERO,
            in_flight: Decimal::ZERO, updated_at_ms: now_ms,
        });
        rb.total += received; rb.available += received; rb.updated_at_ms = now_ms; Ok(())
    }
}