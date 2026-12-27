//! Executes the two sequential PaperTrade bounce stages using the collector's
//! direct CCXT request/response bridge. No cached market-feed book is consulted.
use crate::engine::{
    ccxt_bounce_feed::{BounceRequest, BounceResponse},
    explorer::{NativeMarket, PairKey},
    papertrade::{BounceStage, PaperTradeScoreboard},
};
use rust_decimal::Decimal;
use serde::Serialize;
use std::{path::PathBuf, str::FromStr, sync::Arc, time::Duration};
use tokio::sync::Mutex;

#[derive(Clone, Debug)]
pub struct BounceTrigger {
    pub opportunity_id: String,
    pub initial_received_at_ms: i64,
    pub minimum_gap_pct: Decimal,
    pub pair: PairKey,
    pub buy_venue: String,
    pub sell_venue: String,
    pub buy_market: NativeMarket,
    pub sell_market: NativeMarket,
}

fn ccxt_symbol(market: &NativeMarket) -> String {
    format!("{}/{}", market.base, market.quote)
}

async fn write_request(root: &PathBuf, request: &BounceRequest) -> Result<(), String> {
    let directory = root.join("papertrade/requests");
    tokio::fs::create_dir_all(&directory).await.map_err(|e| e.to_string())?;
    let final_path = directory.join(format!("{}.json", request.request_id));
    let temporary_path = directory.join(format!("{}.json.tmp", request.request_id));
    let bytes = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    tokio::fs::write(&temporary_path, bytes).await.map_err(|e| e.to_string())?;
    tokio::fs::rename(temporary_path, final_path).await.map_err(|e| e.to_string())
}

