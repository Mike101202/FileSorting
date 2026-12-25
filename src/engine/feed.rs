use crate::engine::{Book, BookHealth, Level, MarketKey};
use anyhow::Result;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

/// Keep enough depth for multi-level sizing without retaining exchange-wide raw depth.
const MAX_RETAINED_BOOK_LEVELS: usize = 100;

// CCXT creates a REST market-catalogue request for each exchange instance.
// A process-wide gate prevents dozens of feed tasks bootstrapping together.
static MARKET_BOOTSTRAP_GATE: OnceLock<Arc<Semaphore>> = OnceLock::new();

pub async fn acquire_market_bootstrap() -> OwnedSemaphorePermit {
    MARKET_BOOTSTRAP_GATE
        .get_or_init(|| Arc::new(Semaphore::new(1)))
        .clone()
        .acquire_owned()
        .await
        .expect("market bootstrap gate is never closed")
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LevelUpdate {
    pub price: Decimal,
    pub amount: Decimal,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MarketEvent {
    Snapshot {
        book: Book,
        exchange_ts_ms: Option<i64>,
        complete: bool,
        checksum_valid: bool,
        raw_payload: Option<serde_json::Value>,
    },
    Delta {
        market: MarketKey,
        exchange_ts_ms: Option<i64>,
        received_at_ms: i64,
        sequence: Option<u64>,
        previous_sequence: Option<u64>,
        bids: Vec<LevelUpdate>,
        asks: Vec<LevelUpdate>,
        checksum_valid: bool,
        raw_payload: Option<serde_json::Value>,
    },
    Heartbeat {
        venue: String,
        received_at_ms: i64,
    },
    Fault {
        venue: String,
        category: String,
        detail: String,
        received_at_ms: i64,
    },
    /// A malformed update confined to one market must not quarantine every
    /// market sharing the same WebSocket connection. This event is also used
    /// when a market-specific REST poll fails validation.
    MarketFault {
        market: MarketKey,
        category: String,
        detail: String,
        received_at_ms: i64,
    },
    /// Request-level telemetry emitted by REST polling adapters.
    PollMetric {
        venue: String,
        market: String,
        /// Configured scheduler interval, not a measured request cadence.
        interval_ms: u64,
        /// Elapsed time between consecutive request starts in this venue worker.
        actual_request_gap_ms: Option<u64>,
        request_latency_ms: u64,
        success: bool,
        status_code: Option<u16>,
        error_category: Option<String>,
        received_at_ms: i64,
    },
}
#[derive(Clone, Debug, Default)]
pub struct BookMeta {
    pub exchange_ts_ms: Option<i64>,
    pub complete: bool,
    pub checksum_valid: bool,
    pub last_sync_ms: i64,
}
#[derive(Default)]
pub struct BookStore {
    books: BTreeMap<MarketKey, Book>,
    meta: BTreeMap<MarketKey, BookMeta>,
}
impl BookStore {
    pub fn snapshot(
        &mut self,
        mut book: Book,
        exchange_ts_ms: Option<i64>,
        complete: bool,
        checksum_valid: bool,
    ) -> Result<(), String> {
        let key = book.market.clone();
        if let Some(previous) = self.books.get_mut(&key) {
            if previous.health == BookHealth::Online {
                let sequence_regressed = match (previous.sequence, book.sequence) {
                    (Some(old), Some(new)) => new <= old,
                    (Some(_), None) => true,
                    _ => false,
                };
                if sequence_regressed {
                    previous.health = BookHealth::Recovering;
                    return Err("snapshot sequence regressed or disappeared; fresh stream synchronisation required".into());
                }
            }
        }
        if !complete || !checksum_valid {
            if let Some(previous) = self.books.get_mut(&key) {
                previous.health = BookHealth::Recovering;
            }
            return Err("snapshot incomplete or checksum invalid".into());
        }
        book.health = BookHealth::Online;
        book.bids.truncate(MAX_RETAINED_BOOK_LEVELS);
        book.asks.truncate(MAX_RETAINED_BOOK_LEVELS);
        if let Err(error) = book.validate(i64::MAX, book.received_at_ms) {
            if let Some(previous) = self.books.get_mut(&key) {
                previous.health = BookHealth::Recovering;
            }
            return Err(error);
        }
        self.meta.insert(
            key.clone(),
            BookMeta {
                exchange_ts_ms,
                complete,
                checksum_valid,
                last_sync_ms: book.received_at_ms,
            },
        );
        self.books.insert(key, book);
        Ok(())
    }
    /// Apply a delta transactionally. A malformed update must never leave partially
    /// mutated depth available to downstream consumers. On failure the previous
    /// levels are retained but the book is marked Recovering and excluded from scans.
    pub fn delta(
        &mut self,
        market: &MarketKey,
        received_at_ms: i64,
        exchange_ts_ms: Option<i64>,
        sequence: Option<u64>,
        previous_sequence: Option<u64>,
        bids: &[LevelUpdate],
        asks: &[LevelUpdate],
        checksum_valid: bool,
    ) -> Result<(), String> {
        let current = self
            .books
            .get(market)
            .ok_or("delta received before snapshot")?;
        if current.health != BookHealth::Online {
            return Err("book is not online; fresh snapshot required".into());
        }
        // Sequence capability is sticky for the lifetime of this snapshot:
        // once a book has a sequence, an unsequenced delta cannot be proven
        // contiguous and must force a fresh snapshot.
        let missing_sequence = current.sequence.is_some() && sequence.is_none();
        let gap = match (current.sequence, previous_sequence, sequence) {
            (Some(current), Some(prev), Some(next)) => prev != current || next <= current,
            (Some(current), None, Some(next)) => next <= current,
            _ => false,
        };
        if missing_sequence || gap || !checksum_valid {
            if let Some(book) = self.books.get_mut(market) {
                book.health = BookHealth::Recovering;
            }
            return Err(if missing_sequence {
                "delta omitted sequence on a sequenced book; REST resynchronisation required"
            } else if gap {
                "sequence gap; REST resynchronisation required"
            } else {
                "checksum failure; REST resynchronisation required"
            }
            .into());
        }
        let mut next = current.clone();
        apply(&mut next.bids, bids, true);
        apply(&mut next.asks, asks, false);
        next.sequence = sequence.or(next.sequence);
        next.received_at_ms = received_at_ms;
        if let Err(e) = next.validate(i64::MAX, received_at_ms) {
            if let Some(book) = self.books.get_mut(market) {
                book.health = BookHealth::Recovering;
            }
            return Err(format!("delta rejected; fresh snapshot required: {e}"));
        }
        next.bids.truncate(MAX_RETAINED_BOOK_LEVELS);
        next.asks.truncate(MAX_RETAINED_BOOK_LEVELS);
        self.books.insert(market.clone(), next);
        if let Some(m) = self.meta.get_mut(market) {
            m.exchange_ts_ms = exchange_ts_ms;
            m.checksum_valid = checksum_valid;
            m.last_sync_ms = received_at_ms;
        }
        Ok(())
    }
    pub fn get(&self, key: &MarketKey) -> Option<&Book> {
        self.books.get(key)
    }
    /// Borrow retained books without cloning the complete market universe.
    /// Callers should filter first and clone only the books they actually scan.
    pub fn iter(&self) -> impl Iterator<Item = &Book> {
        self.books.values()
    }
    pub fn all(&self) -> Vec<Book> {
        self.books.values().cloned().collect()
    }
    /// Retire books that can no longer contribute to a live comparison.
    /// Metadata is removed in lockstep so neither map grows with dead markets.
    pub fn prune_stale(&mut self, now_ms: i64, max_age_ms: i64) -> usize {
        let before = self.books.len();
        self.books.retain(|_, book| {
            let age = now_ms.saturating_sub(book.received_at_ms);
            age >= 0 && age <= max_age_ms
        });
        let retained_books = &self.books;
        self.meta.retain(|key, _| retained_books.contains_key(key));
        before.saturating_sub(self.books.len())
    }
    pub fn count_venue(&self, venue: &str) -> usize {
        self.books.keys().filter(|k| k.venue == venue).count()
    }
    pub fn count_stale_venue(&self, venue: &str, now_ms: i64, max_age_ms: i64) -> usize {
        self.books
            .iter()
            .filter(|(key, book)| {
                key.venue == venue && now_ms.saturating_sub(book.received_at_ms) > max_age_ms
            })
            .count()
    }
    pub fn mark_market(&mut self, market: &MarketKey, health: BookHealth) {
        if let Some(book) = self.books.get_mut(market) {
            book.health = health;
        }
    }
    pub fn mark_venue(&mut self, venue: &str, health: BookHealth) {
        for (k, b) in self.books.iter_mut() {
            if k.venue == venue {
                b.health = health;
            }
        }
    }
}
fn apply(levels: &mut Vec<Level>, updates: &[LevelUpdate], descending: bool) {
    for u in updates {
        if let Some(i) = levels.iter().position(|l| l.price == u.price) {
            if u.amount <= Decimal::ZERO {
                levels.remove(i);
            } else {
                levels[i].amount = u.amount;
            }
        } else if u.amount > Decimal::ZERO {
            levels.push(Level {
                price: u.price,
                amount: u.amount,
            });
        }
    }
    levels.sort_by(|a, b| {
        if descending {
            b.price.cmp(&a.price)
        } else {
            a.price.cmp(&b.price)
        }
    });
}

#[derive(Clone, Debug)]
pub struct AdapterFault {
    pub venue: String,
    pub category: String,
    pub detail: String,
}
pub trait ExchangeAdapter: Send {
    fn venue(&self) -> &str;
    fn run<'a>(
        &'a mut self,
        tx: mpsc::Sender<MarketEvent>,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<(), AdapterFault>> + Send + 'a>>;
}
/// One supervisor per venue: a failing adapter never blocks other venue tasks.
pub async fn supervise<A: ExchangeAdapter + 'static>(
    mut adapter: A,
    tx: mpsc::Sender<MarketEvent>,
) {
    let venue = adapter.venue().to_string();
    let mut delay = Duration::from_millis(500);
    loop {
        match adapter.run(tx.clone()).await {
            Ok(()) => {
                let _ = tx
                    .send(MarketEvent::Fault {
                        venue: venue.clone(),
                        category: "stream_ended".into(),
                        detail: "adapter ended".into(),
                        received_at_ms: chrono::Utc::now().timestamp_millis(),
                    })
                    .await;
            }
            Err(e) => {
                let _ = tx
                    .send(MarketEvent::Fault {
                        venue: venue.clone(),
                        category: e.category,
                        detail: e.detail,
                        received_at_ms: chrono::Utc::now().timestamp_millis(),
                    })
                    .await;
            }
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Book, BookHealth, Level, MarketKey};
    fn sample() -> Book {
        Book {
            market: MarketKey {
                venue: "test".into(),
                native_symbol: "BTC/USD".into(),
                base: "BTC".into(),
                quote: "USD".into(),
            },
            bids: vec![Level {
                price: Decimal::new(99, 0),
                amount: Decimal::ONE,
            }],
            asks: vec![Level {
                price: Decimal::new(101, 0),
                amount: Decimal::ONE,
            }],
            received_at_ms: 1,
            sequence: Some(10),
            health: BookHealth::Online,
        }
    }
    #[test]
    fn snapshots_are_depth_bounded_and_stale_books_are_pruned() {
        let mut store = BookStore::default();
        let mut book = sample();
        book.bids = (0..150).map(|i| Level {
            price: Decimal::from(200 - i),
            amount: Decimal::ONE,
        }).collect();
        book.asks = (0..150).map(|i| Level {
            price: Decimal::from(201 + i),
            amount: Decimal::ONE,
        }).collect();
        let key = book.market.clone();
        store.snapshot(book, None, true, true).unwrap();
        assert_eq!(store.get(&key).unwrap().bids.len(), MAX_RETAINED_BOOK_LEVELS);
        assert_eq!(store.get(&key).unwrap().asks.len(), MAX_RETAINED_BOOK_LEVELS);
        assert_eq!(store.prune_stale(10_000, 1_000), 1);
        assert!(store.get(&key).is_none());
        assert_eq!(store.prune_stale(10_000, 1_000), 0);
    }

    #[test]
    fn regressive_snapshot_quarantines_book_until_recovery_snapshot() {
        let mut store = BookStore::default();
        let initial = sample();
        let key = initial.market.clone();
        store.snapshot(initial, None, true, true).unwrap();

        let mut stale = sample();
        stale.received_at_ms = 2;
        stale.sequence = Some(9);
        assert!(store.snapshot(stale, None, true, true).is_err());
        assert_eq!(store.get(&key).unwrap().health, BookHealth::Recovering);

        let mut recovered = sample();
        recovered.received_at_ms = 3;
        recovered.sequence = Some(1);
        store.snapshot(recovered, None, true, true).unwrap();
        assert_eq!(store.get(&key).unwrap().health, BookHealth::Online);
        assert_eq!(store.get(&key).unwrap().sequence, Some(1));
    }
    #[test]
    fn invalid_delta_keeps_last_valid_depth_and_quarantines_book() {
        let mut store = BookStore::default();
        let book = sample();
        let key = book.market.clone();
        store.snapshot(book, None, true, true).unwrap();
        let result = store.delta(
            &key,
            2,
            None,
            Some(11),
            Some(10),
            &[LevelUpdate {
                price: Decimal::new(102, 0),
                amount: Decimal::ONE,
            }],
            &[LevelUpdate {
                price: Decimal::new(98, 0),
                amount: Decimal::ONE,
            }],
            true,
        );
        assert!(result.is_err());
        let stored = store.get(&key).unwrap();
        assert_eq!(stored.bids[0].price, Decimal::new(99, 0));
        assert_eq!(stored.asks[0].price, Decimal::new(101, 0));
        assert_eq!(stored.health, BookHealth::Recovering);
    }
    #[test]
    fn sequence_gap_requires_new_snapshot() {
        let mut store = BookStore::default();
        let book = sample();
        let key = book.market.clone();
        store.snapshot(book, None, true, true).unwrap();
        assert!(store
            .delta(&key, 2, None, Some(12), Some(9), &[], &[], true)
            .is_err());
        assert_eq!(store.get(&key).unwrap().health, BookHealth::Recovering);
        assert!(store
            .delta(&key, 3, None, Some(13), Some(12), &[], &[], true)
            .is_err());
    }
    #[test]
    fn invalid_replacement_snapshot_quarantines_previous_book() {
        let mut store = BookStore::default();
        let book = sample();
        let key = book.market.clone();
        store.snapshot(book, None, true, true).unwrap();
        let mut invalid = sample();
        invalid.received_at_ms = 2;
        invalid.bids[0].price = Decimal::new(102, 0);
        assert!(store.snapshot(invalid, None, true, true).is_err());
        let previous = store.get(&key).unwrap();
        assert_eq!(previous.bids[0].price, Decimal::new(99, 0));
        assert_eq!(previous.health, BookHealth::Recovering);
    }
}
