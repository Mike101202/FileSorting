use crate::engine::{
    execution::{Conversion, Side},
    risk::GateDecision,
};
use anyhow::Result;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Pending,
    PartiallyFilled,
    Filled,
    CancelPending,
    Cancelled,
    Rejected,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Monitor,
    Paper,
    ManualApproval,
    LiveDisabled,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrderRecord {
    pub order_id: String,
    pub venue: String,
    pub symbol: String,
    pub side: Side,
    pub status: OrderStatus,
    pub requested_input: Decimal,
    pub actual_input: Decimal,
    pub output: Decimal,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub reason: Option<String>,
    pub fills: Vec<crate::engine::execution::Fill>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TradeControl {
    pub mode: ExecutionMode,
    pub stop_new_trades: bool,
    pub reason: String,
    pub updated_at_ms: i64,
}
impl Default for TradeControl {
    fn default() -> Self {
        Self {
            mode: ExecutionMode::Monitor,
            stop_new_trades: true,
            reason: "safe default; live trading disabled".into(),
            updated_at_ms: 0,
        }
    }
}
impl TradeControl {
    pub fn load(path: impl AsRef<Path>) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        if let Some(p) = path.as_ref().parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}
#[derive(Default)]
pub struct OrderLedger {
    pub orders: BTreeMap<String, OrderRecord>,
    seen_trade_ids: BTreeSet<(String, String)>,
    seen_order_ids: BTreeSet<String>,
}
impl OrderLedger {
    pub fn paper_order(
        &mut self,
        id: String,
        c: &Conversion,
        gate: &GateDecision,
        now_ms: i64,
    ) -> Result<OrderRecord, String> {
        if !gate.approved {
            return Err(format!("risk gate rejected: {}", gate.reasons.join("; ")));
        }
        if self.seen_order_ids.contains(&id) || self.orders.contains_key(&id) {
            return Err("duplicate local order id".into());
        }
        let status = if c.unfilled_input > Decimal::ZERO {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Filled
        };
        let o = OrderRecord {
            order_id: id.clone(),
            venue: c.venue.clone(),
            symbol: c.symbol.clone(),
            side: c.side,
            status,
            requested_input: c.requested_input,
            actual_input: c.input_amount,
            output: c.output_amount,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            reason: None,
            fills: c.fills.clone(),
        };
        self.seen_order_ids.insert(id.clone());
        self.orders.insert(id, o.clone());
        Ok(o)
    }
    /// Restore a paper order identifier from the append-only journal so the
    /// same unchanged public book cannot be simulated twice after a restart.
    pub fn remember_order_id(&mut self, id: impl Into<String>) {
        self.seen_order_ids.insert(id.into());
    }

    /// Clear restored paper-book deduplication state when a new paper
    /// inventory epoch is explicitly started. Live trade IDs are unaffected.
    pub fn clear_seen_order_ids(&mut self) {
        self.seen_order_ids.clear();
    }

    pub fn has_order_id(&self, id: &str) -> bool {
        self.seen_order_ids.contains(id) || self.orders.contains_key(id)
    }

    pub fn record_trade_id(&mut self, venue: &str, trade_id: &str) -> bool {
        self.seen_trade_ids.insert((venue.into(), trade_id.into()))
    }
    pub fn transition(&mut self, id: &str, next: OrderStatus, now_ms: i64) -> Result<(), String> {
        let o = self.orders.get_mut(id).ok_or("order not found")?;
        let valid = matches!(
            (o.status, next),
            (
                OrderStatus::Pending,
                OrderStatus::PartiallyFilled
                    | OrderStatus::Filled
                    | OrderStatus::CancelPending
                    | OrderStatus::Cancelled
                    | OrderStatus::Rejected
                    | OrderStatus::Unknown
            ) | (
                OrderStatus::PartiallyFilled,
                OrderStatus::PartiallyFilled
                    | OrderStatus::Filled
                    | OrderStatus::CancelPending
                    | OrderStatus::Cancelled
                    | OrderStatus::Unknown
            ) | (
                OrderStatus::CancelPending,
                OrderStatus::Cancelled
                    | OrderStatus::PartiallyFilled
                    | OrderStatus::Filled
                    | OrderStatus::Unknown
            ) | (
                OrderStatus::Unknown,
                OrderStatus::Pending
                    | OrderStatus::PartiallyFilled
                    | OrderStatus::Filled
                    | OrderStatus::Cancelled
            )
        );
        if !valid {
            return Err(format!(
                "invalid order transition {:?} -> {:?}",
                o.status, next
            ));
        }
        o.status = next;
        o.updated_at_ms = now_ms;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_paper_order_id_is_rejected_as_duplicate() {
        let mut ledger = OrderLedger::default();
        ledger.remember_order_id("paper-book-fingerprint");
        assert!(ledger.has_order_id("paper-book-fingerprint"));
    }

    #[test]
    fn paper_reset_clears_only_restored_order_deduplication_state() {
        let mut ledger = OrderLedger::default();
        ledger.remember_order_id("old-paper-book");
        ledger.clear_seen_order_ids();
        assert!(!ledger.has_order_id("old-paper-book"));
    }
}
