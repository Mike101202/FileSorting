use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
struct ActiveOpportunity {
    first_seen_ms: i64,
    last_seen_ms: i64,
    best_return_pct: Decimal,
    current_return_pct: Decimal,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpportunityEvent {
    pub opportunity_id: String,
    pub state: String,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    pub duration_ms: i64,
    pub current_return_pct: Decimal,
    pub best_return_pct: Decimal,
}
#[derive(Default)]
pub struct OpportunityTracker {
    active: BTreeMap<String, ActiveOpportunity>,
}
impl OpportunityTracker {
    pub fn observe(
        &mut self,
        id: String,
        return_pct: Decimal,
        now_ms: i64,
    ) -> Option<OpportunityEvent> {
        if let Some(a) = self.active.get_mut(&id) {
            a.last_seen_ms = now_ms;
            let changed = return_pct != a.current_return_pct;
            a.current_return_pct = return_pct;
            if return_pct > a.best_return_pct {
                a.best_return_pct = return_pct;
            }
            return if changed {
                Some(event(&id, "observed", a))
            } else {
                None
            };
        }
        let a = ActiveOpportunity {
            first_seen_ms: now_ms,
            last_seen_ms: now_ms,
            best_return_pct: return_pct,
            current_return_pct: return_pct,
        };
        let e = event(&id, "opened", &a);
        self.active.insert(id, a);
        Some(e)
    }
    pub fn expire(&mut self, now_ms: i64, stale_after_ms: i64) -> Vec<OpportunityEvent> {
        let expired: Vec<String> = self
            .active
            .iter()
            .filter(|(_, a)| now_ms.saturating_sub(a.last_seen_ms) > stale_after_ms)
            .map(|(id, _)| id.clone())
            .collect();
        expired
            .into_iter()
            .filter_map(|id| self.active.remove(&id).map(|a| event(&id, "closed", &a)))
            .collect()
    }
    pub fn active_count(&self) -> usize {
        self.active.len()
    }
}
fn event(id: &str, state: &str, a: &ActiveOpportunity) -> OpportunityEvent {
    OpportunityEvent {
        opportunity_id: id.into(),
        state: state.into(),
        first_seen_ms: a.first_seen_ms,
        last_seen_ms: a.last_seen_ms,
        duration_ms: a.last_seen_ms.saturating_sub(a.first_seen_ms),
        current_return_pct: a.current_return_pct,
        best_return_pct: a.best_return_pct,
    }
}
