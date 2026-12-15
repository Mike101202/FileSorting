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
pub struct Treasury {
    pub balances: BTreeMap<String, Balance>,
}
fn venue_id(v: &str) -> String {
    match v.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        x => x.replace(' ', "").replace('.', ""),
    }
}
fn key(venue: &str, asset: &str) -> String {
    format!("{}|{}", venue_id(venue), asset)
}

impl Treasury {
    pub fn available(&self, venue: &str, asset: &str) -> Decimal {
        self.balances
            .get(&key(venue, asset))
            .map(|b| b.available)
            .unwrap_or(Decimal::ZERO)
    }
    pub fn can_fund(&self, venue: &str, asset: &str, amount: Decimal) -> bool {
        amount > Decimal::ZERO && self.available(venue, asset) >= amount
    }
    pub fn reserve(&mut self, venue: &str, asset: &str, amount: Decimal) -> Result<(), String> {
        if amount <= Decimal::ZERO {
            return Err("reservation must be positive".into());
        }
        let b = self
            .balances
            .get_mut(&key(venue, asset))
            .ok_or("balance not found")?;
        if b.available < amount {
            return Err("insufficient available balance".into());
        }
        b.available -= amount;
        b.reserved += amount;
        Ok(())
    }
    pub fn release(&mut self, venue: &str, asset: &str, amount: Decimal) -> Result<(), String> {
        let b = self
            .balances
            .get_mut(&key(venue, asset))
            .ok_or("balance not found")?;
        if amount <= Decimal::ZERO || b.reserved < amount {
            return Err("invalid reservation release".into());
        }
        b.reserved -= amount;
        b.available += amount;
        Ok(())
    }
    pub fn apply_fill(
        &mut self,
        venue: &str,
        spent_asset: &str,
        spent: Decimal,
        received_asset: &str,
        received: Decimal,
        now_ms: i64,
    ) -> Result<(), String> {
        if spent <= Decimal::ZERO || received < Decimal::ZERO {
            return Err("invalid fill amounts".into());
        }
        let sb = self
            .balances
            .get_mut(&key(venue, spent_asset))
            .ok_or("spent balance not found")?;
        if sb.available < spent {
            return Err("fill exceeds available balance".into());
        }
        sb.available -= spent;
        sb.total -= spent;
        sb.updated_at_ms = now_ms;
        let rb = self
            .balances
            .entry(key(venue, received_asset))
            .or_insert(Balance {
                total: Decimal::ZERO,
                available: Decimal::ZERO,
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: now_ms,
            });
        rb.total += received;
        rb.available += received;
        rb.updated_at_ms = now_ms;
        Ok(())
    }
}

