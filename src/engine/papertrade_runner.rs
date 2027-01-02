//! Executes the two sequential PaperTrade bounce stages using the collector's
//! direct CCXT request/response bridge. No cached market-feed book is consulted.
use crate::engine::{
    ccxt_bounce_feed::{BounceRequest, BounceResponse},
    explorer::{NativeMarket, PairKey},
    papertrade::{BounceStage, PaperTradeScoreboard},
};
use chrono::Utc;
use rust_decimal::Decimal;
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
                    let best_bid = response.bids.iter().map(|level| level[0])
                        .filter(|price| price.is_finite() && *price > 0.0)
                        .fold(None, |best: Option<f64>, price| Some(best.map_or(price, |old| old.max(price))));
                    let best_ask = response.asks.iter().map(|level| level[0])
                        .filter(|price| price.is_finite() && *price > 0.0)
                        .fold(None, |best: Option<f64>, price| Some(best.map_or(price, |old| old.min(price))));
                    match (best_bid, best_ask) {
                        (Some(bid), Some(ask)) if bid < ask => {}
                        (Some(bid), Some(ask)) => return Err(format!(
                            "{} {symbol}: crossed or locked bounce book (bid {bid} >= ask {ask})", venue
                        )),
                        _ => return Err(format!("{} {symbol}: no finite positive top-of-book prices", venue)),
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
    // Never score a locked or crossed top of book. A fresh REST response
    // can still be malformed or mid-update even when both sides are non-empty.
    if native_bid <= Decimal::ZERO || native_ask <= Decimal::ZERO || native_bid >= native_ask {
        return None;
    }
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
    _minimum_gap_pct: Decimal,
) -> Result<Decimal, String> {
    let (buy_bid, buy_ask) = canonical_top(buy_response, buy_market)
        .ok_or_else(|| format!("invalid buy-side book for {}", buy_response.symbol))?;
    let (sell_bid, sell_ask) = canonical_top(sell_response, sell_market)
        .ok_or_else(|| format!("invalid sell-side book for {}", sell_response.symbol))?;

    // Forward: buy the canonical base asset on the original buy venue,
    // then sell it on the original sell venue.
    let forward_gap = ((sell_bid / buy_ask - Decimal::ONE) * Decimal::from(100))
        .max(Decimal::ZERO);

    // Reverse is a separate executable direction: sell the canonical base
    // on the original buy venue, then buy it back on the original sell venue.
    // Keep the strongest positive raw gap even below the scoring cutoff.
    // The scoreboard applies the cutoff when awarding points.
    let reverse_gap = ((buy_bid / sell_ask - Decimal::ONE) * Decimal::from(100))
        .max(Decimal::ZERO);
    if reverse_gap > forward_gap {
        Ok(-reverse_gap)
    } else {
        Ok(forward_gap)
    }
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
) -> bool {
    let mut qualifying_stages = 0usize;
    let mut first_direction: Option<bool> = None;
    for stage in [BounceStage::First, BounceStage::Second] {
        let (buy_result, sell_result) = tokio::join!(
            request_leg(&root, &trigger, stage, &trigger.buy_venue, &trigger.buy_market, "buy"),
            request_leg(&root, &trigger, stage, &trigger.sell_venue, &trigger.sell_market, "sell"),
        );
        // Persist both leg outcomes before deciding whether a paired score is
        // possible. A failed leg must not erase the successful leg's attempt.
        {
            let mut board = scoreboard.lock().await;
            for (venue, market, result) in [
                (&trigger.buy_venue, &trigger.buy_market, &buy_result),
                (&trigger.sell_venue, &trigger.sell_market, &sell_result),
            ] {
                match result {
                    Ok(response) => board.record_attempt(
                        trigger.opportunity_id.clone(), trigger.pair.clone(), venue.clone(),
                        stage, market.clone(), response.received_at_ms,
                        Some(response.request_latency_ms), None,
                    ),
                    Err(error) => board.record_attempt(
                        trigger.opportunity_id.clone(), trigger.pair.clone(), venue.clone(),
                        stage, market.clone(), Utc::now().timestamp_millis(),
                        None, Some(error.clone()),
                    ),
                }
            }
        }
        let (buy_response, sell_response) = match (buy_result, sell_result) {
            (Ok(buy), Ok(sell)) => (buy, sell),
            (buy, sell) => {
                eprintln!(
                    "PaperTrade {} {} bounce failed: buy={:?}; sell={:?}",
                    trigger.opportunity_id, match stage { BounceStage::First => "first", BounceStage::Second => "second" },
                    buy.err(), sell.err()
                );
                // Still perform the next fresh stage. Each stage is independent
                // and every attempt must be represented in the history.
                continue;
            }
        };
        let gap = match bounce_gap(
            &buy_response,
            &trigger.buy_market,
            &sell_response,
            &trigger.sell_market,
            trigger.minimum_gap_pct,
        ) {
            Ok(gap) => gap,
            Err(error) => {
                eprintln!("PaperTrade {} bounce gap rejected: {error}", trigger.opportunity_id);
                break;
            }
        };
        let direction = gap.is_sign_positive();
        if gap.abs() >= trigger.minimum_gap_pct {
            match first_direction {
                None => { first_direction = Some(direction); qualifying_stages += 1; }
                Some(previous) if previous == direction => qualifying_stages += 1,
                Some(_) => {}
            }
        }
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
    qualifying_stages == 2
}


#[cfg(test)]
mod tests {
    use super::*;

    fn market(reversed: bool) -> NativeMarket {
        NativeMarket {
            symbol: if reversed { "ETH/BTC" } else { "BTC/ETH" }.into(),
            base: if reversed { "ETH" } else { "BTC" }.into(),
            quote: if reversed { "BTC" } else { "ETH" }.into(),
            reversed,
        }
    }

    fn response(symbol: &str, bid: &str, ask: &str) -> BounceResponse {
        BounceResponse {
            request_id: "test".into(),
            opportunity_id: "test".into(),
            stage: "first".into(),
            venue: "test".into(),
            symbol: symbol.into(),
            request_started_at_ms: 1_000,
            received_at_ms: 1_100,
            request_latency_ms: 100,
            bids: vec![[bid.parse().unwrap(), 1.0]],
            asks: vec![[ask.parse().unwrap(), 1.0]],
            error: None,
        }
    }

    fn d(value: &str) -> Decimal { value.parse().unwrap() }

    #[test]
    fn crossed_fresh_bounce_book_is_rejected() {
        let crossed = response("BTC/ETH", "101", "100");
        let valid = response("BTC/ETH", "99", "100");
        assert!(bounce_gap(
            &crossed, &market(false), &valid, &market(false), d("0.20")
        ).is_err());
    }

    #[test]
    fn fresh_bounce_scores_forward_direction_when_it_clears_cutoff() {
        let buy = response("BTC/ETH", "99", "100");
        let sell = response("BTC/ETH", "101", "102");
        let gap = bounce_gap(&buy, &market(false), &sell, &market(false), d("0.20")).unwrap();
        assert_eq!(gap, d("1.00"));
    }

    #[test]
    fn fresh_bounce_scores_reverse_direction_as_negative_when_it_clears_cutoff() {
        let original_buy = response("BTC/ETH", "101", "102");
        let original_sell = response("BTC/ETH", "99", "100");
        let gap = bounce_gap(
            &original_buy, &market(false), &original_sell, &market(false), d("0.20")
        ).unwrap();
        assert_eq!(gap, d("-1.00"));
    }

    #[test]
    fn neither_direction_scores_when_both_are_below_cutoff() {
        let buy = response("BTC/ETH", "99.8", "100");
        let sell = response("BTC/ETH", "100.1", "100.2");
        let gap = bounce_gap(&buy, &market(false), &sell, &market(false), d("0.20")).unwrap();
        assert_eq!(gap, d("0.10"));
    }

    #[test]
    fn reverse_below_cutoff_is_retained_as_a_negative_gap() {
        let original_buy = response("BTC/ETH", "100.1", "100.2");
        let original_sell = response("BTC/ETH", "99.8", "100.0");
        let gap = bounce_gap(
            &original_buy, &market(false), &original_sell, &market(false), d("0.20")
        ).unwrap();
        assert_eq!(gap, d("-0.10"));
    }

    #[test]
    fn reverse_opportunity_is_still_sign_converted_for_native_inverse_market() {
        // canonical_top converts an ETH/BTC native book into BTC/ETH prices.
        let original_buy = response("ETH/BTC", "0.0098", "0.0099");
        let original_sell = response("BTC/ETH", "99", "100");
        let gap = bounce_gap(
            &original_buy, &market(true), &original_sell, &market(false), d("0.20")
        ).unwrap();
        assert!(gap < Decimal::ZERO);
    }
}
