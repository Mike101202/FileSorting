use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeRecord {
    pub taker_rate: Option<Decimal>,
    pub maker_rate: Option<Decimal>,
    pub verified: bool,
    pub fee_currency: String,
    pub account_tier: Option<String>,
    pub source: Option<String>,
    pub effective_from_ms: Option<i64>,
    pub effective_to_ms: Option<i64>,
    pub version: Option<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FeeRegistry { pub venues: BTreeMap<String, FeeRecord> }
impl FeeRegistry {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let raw=fs::read_to_string(path.as_ref()).with_context(||format!("read fee registry {}",path.as_ref().display()))?;
        if let Ok(v)=serde_json::from_str::<FeeRegistry>(&raw) { return Ok(v); }
        // Backward-compatible with the early { "venue": { "taker_rate": "...", "verified": true } } file.
        let value: serde_json::Value=serde_json::from_str(&raw)?;
        let mut venues=BTreeMap::new();
        let object=value.as_object().context("fee registry must be an object")?;
        for (venue,v) in object {
            let rate=v.get("taker_rate").and_then(|x|x.as_str()).and_then(|s|s.parse::<Decimal>().ok());
            venues.insert(venue.clone(),FeeRecord {
                taker_rate:rate,
                maker_rate:v.get("maker_rate").and_then(|x|x.as_str()).and_then(|s|s.parse().ok()),
                verified:v.get("verified").and_then(|x|x.as_bool()).unwrap_or(false),
                fee_currency:v.get("fee_currency").and_then(|x|x.as_str()).unwrap_or("output").into(),
                account_tier:v.get("account_tier").and_then(|x|x.as_str()).map(str::to_owned),
                source:v.get("source").and_then(|x|x.as_str()).map(str::to_owned),
                effective_from_ms:None,effective_to_ms:None,version:None,
            });
        }
        Ok(Self{venues})
    }
    pub fn verified_taker(&self, venue:&str, now_ms:i64)->Option<Decimal>{
        let f=self.venues.get(venue)?;
        if !f.verified || f.fee_currency!="output" { return None; }
        if f.effective_from_ms.is_some_and(|t|now_ms<t) || f.effective_to_ms.is_some_and(|t|now_ms>t) { return None; }
        let r=f.taker_rate?;
        if r<Decimal::ZERO || r>=Decimal::ONE { return None; }
        Some(r)
    }
}
