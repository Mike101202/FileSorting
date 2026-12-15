use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ObservedFill {
    pub venue: String,
    pub account: String,
    pub trade_id: String,
    pub order_id: String,
    pub market: String,
    pub side: String,
    pub liquidity: String,
    pub quantity: Decimal,
    pub price: Decimal,
    pub actual_fee: Decimal,
    pub actual_fee_currency: String,
    pub expected_fee: Option<Decimal>,
    pub expected_fee_currency: Option<String>,
    #[serde(default)]
    pub expected_fee_confidence: Option<String>,
    #[serde(default)]
    pub expected_price: Option<Decimal>,
    pub received_at_ms: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeVariance {
    pub trade_id: String,
    pub venue: String,
    pub expected: Option<Decimal>,
    pub actual: Decimal,
    pub difference: Option<Decimal>,
    pub currency_match: bool,
    pub confidence: Option<String>,
    pub status: String,
}
#[derive(Default)]
pub struct FillLedger {
    seen: BTreeSet<(String, String, String)>,
}
impl FillLedger {
    pub fn ingest(&mut self, fill: &ObservedFill) -> Option<FeeVariance> {
        if !self.seen.insert((
            fill.venue.clone(),
            fill.account.clone(),
            fill.trade_id.clone(),
        )) {
            return None;
        }
        let trusted_expected = fill
            .expected_fee_confidence
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("verified"));
        let expected_fee = if trusted_expected {
            fill.expected_fee
        } else {
            None
        };
        let currency_match = if expected_fee.is_some() {
            fill.expected_fee_currency
                .as_deref()
                .map(|x| x.eq_ignore_ascii_case(&fill.actual_fee_currency))
                .unwrap_or(false)
        } else {
            false
        };
        let difference = expected_fee.map(|e| fill.actual_fee - e);
        let status = if expected_fee.is_none() {
            "no_trusted_expected_fee"
        } else if !currency_match {
            "fee_currency_mismatch"
        } else if difference == Some(Decimal::ZERO) {
            "matched"
        } else {
            "fee_variance"
        };
        Some(FeeVariance {
            trade_id: fill.trade_id.clone(),
            venue: fill.venue.clone(),
            expected: expected_fee,
            actual: fill.actual_fee,
            difference,
            currency_match,
            confidence: fill.expected_fee_confidence.clone(),
            status: status.into(),
        })
    }
    pub fn has_seen(&self, fill: &ObservedFill) -> bool {
        self.seen.contains(&(
            fill.venue.clone(),
            fill.account.clone(),
            fill.trade_id.clone(),
        ))
    }
    pub fn unique_fills(&self) -> usize {
        self.seen.len()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CostFeedbackEvent {
    pub venue: String,
    pub account: String,
    pub market: String,
    pub trade_id: String,
    pub status: String,
    pub expected_fee: Option<Decimal>,
    pub actual_fee: Decimal,
    pub fee_currency: String,
    pub variance_pct: Option<Decimal>,
    pub expected_price: Option<Decimal>,
    pub actual_price: Decimal,
    /// Positive values mean adverse execution relative to the pre-trade estimate.
    pub adverse_slippage_pct: Option<Decimal>,
    pub mean_adverse_slippage_pct: Option<Decimal>,
    pub mean_actual_fee_multiplier: Option<Decimal>,
    pub sample_count: u64,
    pub circuit_open: bool,
    pub reason: Option<String>,
    pub observed_at_ms: i64,
}

#[derive(Clone, Debug, Default)]
struct MarketFeeState {
    samples: u64,
    circuit_open: bool,
    last_observed_at_ms: i64,
    slippage_samples: u64,
    adverse_slippage_sum: Decimal,
    fee_ratio_samples: u64,
    fee_ratio_sum: Decimal,
}

#[derive(Clone, Debug)]
pub struct CostFeedbackEngine {
    states: std::collections::BTreeMap<(String, String, String), MarketFeeState>,
    pub max_relative_variance: Decimal,
    pub min_absolute_variance: Decimal,
    pub max_adverse_slippage_pct: Decimal,
}

impl Default for CostFeedbackEngine {
    fn default() -> Self {
        Self {
            states: std::collections::BTreeMap::new(),
            max_relative_variance: Decimal::new(10, 2),
            min_absolute_variance: Decimal::new(1, 8),
            max_adverse_slippage_pct: Decimal::new(5, 1),
        }
    }
}

impl CostFeedbackEngine {
    /// Record a fill-level fee observation. This deliberately does not rewrite
    /// the official fee schedule: a single fill is evidence, not a new tier.
    /// Currency mismatches and material unexplained variances latch a circuit
    /// breaker for that venue/account/market.
    pub fn observe(&mut self, fill: &ObservedFill, variance: &FeeVariance) -> CostFeedbackEvent {
        let key = (
            fill.venue.to_ascii_lowercase(),
            fill.account.to_ascii_lowercase(),
            fill.market.to_ascii_uppercase(),
        );
        let state = self.states.entry(key).or_default();
        state.samples += 1;

        let relative = match (variance.expected, variance.difference) {
            (Some(expected), Some(diff)) if expected > Decimal::ZERO => {
                Some((diff.abs() / expected).abs())
            }
            _ => None,
        };
        let material = variance
            .difference
            .is_some_and(|d| d.abs() >= self.min_absolute_variance)
            && relative.is_some_and(|r| r > self.max_relative_variance);
        let mismatch = !variance.currency_match && variance.expected.is_some();
        let adverse_slippage_pct =
            fill.expected_price
                .filter(|p| *p > Decimal::ZERO)
                .and_then(|expected| {
                    if fill.side.eq_ignore_ascii_case("buy") {
                        Some((fill.price / expected - Decimal::ONE) * Decimal::from(100))
                    } else if fill.side.eq_ignore_ascii_case("sell") {
                        Some((expected / fill.price - Decimal::ONE) * Decimal::from(100))
                    } else {
                        None
                    }
                });
        let slippage_fault =
            adverse_slippage_pct.is_some_and(|v| v > self.max_adverse_slippage_pct);

        let reason = if mismatch {
            Some("fee currency differs from the predicted currency".to_string())
        } else if material {
            Some("actual fee exceeds the configured relative variance tolerance".to_string())
        } else if slippage_fault {
            Some("adverse execution slippage exceeds the configured tolerance".to_string())
        } else if variance.expected.is_none() {
            Some(
                "no trustworthy expected fee was available; observation not calibrated".to_string(),
            )
        } else {
            None
        };
        state.last_observed_at_ms = state.last_observed_at_ms.max(fill.received_at_ms);
        if let Some(slippage) = adverse_slippage_pct.filter(|value| *value > Decimal::ZERO) {
            state.slippage_samples += 1;
            state.adverse_slippage_sum += slippage;
        }
        if let (Some(expected), Some(_)) = (variance.expected, variance.difference) {
            if expected > Decimal::ZERO && variance.currency_match {
                state.fee_ratio_samples += 1;
                state.fee_ratio_sum += fill.actual_fee / expected;
            }
        }
        let mean_adverse_slippage_pct = (state.slippage_samples > 0)
            .then(|| state.adverse_slippage_sum / Decimal::from(state.slippage_samples));
        let mean_actual_fee_multiplier = (state.fee_ratio_samples > 0)
            .then(|| state.fee_ratio_sum / Decimal::from(state.fee_ratio_samples));
        if mismatch || material || slippage_fault {
            state.circuit_open = true;
        }

        CostFeedbackEvent {
            venue: fill.venue.clone(),
            account: fill.account.clone(),
            market: fill.market.clone(),
            trade_id: fill.trade_id.clone(),
            status: (if state.circuit_open {
                "circuit_open"
            } else if fill.expected_fee.is_none() {
                "unpriced_observation"
            } else if relative.is_some() {
                "observed"
            } else {
                "insufficient_data"
            })
            .into(),
            expected_fee: variance.expected,
            actual_fee: fill.actual_fee,
            fee_currency: fill.actual_fee_currency.clone(),
            variance_pct: relative.map(|r| r * Decimal::from(100)),
            expected_price: fill.expected_price,
            actual_price: fill.price,
            adverse_slippage_pct,
            mean_adverse_slippage_pct,
            mean_actual_fee_multiplier,
            sample_count: state.samples,
            circuit_open: state.circuit_open,
            reason,
            observed_at_ms: fill.received_at_ms,
        }
    }

    pub fn reset(&mut self, event: &CircuitResetEvent) -> Result<bool, String> {
        if event.operator.trim().is_empty() || event.reason.trim().is_empty() {
            return Err("circuit reset requires operator and reason".into());
        }
        let key = (
            event.venue.to_ascii_lowercase(),
            event.account.to_ascii_lowercase(),
            event.market.to_ascii_uppercase(),
        );
        let Some(state) = self.states.get_mut(&key) else {
            return Ok(false);
        };
        if event.approved_at_ms < state.last_observed_at_ms {
            return Ok(false);
        }
        state.circuit_open = false;
        Ok(true)
    }

    pub fn is_venue_market_blocked(&self, venue: &str, market: &str) -> bool {
        let venue = venue.to_ascii_lowercase();
        let market = market.to_ascii_uppercase();
        self.states
            .iter()
            .any(|((v, _, m), state)| v == &venue && m == &market && state.circuit_open)
    }

    pub fn is_blocked(&self, venue: &str, account: &str, market: &str) -> bool {
        self.states
            .get(&(
                venue.to_ascii_lowercase(),
                account.to_ascii_lowercase(),
                market.to_ascii_uppercase(),
            ))
            .is_some_and(|state| state.circuit_open)
    }
}

#[cfg(test)]
mod cost_feedback_tests {
    use super::*;

    fn fill(
        expected: Option<&str>,
        actual: &str,
        expected_currency: Option<&str>,
        actual_currency: &str,
    ) -> ObservedFill {
        ObservedFill {
            venue: "bitstamp".into(),
            account: "primary".into(),
            trade_id: "trade-1".into(),
            order_id: "order-1".into(),
            market: "BTC/USDT".into(),
            side: "buy".into(),
            liquidity: "taker".into(),
            quantity: "1".parse().unwrap(),
            price: "100".parse().unwrap(),
            actual_fee: actual.parse().unwrap(),
            actual_fee_currency: actual_currency.into(),
            expected_fee: expected.map(|v| v.parse().unwrap()),
            expected_fee_currency: expected_currency.map(str::to_owned),
            expected_fee_confidence: Some("verified".into()),
            expected_price: Some("100".parse().unwrap()),
            received_at_ms: 1000,
        }
    }

    #[test]
    fn material_fee_variance_latches_market_circuit_breaker() {
        let mut engine = CostFeedbackEngine::default();
        let fill = fill(Some("0.1"), "0.2", Some("USDT"), "USDT");
        let variance = FeeLedgerForTest::variance(&fill);
        let event = engine.observe(&fill, &variance);
        assert!(event.circuit_open);
        assert!(engine.is_blocked("BITSTAMP", "PRIMARY", "btc/usdt"));
    }

    #[test]
    fn fee_currency_mismatch_latches_market_circuit_breaker() {
        let mut engine = CostFeedbackEngine::default();
        let fill = fill(Some("0.1"), "0.1", Some("USDT"), "BTC");
        let variance = FeeLedgerForTest::variance(&fill);
        assert!(engine.observe(&fill, &variance).circuit_open);
    }

    #[test]
    fn adverse_buy_slippage_is_positive() {
        let mut engine = CostFeedbackEngine::default();
        let mut fill = fill(Some("0.1"), "0.1", Some("USDT"), "USDT");
        fill.expected_price = Some("100".parse().unwrap());
        fill.price = "101".parse().unwrap();
        let variance = FeeLedgerForTest::variance(&fill);
        let event = engine.observe(&fill, &variance);
        assert_eq!(event.adverse_slippage_pct, Some(Decimal::ONE));
    }

    #[test]
    fn verified_fill_updates_empirical_cost_calibration() {
        let mut engine = CostFeedbackEngine::default();
        let mut fill = fill(Some("0.1"), "0.11", Some("USDT"), "USDT");
        fill.expected_price = Some("100".parse().unwrap());
        fill.price = "100.2".parse().unwrap();
        let variance = FeeLedgerForTest::variance(&fill);
        let event = engine.observe(&fill, &variance);
        assert_eq!(
            event.mean_actual_fee_multiplier,
            Some("1.1".parse().unwrap())
        );
        assert_eq!(
            event.mean_adverse_slippage_pct,
            Some("0.2".parse().unwrap())
        );
    }

    #[test]
    fn excessive_adverse_slippage_latches_circuit_breaker() {
        let mut engine = CostFeedbackEngine::default();
        let mut fill = fill(Some("0.1"), "0.1", Some("USDT"), "USDT");
        fill.price = "101".parse().unwrap();
        fill.expected_price = Some("100".parse().unwrap());
        let variance = FeeLedgerForTest::variance(&fill);
        assert!(engine.observe(&fill, &variance).circuit_open);
    }

    #[test]
    fn operator_reset_requires_reason_and_must_follow_last_fill() {
        let mut engine = CostFeedbackEngine::default();
        let fill = fill(Some("0.1"), "0.2", Some("USDT"), "USDT");
        let variance = FeeLedgerForTest::variance(&fill);
        engine.observe(&fill, &variance);
        let mut reset = CircuitResetEvent {
            venue: "bitstamp".into(),
            account: "primary".into(),
            market: "BTC/USDT".into(),
            operator: "operator".into(),
            reason: "fee tier verified".into(),
            approved_at_ms: 999,
        };
        assert!(!engine.reset(&reset).unwrap());
        reset.approved_at_ms = 1001;
        assert!(engine.reset(&reset).unwrap());
        assert!(!engine.is_blocked("bitstamp", "primary", "BTC/USDT"));
    }

    #[test]
    fn missing_expected_fee_is_recorded_but_does_not_trip_breaker() {
        let mut engine = CostFeedbackEngine::default();
        let fill = fill(None, "0.1", None, "USDT");
        let variance = FeeLedgerForTest::variance(&fill);
        let event = engine.observe(&fill, &variance);
        assert_eq!(event.status, "unpriced_observation");
        assert!(!event.circuit_open);
    }

    struct FeeLedgerForTest;
    impl FeeLedgerForTest {
        fn variance(fill: &ObservedFill) -> FeeVariance {
            let currency_match = fill
                .expected_fee_currency
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(&fill.actual_fee_currency));
            let difference = fill.expected_fee.map(|e| fill.actual_fee - e);
            FeeVariance {
                trade_id: fill.trade_id.clone(),
                venue: fill.venue.clone(),
                expected: fill.expected_fee,
                actual: fill.actual_fee,
                difference,
                currency_match,
                confidence: fill.expected_fee_confidence.clone(),
                status: "test".into(),
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CircuitResetEvent {
    pub venue: String,
    pub account: String,
    pub market: String,
    pub operator: String,
    pub reason: String,
    pub approved_at_ms: i64,
}