async fn request_leg(
    root: &PathBuf,
    trigger: &BounceTrigger,
    stage: BounceStage,
    venue: &str,
    market: &NativeMarket,
    leg: &str,
) -> Result<BounceResponse, String> {
    let stage_name = match stage { BounceStage::First => "first", BounceStage::Second => "second" };
    let request_id = format!("{}-{}-{}", trigger.opportunity_id, stage_name, leg);
    let symbol = ccxt_symbol(market);
    let request = BounceRequest {
        request_id: request_id.clone(),
        opportunity_id: trigger.opportunity_id.clone(),
        stage: stage_name.into(),
        venue: venue.to_string(),
        symbol: symbol.clone(),
    };
    write_request(root, &request).await?;
    let response_path = root.join("papertrade/responses").join(format!("{request_id}.json"));
    let wait = async {
        loop {
            match tokio::fs::read(&response_path).await {
                Ok(bytes) => {
                    let response: BounceResponse = serde_json::from_slice(&bytes)
                        .map_err(|error| format!("invalid bounce response: {error}"))?;
                    let _ = tokio::fs::remove_file(&response_path).await;
                    if response.request_id != request_id || response.venue != venue || response.symbol != symbol {
                        return Err("bounce response identity did not match its request".into());
                    }
                    if let Some(error) = response.error.clone() {
                        return Err(format!("{} {symbol}: {error}", venue));
                    }
                    if response.bids.is_empty() || response.asks.is_empty() {
                        return Err(format!("{} {symbol}: empty order book", venue));
                    }
                    return Ok(response);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                Err(error) => return Err(format!("read bounce response: {error}")),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .map_err(|_| format!("timed out waiting for {venue} {symbol} {stage_name} bounce"))?
}

fn decimal(value: f64) -> Option<Decimal> {
    if !value.is_finite() || value <= 0.0 { return None; }
    Decimal::from_str(&value.to_string()).ok()
}

fn canonical_top(response: &BounceResponse, market: &NativeMarket) -> Option<(Decimal, Decimal)> {
    let native_bid = response.bids.iter().filter_map(|level| decimal(level[0])).max()?;
    let native_ask = response.asks.iter().filter_map(|level| decimal(level[0])).min()?;
    if native_bid <= Decimal::ZERO || native_ask <= Decimal::ZERO { return None; }
    if market.reversed {
        Some((Decimal::ONE / native_ask, Decimal::ONE / native_bid))
    } else {
        Some((native_bid, native_ask))
    }
}

fn bounce_gap(
    buy_response: &BounceResponse,
    buy_market: &NativeMarket,
    sell_response: &BounceResponse,
    sell_market: &NativeMarket,
) -> Result<Decimal, String> {
    let (_, buy_ask) = canonical_top(buy_response, buy_market)
        .ok_or_else(|| format!("invalid buy-side book for {}", buy_response.symbol))?;
    let (sell_bid, _) = canonical_top(sell_response, sell_market)
        .ok_or_else(|| format!("invalid sell-side book for {}", sell_response.symbol))?;
    let gap = (sell_bid / buy_ask - Decimal::ONE) * Decimal::from(100);
    // This trigger represents the forward opportunity that Explorer detected.
    // If its direction has vanished or flipped, it earns zero rather than being
    // misreported as a new reverse-direction opportunity.
    Ok(gap.max(Decimal::ZERO))
}

async fn persist_scoreboard(
    scoreboard: &PaperTradeScoreboard,
    path: &PathBuf,
) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(scoreboard).map_err(|e| e.to_string())?;
    let temporary = path.with_extension("json.tmp");
    tokio::fs::write(&temporary, bytes).await.map_err(|e| e.to_string())?;
    tokio::fs::rename(temporary, path).await.map_err(|e| e.to_string())
}

/// Run Bounce 1, then immediately run Bounce 2 after both first-stage exchange
/// responses have arrived. Both legs within a stage are requested concurrently.
pub async fn run_bounce_sequence(
    root: PathBuf,
    scoreboard_path: PathBuf,
    scoreboard: Arc<Mutex<PaperTradeScoreboard>>,
    trigger: BounceTrigger,
) {
    for stage in [BounceStage::First, BounceStage::Second] {
        let (buy_result, sell_result) = tokio::join!(
            request_leg(&root, &trigger, stage, &trigger.buy_venue, &trigger.buy_market, "buy"),
            request_leg(&root, &trigger, stage, &trigger.sell_venue, &trigger.sell_market, "sell"),
        );
        let (buy_response, sell_response) = match (buy_result, sell_result) {
            (Ok(buy), Ok(sell)) => (buy, sell),
            (buy, sell) => {
                eprintln!(
                    "PaperTrade {} {} bounce failed: buy={:?}; sell={:?}",
                    trigger.opportunity_id, match stage { BounceStage::First => "first", BounceStage::Second => "second" },
                    buy.err(), sell.err()
                );
                break;
            }
        };
        let gap = match bounce_gap(&buy_response, &trigger.buy_market, &sell_response, &trigger.sell_market) {
            Ok(gap) => gap,
            Err(error) => {
                eprintln!("PaperTrade {} bounce gap rejected: {error}", trigger.opportunity_id);
                break;
            }
        };
        {
            let mut board = scoreboard.lock().await;
            for (venue, market, response) in [
                (&trigger.buy_venue, &trigger.buy_market, &buy_response),
                (&trigger.sell_venue, &trigger.sell_market, &sell_response),
            ] {
                if let Err(error) = board.record_bounce(
                    trigger.opportunity_id.clone(),
                    stage,
                    trigger.pair.clone(),
                    venue.clone(),
                    market.clone(),
                    gap,
                    trigger.minimum_gap_pct,
                    trigger.initial_received_at_ms,
                    response.received_at_ms,
                ) {
                    eprintln!("PaperTrade score rejected for {}: {error}", trigger.opportunity_id);
                }
            }
        }
        // No intentional sleep between stages. The next loop iteration sends
        // both fresh second-stage requests immediately after Bounce 1 completes.
    }
    let board = scoreboard.lock().await;
    if let Err(error) = persist_scoreboard(&board, &scoreboard_path).await {
        eprintln!("PaperTrade scoreboard persistence failed: {error}");
    }
}
