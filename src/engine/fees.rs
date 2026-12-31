use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::Path};

fn unknown_confidence() -> String {
    "unknown".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeOverride {
    pub taker_rate: Option<Decimal>,
    pub maker_rate: Option<Decimal>,
    pub fee_currency: Option<String>,
    pub verified: bool,
    #[serde(default)]
    pub confidence: Option<String>,
    #[serde(default)]
    pub maker_confidence: Option<String>,
    pub effective_from_ms: Option<i64>,
    pub effective_to_ms: Option<i64>,
    #[serde(default)]
    pub third_token: Option<String>,
    #[serde(default)]
    pub third_token_per_quote: Option<Decimal>,
    #[serde(default)]
    pub fee_rounding_increment: Option<Decimal>,
    #[serde(default)]
    pub minimum_fee: Option<Decimal>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeRecord {
    pub taker_rate: Option<Decimal>,
    pub maker_rate: Option<Decimal>,
    pub verified: bool,
    #[serde(default = "unknown_confidence")]
    pub confidence: String,
    pub fee_currency: String,
    pub account_tier: Option<String>,
    pub source: Option<String>,
    pub effective_from_ms: Option<i64>,
    pub effective_to_ms: Option<i64>,
    pub version: Option<String>,
    #[serde(default)]
    pub fee_rounding_increment: Option<Decimal>,
    #[serde(default)]
    pub minimum_fee: Option<Decimal>,
    #[serde(default)]
    pub third_token: Option<String>,
    #[serde(default)]
    pub third_token_per_quote: Option<Decimal>,
    #[serde(default)]
    pub market_overrides: BTreeMap<String, FeeOverride>,
    #[serde(default)]
    pub volume_tiers: Vec<FeeVolumeTier>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeVolumeTier {
    /// Rolling 30-day traded quote volume required to qualify for this rate.
    pub min_30d_quote_volume: Decimal,
    pub taker_rate: Option<Decimal>,
    pub maker_rate: Option<Decimal>,
    pub verified: bool,
    #[serde(default)]
    pub confidence: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FeeRegistry {
    #[serde(default)]
    pub venues: BTreeMap<String, FeeRecord>,
    /// Account-specific schedules keyed by venue, then the user's local account label.
    /// Exact account schedules take precedence over venue defaults.
    #[serde(default)]
    pub accounts: BTreeMap<String, BTreeMap<String, FeeRecord>>,
}
#[derive(Clone, Debug)]
pub struct FeePolicy {
    pub rate: Decimal,
    pub fee_currency: String,
    pub rounding_increment: Option<Decimal>,
    pub minimum_fee: Option<Decimal>,
    pub third_token: Option<String>,
    pub third_token_per_quote: Option<Decimal>,
    pub available_fee_token: Option<Decimal>,
    pub confidence: String,
    pub verified: bool,
}
#[derive(Clone, Debug)]
pub struct FeeCharge {
    pub asset: String,
    pub amount: Decimal,
}

impl FeeRegistry {
    /// Venue names with a configured venue-wide or account-specific schedule.
    /// This reports configuration presence, not whether every market can be priced.
    fn has_taker_schedule(record: &FeeRecord) -> bool {
        record.taker_rate.is_some()
            || record.market_overrides.values().any(|row| row.taker_rate.is_some())
            || record.volume_tiers.iter().any(|tier| tier.taker_rate.is_some())
    }

    pub fn configured_venue_names(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        for (venue, record) in &self.venues {
            if Self::has_taker_schedule(record) { names.insert(venue.to_ascii_lowercase()); }
        }
        for (venue, accounts) in &self.accounts {
            if accounts.values().any(Self::has_taker_schedule) {
                names.insert(venue.to_ascii_lowercase());
            }
        }
        names.into_iter().collect()
    }

    /// Resolve the explicitly named "primary" account schedule, or the sole
    /// configured account when exactly one exists. If multiple non-primary
    /// accounts exist, do not guess which account's fees apply.
    pub fn resolve_taker_default_account(
        &self,
        venue: &str,
        market: &str,
        now_ms: i64,
        available_fee_token: Option<Decimal>,
    ) -> Option<FeePolicy> {
        let venue_key = venue.to_ascii_lowercase();
        let accounts = self.accounts.get(&venue_key);
        let account_record = accounts.and_then(|rows| {
            rows.get("primary").or_else(|| {
                if rows.len() == 1 { rows.values().next() } else { None }
            })
        });
        if let Some(record) = account_record {
            if let Some(policy) = self.resolve_taker_record(
                record, market, now_ms, available_fee_token, None, false,
            ) {
                return Some(policy);
            }
        }
        // An empty or incomplete account placeholder must not mask a verified
        // venue-wide published schedule.
        self.resolve_taker(venue, market, now_ms, available_fee_token)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let raw = fs::read_to_string(path.as_ref())
            .with_context(|| format!("read fee registry {}", path.as_ref().display()))?;
        let value: serde_json::Value = serde_json::from_str(&raw)?;
        let object = value
            .as_object()
            .context("fee registry must be an object")?;
        if object.contains_key("venues") || object.contains_key("accounts") {
            return Ok(serde_json::from_value(value)?);
        }
        let mut venues = BTreeMap::new();
        for (venue, v) in object {
            let rate = v
                .get("taker_rate")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse::<Decimal>().ok());
            venues.insert(
                venue.clone(),
                FeeRecord {
                    taker_rate: rate,
                    maker_rate: v
                        .get("maker_rate")
                        .and_then(|x| x.as_str())
                        .and_then(|s| s.parse().ok()),
                    verified: v.get("verified").and_then(|x| x.as_bool()).unwrap_or(false),
                    confidence: v
                        .get("confidence")
                        .and_then(|x| x.as_str())
                        .unwrap_or("unknown")
                        .into(),
                    fee_currency: v
                        .get("fee_currency")
                        .and_then(|x| x.as_str())
                        .unwrap_or("output")
                        .into(),
                    account_tier: v
                        .get("account_tier")
                        .and_then(|x| x.as_str())
                        .map(str::to_owned),
                    source: v.get("source").and_then(|x| x.as_str()).map(str::to_owned),
                    effective_from_ms: None,
                    effective_to_ms: None,
                    version: None,
                    fee_rounding_increment: None,
                    minimum_fee: None,
                    third_token: None,
                    third_token_per_quote: None,
                    market_overrides: BTreeMap::new(),
                    volume_tiers: Vec::new(),
                },
            );
        }
        Ok(Self { venues, accounts: BTreeMap::new() })
    }
    pub fn resolve_taker(
        &self,
        venue: &str,
        market: &str,
        now_ms: i64,
        available_fee_token: Option<Decimal>,
    ) -> Option<FeePolicy> {
        self.resolve_taker_internal(venue, market, now_ms, available_fee_token, None, false)
    }
    /// Research mode accepts explicitly estimated schedules so candidate
    /// opportunities remain visible. The returned policy carries confidence and
    /// can never pass the paper/live risk gate unless it is verified.
    pub fn resolve_taker_research(
        &self,
        venue: &str,
        market: &str,
        now_ms: i64,
        available_fee_token: Option<Decimal>,
    ) -> Option<FeePolicy> {
        self.resolve_taker_internal(venue, market, now_ms, available_fee_token, None, true)
    }
    /// Resolve the actual account schedule. If a venue has volume tiers, the
    /// caller must supply the account's rolling 30-day quote volume; guessing
    /// a tier would make the route's net return unreliable.
    pub fn resolve_taker_for_account(
        &self,
        venue: &str,
        account: &str,
        market: &str,
        now_ms: i64,
        available_fee_token: Option<Decimal>,
        rolling_30d_quote_volume: Option<Decimal>,
    ) -> Option<FeePolicy> {
        let venue_key = venue.to_ascii_lowercase();
        let account_key = account.to_ascii_lowercase();
        let record = self.accounts.get(&venue_key).and_then(|accounts| accounts.get(&account_key))
            .or_else(|| self.venues.get(&venue_key))?;
        self.resolve_taker_record(
            record, market, now_ms, available_fee_token,
            rolling_30d_quote_volume, false,
        )
    }

    pub fn resolve_taker_research_for_account(
        &self,
        venue: &str,
        account: &str,
        market: &str,
        now_ms: i64,
        available_fee_token: Option<Decimal>,
        rolling_30d_quote_volume: Option<Decimal>,
    ) -> Option<FeePolicy> {
        let venue_key = venue.to_ascii_lowercase();
        let account_key = account.to_ascii_lowercase();
        let record = self.accounts.get(&venue_key).and_then(|accounts| accounts.get(&account_key))
            .or_else(|| self.venues.get(&venue_key))?;
        self.resolve_taker_record(
            record, market, now_ms, available_fee_token,
            rolling_30d_quote_volume, true,
        )
    }

    fn resolve_taker_internal(
        &self,
        venue: &str,
        market: &str,
        now_ms: i64,
        available_fee_token: Option<Decimal>,
        rolling_30d_quote_volume: Option<Decimal>,
        allow_estimated: bool,
    ) -> Option<FeePolicy> {
        let r = self.venues.get(venue)?;
        self.resolve_taker_record(
            r, market, now_ms, available_fee_token,
            rolling_30d_quote_volume, allow_estimated,
        )
    }

    fn resolve_taker_record(
        &self,
        r: &FeeRecord,
        market: &str,
        now_ms: i64,
        available_fee_token: Option<Decimal>,
        rolling_30d_quote_volume: Option<Decimal>,
        allow_estimated: bool,
    ) -> Option<FeePolicy> {
        let (mut rate, currency, mut confidence, from, to) =
            if let Some(o) = r.market_overrides.get(market) {
                let confidence = if o.taker_rate.is_some() {
                    if o.verified {
                        "verified".to_string()
                    } else {
                        o.confidence.clone().unwrap_or_else(|| "unknown".into())
                    }
                } else if r.verified {
                    "verified".to_string()
                } else {
                    r.confidence.clone()
                };
                (
                    o.taker_rate.or(r.taker_rate),
                    o.fee_currency.clone().unwrap_or_else(|| r.fee_currency.clone()),
                    confidence,
                    o.effective_from_ms.or(r.effective_from_ms),
                    o.effective_to_ms.or(r.effective_to_ms),
                )
            } else {
                let confidence = if r.verified {
                    "verified".to_string()
                } else {
                    r.confidence.clone()
                };
                (
                    r.taker_rate,
                    r.fee_currency.clone(),
                    confidence,
                    r.effective_from_ms,
                    r.effective_to_ms,
                )
            };
        let has_market_rate = r.market_overrides.get(market).and_then(|o| o.taker_rate).is_some();
        if !has_market_rate && !r.volume_tiers.is_empty() {
            let volume = rolling_30d_quote_volume.filter(|v| *v >= Decimal::ZERO)?;
            let tier = r.volume_tiers.iter()
                .filter(|tier| tier.min_30d_quote_volume <= volume)
                .max_by_key(|tier| tier.min_30d_quote_volume)?;
            if let Some(tier_rate) = tier.taker_rate {
                rate = Some(tier_rate);
                confidence = if tier.verified {
                    "verified".to_string()
                } else {
                    tier.confidence.clone().unwrap_or_else(|| "unknown".into())
                };
            }
        }
        let rate = rate?;
        let verified = confidence == "verified";
        if (!verified && !(allow_estimated && confidence == "estimated"))
            || rate < Decimal::ZERO
            || rate >= Decimal::ONE
        {
            return None;
        }
        if from.is_some_and(|t| now_ms < t) || to.is_some_and(|t| now_ms > t) {
            return None;
        }
        let market_override = r.market_overrides.get(market);
        let third_token = market_override.and_then(|o| o.third_token.clone())
            .or_else(|| {
                if currency.to_ascii_lowercase().starts_with("third:") {
                    currency.get(6..).map(str::to_owned)
                } else {
                    None
                }
            }).or_else(|| r.third_token.clone());
        let third_token_per_quote = market_override.and_then(|o| o.third_token_per_quote)
            .or(r.third_token_per_quote);
        if currency.to_ascii_lowercase().starts_with("third")
            && (third_token.is_none()
                || third_token_per_quote.is_none_or(|ratio| ratio <= Decimal::ZERO))
        {
            return None;
        }
        Some(FeePolicy {
            rate,
            fee_currency: currency,
            rounding_increment: market_override.and_then(|o| o.fee_rounding_increment)
                .or(r.fee_rounding_increment),
            minimum_fee: market_override.and_then(|o| o.minimum_fee).or(r.minimum_fee),
            third_token,
            third_token_per_quote,
            available_fee_token,
            confidence,
            verified,
        })
    }
    /// Maker schedules are used for post-trade reconciliation only. The
    /// opportunity engine remains taker-only until passive fill probability is modelled.
    pub fn resolve_maker_research(
        &self,
        venue: &str,
        market: &str,
        now_ms: i64,
    ) -> Option<FeePolicy> {
        let r = self.venues.get(venue)?;
        if !r.volume_tiers.is_empty() {
            return None;
        }
        let o = r.market_overrides.get(market);
        let rate = o.and_then(|x| x.maker_rate).or(r.maker_rate)?;
        let confidence = if let Some(o) = o.filter(|x| x.maker_rate.is_some()) {
            if o.verified {
                "verified".to_string()
            } else {
                o.maker_confidence
                    .clone()
                    .or_else(|| o.confidence.clone())
                    .unwrap_or_else(|| "unknown".into())
            }
        } else if r.verified {
            "verified".to_string()
        } else {
            r.confidence.clone()
        };
        let verified = confidence == "verified";
        if (!verified && confidence != "estimated") || rate <= -Decimal::ONE || rate >= Decimal::ONE
        {
            return None;
        }
        let from = o.and_then(|x| x.effective_from_ms).or(r.effective_from_ms);
        let to = o.and_then(|x| x.effective_to_ms).or(r.effective_to_ms);
        if from.is_some_and(|t| now_ms < t) || to.is_some_and(|t| now_ms > t) {
            return None;
        }
        let currency = o
            .and_then(|x| x.fee_currency.clone())
            .unwrap_or_else(|| r.fee_currency.clone());
        let third_token = o.and_then(|x| x.third_token.clone())
            .or_else(|| {
                if currency.to_ascii_lowercase().starts_with("third:") {
                    currency.get(6..).map(str::to_owned)
                } else {
                    None
                }
            }).or_else(|| r.third_token.clone());
        let third_token_per_quote = o.and_then(|x| x.third_token_per_quote)
            .or(r.third_token_per_quote);
        if currency.to_ascii_lowercase().starts_with("third")
            && (third_token.is_none()
                || third_token_per_quote.is_none_or(|ratio| ratio <= Decimal::ZERO))
        {
            return None;
        }
        Some(FeePolicy {
            rate,
            fee_currency: currency,
            rounding_increment: o.and_then(|x| x.fee_rounding_increment)
                .or(r.fee_rounding_increment),
            minimum_fee: o.and_then(|x| x.minimum_fee).or(r.minimum_fee),
            third_token,
            third_token_per_quote,
            available_fee_token: None,
            confidence,
            verified,
        })
    }
    /// Resolve an account's maker schedule for reconciliation. Maker rates are
    /// never used to predict executable opportunities; when volume tiers exist,
    /// the rolling 30-day volume is mandatory just as it is for taker fees.
    pub fn resolve_maker_research_for_account(
        &self,
        venue: &str,
        account: &str,
        market: &str,
        now_ms: i64,
        rolling_30d_quote_volume: Option<Decimal>,
    ) -> Option<FeePolicy> {
        let venue_key = venue.to_ascii_lowercase();
        let account_key = account.to_ascii_lowercase();
        let r = self.accounts.get(&venue_key).and_then(|accounts| accounts.get(&account_key))
            .or_else(|| self.venues.get(&venue_key))?;
        let o = r.market_overrides.get(market);
        let mut rate = o.and_then(|x| x.maker_rate).or(r.maker_rate);
        let mut confidence = if let Some(o) = o.filter(|x| x.maker_rate.is_some()) {
            if o.verified {
                "verified".to_string()
            } else {
                o.maker_confidence.clone().or_else(|| o.confidence.clone())
                    .unwrap_or_else(|| "unknown".into())
            }
        } else if r.verified {
            "verified".to_string()
        } else {
            r.confidence.clone()
        };
        if o.and_then(|x| x.maker_rate).is_none() && !r.volume_tiers.is_empty() {
            let volume = rolling_30d_quote_volume.filter(|v| *v >= Decimal::ZERO)?;
            let tier = r.volume_tiers.iter()
                .filter(|tier| tier.min_30d_quote_volume <= volume)
                .max_by_key(|tier| tier.min_30d_quote_volume)?;
            if let Some(tier_rate) = tier.maker_rate {
                rate = Some(tier_rate);
                confidence = if tier.verified {
                    "verified".to_string()
                } else {
                    tier.confidence.clone().unwrap_or_else(|| "unknown".into())
                };
            }
        }
        let rate = rate?;
        let verified = confidence == "verified";
        if (!verified && confidence != "estimated") || rate <= -Decimal::ONE || rate >= Decimal::ONE {
            return None;
        }
        let from = o.and_then(|x| x.effective_from_ms).or(r.effective_from_ms);
        let to = o.and_then(|x| x.effective_to_ms).or(r.effective_to_ms);
        if from.is_some_and(|t| now_ms < t) || to.is_some_and(|t| now_ms > t) {
            return None;
        }
        let currency = o.and_then(|x| x.fee_currency.clone()).unwrap_or_else(|| r.fee_currency.clone());
        let third_token = o.and_then(|x| x.third_token.clone())
            .or_else(|| r.third_token.clone()).or_else(|| {
                if currency.to_ascii_lowercase().starts_with("third:") {
                    currency.get(6..).map(str::to_owned)
                } else { None }
            });
        let third_token_per_quote = o.and_then(|x| x.third_token_per_quote)
            .or(r.third_token_per_quote);
        if currency.to_ascii_lowercase().starts_with("third")
            && (third_token.is_none()
                || third_token_per_quote.is_none_or(|ratio| ratio <= Decimal::ZERO)) {
            return None;
        }
        Some(FeePolicy {
            rate, fee_currency: currency,
            rounding_increment: o.and_then(|x| x.fee_rounding_increment).or(r.fee_rounding_increment),
            minimum_fee: o.and_then(|x| x.minimum_fee).or(r.minimum_fee), third_token,
            third_token_per_quote, available_fee_token: None,
            confidence, verified,
        })
    }

    /// Compatibility for the original top-of-book prototype. The first full simulator
    /// only accepts output-asset fees; other fee currencies must use resolve_taker.
    pub fn verified_taker(&self, venue: &str, now_ms: i64) -> Option<Decimal> {
        let f = self.venues.get(venue)?;
        if f.fee_currency != "output" || !f.verified {
            return None;
        }
        if f.effective_from_ms.is_some_and(|t| now_ms < t)
            || f.effective_to_ms.is_some_and(|t| now_ms > t)
        {
            return None;
        }
        let r = f.taker_rate?;
        if r < Decimal::ZERO || r >= Decimal::ONE {
            return None;
        }
        Some(r)
    }
}
fn round_fee(value: Decimal, increment: Option<Decimal>) -> Decimal {
    match increment {
        Some(i) if i > Decimal::ZERO => (value / i).ceil() * i,
        _ => value,
    }
}
pub fn calculate_taker_fee(
    policy: &FeePolicy,
    base: &str,
    quote: &str,
    side: &str,
    qty: Decimal,
    price: Decimal,
) -> Result<FeeCharge, String> {
    if policy.rate < Decimal::ZERO || policy.rate >= Decimal::ONE {
        return Err("invalid fee rate".into());
    }
    if qty <= Decimal::ZERO || price <= Decimal::ZERO {
        return Err("trade quantity and price must be positive".into());
    }
    if !side.eq_ignore_ascii_case("buy") && !side.eq_ignore_ascii_case("sell") {
        return Err("trade side must be buy or sell".into());
    }
    let is_buy = side.eq_ignore_ascii_case("buy");
    let notional = qty * price;
    let (asset, basis) = match policy.fee_currency.to_ascii_lowercase().as_str() {
        "base" => (base.to_string(), qty),
        "quote" => (quote.to_string(), notional),
        "input" | "spent" => {
            if is_buy {
                (quote.to_string(), notional)
            } else {
                (base.to_string(), qty)
            }
        }
        "output" | "received" => {
            if is_buy {
                (base.to_string(), qty)
            } else {
                (quote.to_string(), notional)
            }
        }
        "third" | "third_token" => {
            let token = policy
                .third_token
                .clone()
                .ok_or("third-token fee has no token identifier")?;
            let ratio = policy
                .third_token_per_quote
                .filter(|ratio| *ratio > Decimal::ZERO)
                .ok_or("third-token fee has no positive quote conversion rate")?;
            let fee = round_fee(notional * policy.rate * ratio, policy.rounding_increment)
                .max(policy.minimum_fee.unwrap_or(Decimal::ZERO));
            ensure_fee_token_balance(policy, &token, fee)?;
            return Ok(FeeCharge {
                asset: token,
                amount: fee,
            });
        }
        other if other.starts_with("third:") => {
            let token = policy
                .third_token
                .clone()
                .or_else(|| policy.fee_currency.get(6..).map(str::to_owned))
                .ok_or("third-token fee has no token identifier")?;
            let ratio = policy
                .third_token_per_quote
                .filter(|ratio| *ratio > Decimal::ZERO)
                .ok_or("third-token fee has no positive quote conversion rate")?;
            let fee = round_fee(notional * policy.rate * ratio, policy.rounding_increment)
                .max(policy.minimum_fee.unwrap_or(Decimal::ZERO));
            ensure_fee_token_balance(policy, &token, fee)?;
            return Ok(FeeCharge {
                asset: token,
                amount: fee,
            });
        }
        _ => return Err(format!("unsupported fee currency {}", policy.fee_currency)),
    };
    let fee = round_fee(basis * policy.rate, policy.rounding_increment)
        .max(policy.minimum_fee.unwrap_or(Decimal::ZERO));
    Ok(FeeCharge { asset, amount: fee })
}

fn ensure_fee_token_balance(
    policy: &FeePolicy,
    token: &str,
    required: Decimal,
) -> Result<(), String> {
    let available = policy.available_fee_token
        .ok_or_else(|| format!("available balance for fee token {token} is unknown"))?;
    if available < required {
        return Err(format!(
            "insufficient fee token {token}: need {required}, available {available}"
        ));
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn d(value: &str) -> Decimal { value.parse().unwrap() }

    fn record(rate: &str) -> FeeRecord {
        FeeRecord {
            taker_rate: Some(d(rate)),
            maker_rate: None,
            verified: true,
            confidence: "verified".into(),
            fee_currency: "quote".into(),
            account_tier: None,
            source: Some("test fixture".into()),
            effective_from_ms: None,
            effective_to_ms: None,
            version: None,
            fee_rounding_increment: None,
            minimum_fee: None,
            third_token: None,
            third_token_per_quote: None,
            market_overrides: BTreeMap::new(),
            volume_tiers: Vec::new(),
        }
    }

    #[test]
    fn account_schedule_takes_precedence_over_venue_default() {
        let registry = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), record("0.002"))]),
            accounts: BTreeMap::from([(
                "venue".into(),
                BTreeMap::from([("primary".into(), record("0.001"))]),
            )]),
        };
        let policy = registry.resolve_taker_for_account(
            "venue", "primary", "BTC/USDT", 100, None, None
        ).unwrap();
        assert_eq!(policy.rate, d("0.001"));
        let fallback = registry.resolve_taker_for_account(
            "venue", "secondary", "BTC/USDT", 100, None, None
        ).unwrap();
        assert_eq!(fallback.rate, d("0.002"));
    }

    #[test]
    fn empty_primary_account_schedule_falls_back_to_verified_venue_schedule() {
        let mut primary = record("0.001");
        primary.taker_rate = None;
        let registry = FeeRegistry {
            venues: BTreeMap::from([("bitstamp".into(), record("0.004"))]),
            accounts: BTreeMap::from([(
                "bitstamp".into(),
                BTreeMap::from([("primary".into(), primary)]),
            )]),
        };
        let policy = registry.resolve_taker_default_account(
            "bitstamp", "BTCUSD", 100, None
        ).expect("venue-wide published schedule must be used when primary is empty");
        assert_eq!(policy.rate, d("0.004"));
    }

    #[test]
    fn volume_tier_uses_highest_qualifying_30_day_threshold() {
        let mut venue = record("0.002");
        venue.volume_tiers = vec![
            FeeVolumeTier {
                min_30d_quote_volume: d("0"),
                taker_rate: Some(d("0.002")),
                maker_rate: None,
                verified: true,
                confidence: Some("verified".into()),
            },
            FeeVolumeTier {
                min_30d_quote_volume: d("100000"),
                taker_rate: Some(d("0.001")),
                maker_rate: None,
                verified: true,
                confidence: Some("verified".into()),
            },
        ];
        let registry = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), venue)]),
            accounts: BTreeMap::new(),
        };
        assert_eq!(
            registry.resolve_taker_for_account(
                "venue", "primary", "BTC/USDT", 100, None, Some(d("150000"))
            ).unwrap().rate,
            d("0.001")
        );
        assert_eq!(
            registry.resolve_taker_for_account(
                "venue", "primary", "BTC/USDT", 100, None, Some(d("50000"))
            ).unwrap().rate,
            d("0.002")
        );
        assert!(registry.resolve_taker_for_account(
            "venue", "primary", "BTC/USDT", 100, None, None
        ).is_none());
    }

    #[test]
    fn volume_tier_can_supply_rate_without_a_venue_base_rate() {
        let mut venue = record("0.002");
        venue.taker_rate = None;
        venue.volume_tiers = vec![FeeVolumeTier {
            min_30d_quote_volume: Decimal::ZERO,
            taker_rate: Some(d("0.0015")),
            maker_rate: None,
            verified: true,
            confidence: Some("verified".into()),
        }];
        let registry = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), venue)]),
            accounts: BTreeMap::new(),
        };
        assert_eq!(
            registry.resolve_taker_for_account(
                "venue", "primary", "BTC/USDT", 100, None, Some(d("100"))
            ).unwrap().rate,
            d("0.0015")
        );
    }

    #[test]
    fn market_override_rate_is_more_specific_than_volume_tier() {
        let mut venue = record("0.002");
        venue.volume_tiers = vec![FeeVolumeTier {
            min_30d_quote_volume: Decimal::ZERO,
            taker_rate: Some(d("0.001")),
            maker_rate: None,
            verified: true,
            confidence: Some("verified".into()),
        }];
        venue.market_overrides.insert("BTC/USDT".into(), FeeOverride {
            taker_rate: Some(d("0.003")),
            maker_rate: None,
            fee_currency: None,
            verified: true,
            confidence: None,
            maker_confidence: None,
            effective_from_ms: None,
            effective_to_ms: None,
            third_token: None,
            third_token_per_quote: None,
            fee_rounding_increment: None,
            minimum_fee: None,
        });
        let registry = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), venue)]),
            accounts: BTreeMap::new(),
        };
        assert_eq!(
            registry.resolve_taker_for_account(
                "venue", "primary", "BTC/USDT", 100, None, Some(d("200000"))
            ).unwrap().rate,
            d("0.003")
        );
    }

    #[test]
    fn market_override_can_define_its_own_third_token_conversion_and_rounding() {
        let mut venue = record("0.001");
        venue.third_token = Some("BNB".into());
        venue.third_token_per_quote = Some(d("0.01"));
        venue.market_overrides.insert("BTC/USDT".into(), FeeOverride {
            taker_rate: Some(d("0.002")),
            maker_rate: None,
            fee_currency: Some("third:KCS".into()),
            verified: true,
            confidence: None,
            maker_confidence: None,
            effective_from_ms: None,
            effective_to_ms: None,
            third_token: None,
            third_token_per_quote: Some(d("0.001")),
            fee_rounding_increment: Some(d("0.0001")),
            minimum_fee: Some(d("0.0003")),
        });
        let registry = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), venue)]),
            accounts: BTreeMap::new(),
        };
        let policy = registry.resolve_taker_for_account(
            "venue", "primary", "BTC/USDT", 100, Some(d("1")), None,
        ).unwrap();
        assert_eq!(policy.third_token.as_deref(), Some("KCS"));
        assert_eq!(policy.third_token_per_quote, Some(d("0.001")));
        assert_eq!(policy.rounding_increment, Some(d("0.0001")));
        assert_eq!(policy.minimum_fee, Some(d("0.0003")));
        let charge = calculate_taker_fee(
            &policy, "BTC", "USDT", "buy", d("1"), d("100"),
        ).unwrap();
        assert_eq!(charge.asset, "KCS");
        assert_eq!(charge.amount, d("0.0003"));
    }

    #[test]
    fn market_maker_override_is_more_specific_than_volume_tier() {
        let mut venue = record("0.002");
        venue.maker_rate = Some(d("0.0015"));
        venue.volume_tiers = vec![FeeVolumeTier {
            min_30d_quote_volume: Decimal::ZERO,
            taker_rate: Some(d("0.001")),
            maker_rate: Some(d("0.0005")),
            verified: true,
            confidence: Some("verified".into()),
        }];
        venue.market_overrides.insert("BTC/USDT".into(), FeeOverride {
            taker_rate: None,
            maker_rate: Some(d("0.0025")),
            fee_currency: None,
            verified: true,
            confidence: None,
            maker_confidence: Some("verified".into()),
            effective_from_ms: None,
            effective_to_ms: None,
            third_token: None,
            third_token_per_quote: None,
            fee_rounding_increment: None,
            minimum_fee: None,
        });
        let registry = FeeRegistry {
            venues: BTreeMap::from([("venue".into(), venue)]),
            accounts: BTreeMap::new(),
        };
        let policy = registry.resolve_maker_research_for_account(
            "venue", "primary", "BTC/USDT", 100, Some(d("200000")),
        ).unwrap();
        assert_eq!(policy.rate, d("0.0025"));
    }

    #[test]
    fn third_token_fee_requires_known_sufficient_balance() {
        let policy = FeePolicy {
            rate: d("0.001"),
            fee_currency: "third:BNB".into(),
            rounding_increment: None,
            minimum_fee: None,
            third_token: Some("BNB".into()),
            third_token_per_quote: Some(d("0.01")),
            available_fee_token: None,
            confidence: "verified".into(),
            verified: true,
        };
        assert!(calculate_taker_fee(&policy, "BTC", "USDT", "buy", d("1"), d("100")).is_err());
        let funded = FeePolicy { available_fee_token: Some(d("0.0015")), ..policy.clone() };
        assert!(calculate_taker_fee(&funded, "BTC", "USDT", "buy", d("1"), d("100")).is_ok());
        let underfunded = FeePolicy { available_fee_token: Some(d("0.0001")), ..policy };
        assert!(calculate_taker_fee(&underfunded, "BTC", "USDT", "buy", d("1"), d("100")).is_err());
        let invalid_ratio = FeePolicy {
            third_token_per_quote: Some(Decimal::ZERO),
            available_fee_token: Some(d("1")),
            ..underfunded
        };
        assert!(calculate_taker_fee(
            &invalid_ratio, "BTC", "USDT", "buy", d("1"), d("100")
        ).is_err());
    }

    #[test]
    fn trade_side_is_case_insensitive_and_invalid_inputs_are_rejected() {
        let policy = FeePolicy {
            rate: d("0.01"),
            fee_currency: "input".into(),
            rounding_increment: None,
            minimum_fee: None,
            third_token: None,
            third_token_per_quote: None,
            available_fee_token: None,
            confidence: "verified".into(),
            verified: true,
        };
        assert_eq!(
            calculate_taker_fee(&policy, "BTC", "USDT", "BUY", d("2"), d("100")).unwrap().asset,
            "USDT"
        );
        let output_policy = FeePolicy { fee_currency: "output".into(), ..policy.clone() };
        assert_eq!(
            calculate_taker_fee(&output_policy, "BTC", "USDT", "BUY", d("2"), d("100")).unwrap().asset,
            "BTC"
        );
        assert_eq!(
            calculate_taker_fee(&output_policy, "BTC", "USDT", "SELL", d("2"), d("100")).unwrap().asset,
            "USDT"
        );
        assert!(calculate_taker_fee(&policy, "BTC", "USDT", "buy", d("0"), d("100")).is_err());
        assert!(calculate_taker_fee(&policy, "BTC", "USDT", "hold", d("1"), d("100")).is_err());
    }

    #[test]
    fn account_only_fee_schedules_are_discoverable_and_resolved() {
        let path = std::env::temp_dir().join(format!(
            "arb-fees-account-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::write(&path, r#"{
            "accounts": {
                "coinbase": {
                    "primary": {
                        "taker_rate": "0.006",
                        "maker_rate": "0.004",
                        "verified": true,
                        "confidence": "verified",
                        "fee_currency": "output",
                        "account_tier": "standard",
                        "source": "account fee schedule",
                        "effective_from_ms": null,
                        "effective_to_ms": null,
                        "version": null
                    }
                }
            }
        }"#).unwrap();
        let registry = FeeRegistry::load(&path).unwrap();
        assert_eq!(registry.configured_venue_names(), vec!["coinbase".to_string()]);
        let policy = registry.resolve_taker_default_account("coinbase", "ETH-BTC", 1_000, None)
            .expect("primary account taker fee should resolve without a venue-wide record");
        assert_eq!(policy.rate, d("0.006"));
        assert!(policy.verified);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_venue_map_is_loaded_instead_of_becoming_an_empty_registry() {
        let path = std::env::temp_dir().join(format!(
            "arb-fees-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::write(&path, r#"{"venue":{"taker_rate":"0.001","verified":true,"fee_currency":"quote"}}"#).unwrap();
        let registry = FeeRegistry::load(&path).unwrap();
        assert!(registry.venues.contains_key("venue"));
        assert_eq!(registry.venues["venue"].taker_rate, Some(d("0.001")));
        fs::remove_file(path).unwrap();
    }
}