impl Treasury {
    /// Apply one exchange-reported fill to the working ledger, including a
    /// commission charged in base, quote, or a third asset. The operation is
    /// atomic: on any insufficient-balance error the original treasury is intact.
    pub fn apply_observed_trade_fill(
        &mut self,
        venue: &str,
        side: &str,
        base_asset: &str,
        quote_asset: &str,
        quantity: Decimal,
        price: Decimal,
        fee_amount: Decimal,
        fee_asset: &str,
        now_ms: i64,
    ) -> Result<(), String> {
        if quantity <= Decimal::ZERO || price <= Decimal::ZERO || fee_amount < Decimal::ZERO {
            return Err("invalid observed fill quantity, price, or fee".into());
        }
        let mut next = self.clone();
        let quote = quantity * price;
        let (debit_asset, debit, credit_asset, mut credit) =
            match side.to_ascii_lowercase().as_str() {
                "buy" => (quote_asset, quote, base_asset, quantity),
                "sell" => (base_asset, quantity, quote_asset, quote),
                _ => return Err(format!("unsupported trade side: {side}")),
            };
        let fee_key = key(venue, fee_asset);
        if fee_amount > Decimal::ZERO {
            if fee_asset.eq_ignore_ascii_case(credit_asset) {
                credit -= fee_amount;
                if credit < Decimal::ZERO {
                    return Err("fee exceeds received amount".into());
                }
            } else if fee_asset.eq_ignore_ascii_case(debit_asset) {
                // Fee is charged from the same balance as the trade input.
                let total_debit = debit + fee_amount;
                let b = next
                    .balances
                    .get_mut(&key(venue, debit_asset))
                    .ok_or("spent balance not found")?;
                if b.available < total_debit {
                    return Err("fill plus commission exceeds available balance".into());
                }
                b.available -= total_debit;
                b.total -= total_debit;
                b.updated_at_ms = now_ms;
            } else {
                let b = next
                    .balances
                    .get_mut(&fee_key)
                    .ok_or("third-asset fee balance not found")?;
                if b.available < fee_amount {
                    return Err("insufficient third-asset fee balance".into());
                }
                b.available -= fee_amount;
                b.total -= fee_amount;
                b.updated_at_ms = now_ms;
            }
        }
        if fee_amount == Decimal::ZERO || !fee_asset.eq_ignore_ascii_case(debit_asset) {
            let b = next
                .balances
                .get_mut(&key(venue, debit_asset))
                .ok_or("spent balance not found")?;
            if b.available < debit {
                return Err("fill exceeds available balance".into());
            }
            b.available -= debit;
            b.total -= debit;
            b.updated_at_ms = now_ms;
        }
        if credit > Decimal::ZERO {
            let b = next
                .balances
                .entry(key(venue, credit_asset))
                .or_insert(Balance {
                    total: Decimal::ZERO,
                    available: Decimal::ZERO,
                    reserved: Decimal::ZERO,
                    in_flight: Decimal::ZERO,
                    updated_at_ms: now_ms,
                });
            b.total += credit;
            b.available += credit;
            b.updated_at_ms = now_ms;
        }
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod observed_fill_tests {
    use super::*;
    fn d(v: &str) -> Decimal {
        v.parse().unwrap()
    }
    fn treasury() -> Treasury {
        let mut t = Treasury::default();
        for (asset, amount) in [("USDT", "1000"), ("BTC", "2"), ("BNB", "1")] {
            t.balances.insert(
                key("bitstamp", asset),
                Balance {
                    total: d(amount),
                    available: d(amount),
                    reserved: Decimal::ZERO,
                    in_flight: Decimal::ZERO,
                    updated_at_ms: 0,
                },
            );
        }
        t
    }
    #[test]
    fn buy_fee_in_quote_is_debited_with_input() {
        let mut t = treasury();
        t.apply_observed_trade_fill(
            "bitstamp",
            "buy",
            "BTC",
            "USDT",
            d("1"),
            d("100"),
            d("1"),
            "USDT",
            1,
        )
        .unwrap();
        assert_eq!(t.available("bitstamp", "USDT"), d("899"));
        assert_eq!(t.available("bitstamp", "BTC"), d("3"));
    }
    #[test]
    fn buy_fee_in_base_reduces_received_amount() {
        let mut t = treasury();
        t.apply_observed_trade_fill(
            "bitstamp",
            "buy",
            "BTC",
            "USDT",
            d("1"),
            d("100"),
            d("0.01"),
            "BTC",
            1,
        )
        .unwrap();
        assert_eq!(t.available("bitstamp", "USDT"), d("900"));
        assert_eq!(t.available("bitstamp", "BTC"), d("2.99"));
    }
    #[test]
    fn third_asset_fee_is_debited_separately() {
        let mut t = treasury();
        t.apply_observed_trade_fill(
            "bitstamp",
            "buy",
            "BTC",
            "USDT",
            d("1"),
            d("100"),
            d("0.1"),
            "BNB",
            1,
        )
        .unwrap();
        assert_eq!(t.available("bitstamp", "USDT"), d("900"));
        assert_eq!(t.available("bitstamp", "BTC"), d("3"));
        assert_eq!(t.available("bitstamp", "BNB"), d("0.9"));
    }
    #[test]
    fn insufficient_fee_balance_leaves_all_balances_unchanged() {
        let mut t = treasury();
        let before = t.clone();
        assert!(t
            .apply_observed_trade_fill(
                "bitstamp",
                "buy",
                "BTC",
                "USDT",
                d("1"),
                d("100"),
                d("2"),
                "BNB",
                1
            )
            .is_err());
        assert_eq!(
            t.available("bitstamp", "USDT"),
            before.available("bitstamp", "USDT")
        );
        assert_eq!(
            t.available("bitstamp", "BTC"),
            before.available("bitstamp", "BTC")
        );
    }
}

/// Account-scoped cumulative inventory movements. This is intentionally a
/// delta ledger: it must be combined with a timestamped account balance
/// snapshot before it can be used as spendable inventory.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InventoryDeltaLedger {
    pub deltas: BTreeMap<String, Decimal>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InventoryMovement {
    pub venue: String,
    pub account: String,
    pub trade_id: String,
    pub market: String,
    pub side: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub base_delta: Decimal,
    pub quote_delta: Decimal,
    pub fee_asset: String,
    pub fee_delta: Decimal,
    pub observed_at_ms: i64,
}
impl InventoryDeltaLedger {
    pub fn apply_fill(
        &mut self,
        venue: &str,
        account: &str,
        trade_id: &str,
        market: &str,
        side: &str,
        base_asset: &str,
        quote_asset: &str,
        quantity: Decimal,
        price: Decimal,
        fee_amount: Decimal,
        fee_asset: &str,
        observed_at_ms: i64,
    ) -> Result<InventoryMovement, String> {
        if account.trim().is_empty()
            || trade_id.trim().is_empty()
            || quantity <= Decimal::ZERO
            || price <= Decimal::ZERO
            || fee_amount < Decimal::ZERO
        {
            return Err("invalid or incomplete account-scoped fill".into());
        }
        let quote = quantity * price;
        let (mut base_delta, mut quote_delta) = match side.to_ascii_lowercase().as_str() {
            "buy" => (quantity, -quote),
            "sell" => (-quantity, quote),
            _ => return Err(format!("unsupported trade side: {side}")),
        };
        let mut fee_delta = -fee_amount;
        if fee_amount > Decimal::ZERO && fee_asset.eq_ignore_ascii_case(base_asset) {
            base_delta -= fee_amount;
            fee_delta = Decimal::ZERO;
        } else if fee_amount > Decimal::ZERO && fee_asset.eq_ignore_ascii_case(quote_asset) {
            quote_delta -= fee_amount;
            fee_delta = Decimal::ZERO;
        }
        let mut next = self.deltas.clone();
        let add = |map: &mut BTreeMap<String, Decimal>, asset: &str, delta: Decimal| {
            *map.entry(format!(
                "{}|{}|{}",
                venue_id(venue),
                account.to_ascii_lowercase(),
                asset.to_ascii_uppercase()
            ))
            .or_insert(Decimal::ZERO) += delta;
        };
        add(&mut next, base_asset, base_delta);
        add(&mut next, quote_asset, quote_delta);
        if fee_delta != Decimal::ZERO {
            add(&mut next, fee_asset, fee_delta);
        }
        self.deltas = next;
        Ok(InventoryMovement {
            venue: venue.into(),
            account: account.into(),
            trade_id: trade_id.into(),
            market: market.into(),
            side: side.into(),
            base_asset: base_asset.into(),
            quote_asset: quote_asset.into(),
            base_delta,
            quote_delta,
            fee_asset: fee_asset.into(),
            fee_delta,
            observed_at_ms,
        })
    }
}

#[cfg(test)]
mod inventory_delta_tests {
    use super::*;
    fn d(v: &str) -> Decimal {
        v.parse().unwrap()
    }
    #[test]
    fn inventory_delta_accounts_for_fee_currency_without_mixing_accounts() {
        let mut ledger = InventoryDeltaLedger::default();
        let movement = ledger
            .apply_fill(
                "Bitstamp",
                "account-a",
                "trade-1",
                "BTC/USDT",
                "buy",
                "BTC",
                "USDT",
                d("2"),
                d("100"),
                d("0.5"),
                "BNB",
                123,
            )
            .unwrap();
        assert_eq!(movement.base_delta, d("2"));
        assert_eq!(movement.quote_delta, d("-200"));
        assert_eq!(movement.fee_delta, d("-0.5"));
        assert_eq!(ledger.deltas.get("bitstamp|account-a|BTC"), Some(&d("2")));
        assert_eq!(
            ledger.deltas.get("bitstamp|account-a|BNB"),
            Some(&d("-0.5"))
        );
        assert_eq!(ledger.deltas.get("bitstamp|account-b|BTC"), None);
    }
    #[test]
    fn quote_fee_is_deducted_from_trade_proceeds() {
        let mut ledger = InventoryDeltaLedger::default();
        let movement = ledger
            .apply_fill(
                "bitstamp",
                "account-a",
                "trade-2",
                "BTC/USDT",
                "sell",
                "BTC",
                "USDT",
                d("1"),
                d("100"),
                d("1"),
                "USDT",
                123,
            )
            .unwrap();
        assert_eq!(movement.base_delta, d("-1"));
        assert_eq!(movement.quote_delta, d("99"));
        assert_eq!(movement.fee_delta, Decimal::ZERO);
    }
}

/// A timestamped, account-scoped exchange balance baseline. Fill movements
/// observed at or before captured_at_ms are already reflected in this snapshot
/// and must not be applied again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountBalanceBaseline {
    pub venue: String,
    pub account: String,
    pub captured_at_ms: i64,
    pub balances: BTreeMap<String, Balance>,
}

/// Rebuild the venue-level scanner treasury from account baselines plus fills
/// strictly newer than each account's baseline. Multiple accounts on one venue
/// are summed only after each account has been reconciled independently.
pub fn reconcile_account_inventory(
    baselines: &[AccountBalanceBaseline],
    movements: &[InventoryMovement],
    now_ms: i64,
    max_age_ms: i64,
) -> Result<Treasury, String> {
    if baselines.is_empty() {
        return Err("no account balance baselines; inventory is not fundable".into());
    }
    if max_age_ms <= 0 {
        return Err("max_age_ms must be positive".into());
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut account_balances: BTreeMap<(String, String), BTreeMap<String, Balance>> =
        BTreeMap::new();
    let mut baseline_times = BTreeMap::new();
    for baseline in baselines {
        let venue = venue_id(&baseline.venue);
        let account = baseline.account.trim().to_ascii_lowercase();
        if account.is_empty() {
            return Err("baseline account identifier is empty".into());
        }
        if baseline.captured_at_ms <= 0
            || now_ms.saturating_sub(baseline.captured_at_ms) > max_age_ms
            || baseline.captured_at_ms > now_ms
        {
            return Err(format!(
                "stale or future inventory baseline for {venue}/{account}"
            ));
        }
        if !seen.insert((venue.clone(), account.clone())) {
            return Err(format!(
                "duplicate inventory baseline for {venue}/{account}"
            ));
        }
        for (asset, balance) in &baseline.balances {
            if asset.trim().is_empty()
                || balance.total < Decimal::ZERO
                || balance.available < Decimal::ZERO
                || balance.reserved < Decimal::ZERO
                || balance.in_flight < Decimal::ZERO
                || balance.available + balance.reserved + balance.in_flight > balance.total
            {
                return Err(format!(
                    "invalid baseline balance for {venue}/{account}/{asset}"
                ));
            }
        }
        baseline_times.insert((venue.clone(), account.clone()), baseline.captured_at_ms);
        account_balances.insert((venue, account), baseline.balances.clone());
    }

    for movement in movements {
        let venue = venue_id(&movement.venue);
        let account = movement.account.trim().to_ascii_lowercase();
        let Some(captured_at_ms) = baseline_times.get(&(venue.clone(), account.clone())) else {
            return Err(format!(
                "fill movement has no matching account baseline: {venue}/{account}"
            ));
        };
        if movement.observed_at_ms <= *captured_at_ms {
            continue;
        }
        let balances = account_balances
            .get_mut(&(venue.clone(), account.clone()))
            .expect("baseline key exists");
        let apply = |balances: &mut BTreeMap<String, Balance>,
                     asset: &str,
                     delta: Decimal,
                     at: i64|
         -> Result<(), String> {
            let balance = balances
                .entry(asset.to_ascii_uppercase())
                .or_insert(Balance {
                    total: Decimal::ZERO,
                    available: Decimal::ZERO,
                    reserved: Decimal::ZERO,
                    in_flight: Decimal::ZERO,
                    updated_at_ms: at,
                });
            let next_available = balance.available + delta;
            let next_total = balance.total + delta;
            if next_available < Decimal::ZERO || next_total < Decimal::ZERO {
                return Err(format!(
                    "fill movements make {venue}/{account}/{asset} negative"
                ));
            }
            balance.available = next_available;
            balance.total = next_total;
            balance.updated_at_ms = at;
            Ok(())
        };
        apply(
            balances,
            &movement.base_asset,
            movement.base_delta,
            movement.observed_at_ms,
        )?;
        apply(
            balances,
            &movement.quote_asset,
            movement.quote_delta,
            movement.observed_at_ms,
        )?;
        if movement.fee_delta != Decimal::ZERO {
            apply(
                balances,
                &movement.fee_asset,
                movement.fee_delta,
                movement.observed_at_ms,
            )?;
        }
    }

    let mut treasury = Treasury::default();
    for ((venue, _account), balances) in account_balances {
        for (asset, balance) in balances {
            let aggregate = treasury
                .balances
                .entry(key(&venue, &asset))
                .or_insert(Balance {
                    total: Decimal::ZERO,
                    available: Decimal::ZERO,
                    reserved: Decimal::ZERO,
                    in_flight: Decimal::ZERO,
                    updated_at_ms: balance.updated_at_ms,
                });
            aggregate.total += balance.total;
            aggregate.available += balance.available;
            aggregate.reserved += balance.reserved;
            aggregate.in_flight += balance.in_flight;
            aggregate.updated_at_ms = aggregate.updated_at_ms.max(balance.updated_at_ms);
        }
    }
    Ok(treasury)
}

#[cfg(test)]
mod account_reconciliation_tests {
    use super::*;
    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }
    fn baseline(
        venue: &str,
        account: &str,
        captured_at_ms: i64,
        asset: &str,
        total: &str,
        available: &str,
    ) -> AccountBalanceBaseline {
        AccountBalanceBaseline {
            venue: venue.into(),
            account: account.into(),
            captured_at_ms,
            balances: BTreeMap::from([(
                asset.into(),
                Balance {
                    total: d(total),
                    available: d(available),
                    reserved: Decimal::ZERO,
                    in_flight: Decimal::ZERO,
                    updated_at_ms: captured_at_ms,
                },
            )]),
        }
    }
    #[test]
    fn applies_only_movements_after_baseline_and_keeps_accounts_separate_until_aggregation() {
        let mut primary = baseline("bitstamp", "primary", 1_000, "USDT", "1000", "900");
        primary.balances.insert(
            "BNB".into(),
            Balance {
                total: d("0.1"),
                available: d("0.1"),
                reserved: Decimal::ZERO,
                in_flight: Decimal::ZERO,
                updated_at_ms: 1_000,
            },
        );
        let baselines = vec![
            primary,
            baseline("bitstamp", "secondary", 1_000, "USDT", "500", "500"),
        ];
        let movements = vec![
            InventoryMovement {
                venue: "bitstamp".into(),
                account: "primary".into(),
                trade_id: "old".into(),
                market: "BTC/USDT".into(),
                side: "buy".into(),
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                base_delta: d("1"),
                quote_delta: d("-100"),
                fee_asset: "BNB".into(),
                fee_delta: Decimal::ZERO,
                observed_at_ms: 900,
            },
            InventoryMovement {
                venue: "bitstamp".into(),
                account: "primary".into(),
                trade_id: "new".into(),
                market: "BTC/USDT".into(),
                side: "buy".into(),
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                base_delta: d("1"),
                quote_delta: d("-100"),
                fee_asset: "BNB".into(),
                fee_delta: d("-0.01"),
                observed_at_ms: 1_100,
            },
        ];
        let treasury = reconcile_account_inventory(&baselines, &movements, 1_200, 10_000).unwrap();
        assert_eq!(treasury.available("bitstamp", "USDT"), d("1300"));
        assert_eq!(treasury.available("bitstamp", "BTC"), d("1"));
        assert_eq!(treasury.available("bitstamp", "BNB"), d("0.09"));
    }
    #[test]
    fn refuses_stale_baselines_and_movements_without_matching_account() {
        let stale = vec![baseline("bitstamp", "primary", 100, "USDT", "100", "100")];
        assert!(reconcile_account_inventory(&stale, &[], 10_000, 500).is_err());
        let current = vec![baseline("bitstamp", "primary", 1_000, "USDT", "100", "100")];
        let unmatched = vec![InventoryMovement {
            venue: "bitstamp".into(),
            account: "other".into(),
            trade_id: "t1".into(),
            market: "BTC/USDT".into(),
            side: "buy".into(),
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            base_delta: d("1"),
            quote_delta: d("-10"),
            fee_asset: "BNB".into(),
            fee_delta: Decimal::ZERO,
            observed_at_ms: 1_100,
        }];
        assert!(reconcile_account_inventory(&current, &unmatched, 1_200, 10_000).is_err());
    }
}
