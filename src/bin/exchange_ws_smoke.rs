//! Public-market WebSocket smoke tests for the eleven CCXT Pro single-symbol venues.
//! This is intentionally read-only: no credentials and no private API calls.
use ccxt::Params;
use ccxt_pro::ExchangeRuntime;
use std::time::Duration;

macro_rules! probe {
    ($function:ident, $name:literal, $exchange:ty, $symbol:literal, $limit:expr) => {
        async fn $function() -> Result<(), String> {
            let mut result = None;
            let mut last_error = "no connection attempt made".to_string();
            for attempt in 0..3 {
                let attempt_result = tokio::time::timeout(Duration::from_secs(20), async {
                    let mut exchange = <$exchange>::new(None);
                    exchange
                        .load_markets(false, ())
                        .await
                        .map_err(|e| format!("market catalogue: {e}"))?;
                    let book = exchange
                        .watch_order_book($symbol, $limit, Params::none())
                        .await
                        .map_err(|e| format!("first watch_order_book update: {e}"))?;
                    let next_book = exchange
                        .watch_order_book($symbol, $limit, Params::none())
                        .await
                        .map_err(|e| format!("second watch_order_book update: {e}"))?;
                    let bid = next_book.bids.first().ok_or("empty bid side on second update")?;
                    let ask = next_book.asks.first().ok_or("empty ask side on second update")?;
                    if !bid[0].is_finite()
                        || !ask[0].is_finite()
                        || !bid[1].is_finite()
                        || !ask[1].is_finite()
                        || bid[0] <= 0.0
                        || ask[0] <= 0.0
                        || bid[1] <= 0.0
                        || ask[1] <= 0.0
                        || bid[0] >= ask[0]
                    {
                        return Err("invalid/crossed top of book".to_string());
                    }
                    Ok::<_, String>((
                        next_book.timestamp,
                        next_book.nonce,
                        bid[0],
                        ask[0],
                        book.timestamp,
                    ))
                })
                .await
                .map_err(|_| "20-second WebSocket probe timed out".to_string())
                .and_then(|result| result);
                match attempt_result {
                    Ok(value) => {
                        result = Some(value);
                        break;
                    }
                    Err(error) => {
                        last_error = error;
                        let region_blocked_woo = $name == "woo" && last_error.contains("403 Forbidden");
                        if attempt < 2 && !region_blocked_woo {
                            eprintln!(
                                "WS_SMOKE venue={} retry={} error={}",
                                $name,
                                attempt + 1,
                                last_error
                            );
                            tokio::time::sleep(Duration::from_secs(2)).await;
                        }
                    }
                }
            }
            let result = result.ok_or(last_error)?;
            println!(
                "WS_SMOKE venue={} symbol={} updates=2 first_timestamp={:?} latest_timestamp={:?} nonce={:?} bid={} ask={} status=PASS",
                $name, $symbol, result.4, result.0, result.1, result.2, result.3
            );
            Ok(())
        }
    };
}

probe!(bingx, "bingx", ccxt_pro::Bingx, "BTC/USDT", Some(10));
probe!(
    bitfinex,
    "bitfinex",
    ccxt_pro::Bitfinex,
    "BTC/USDT",
    Some(25)
);
probe!(bitrue, "bitrue", ccxt_pro::Bitrue, "BTC/USDT", Some(10));
probe!(bitvavo, "bitvavo", ccxt_pro::Bitvavo, "BTC/EUR", Some(10));
probe!(lbank, "lbank", ccxt_pro::Lbank, "BTC/USDT", Some(10));
probe!(phemex, "phemex", ccxt_pro::Phemex, "BTC/USDT", Some(10));
probe!(
    poloniex,
    "poloniex",
    ccxt_pro::Poloniex,
    "BTC/USDT",
    Some(10)
);
probe!(toobit, "toobit", ccxt_pro::Toobit, "BTC/USDT", Some(10));
probe!(upbit, "upbit", ccxt_pro::Upbit, "BTC/KRW", Some(10));
probe!(
    whitebit,
    "whitebit",
    ccxt_pro::Whitebit,
    "BTC/USDT",
    Some(10)
);
probe!(woo, "woo", ccxt_pro::Woo, "BTC/USDT", Some(10));

#[tokio::main]
async fn main() {
    let mut failures = Vec::new();
    let mut blocked = Vec::new();
    macro_rules! run {
        ($venue:literal, $probe:ident) => {
            if let Err(error) = $probe().await {
                if $venue == "woo" && error.contains("403 Forbidden") {
                    eprintln!(
                        "WS_SMOKE venue={} status=BLOCKED reason=public_api_403_from_runner",
                        $venue
                    );
                    blocked.push($venue);
                } else {
                    eprintln!("WS_SMOKE venue={} status=FAIL error={}", $venue, error);
                    failures.push($venue);
                }
            }
        };
    }
    run!("bingx", bingx);
    run!("bitfinex", bitfinex);
    run!("bitrue", bitrue);
    run!("bitvavo", bitvavo);
    run!("lbank", lbank);
    run!("phemex", phemex);
    run!("poloniex", poloniex);
    run!("toobit", toobit);
    run!("upbit", upbit);
    run!("whitebit", whitebit);
    run!("woo", woo);
    if !failures.is_empty() {
        eprintln!("WebSocket smoke test failed for: {}", failures.join(", "));
        std::process::exit(1);
    }
    println!(
        "Public WebSocket smoke results: {} passed, {} externally blocked, {} failed.",
        11 - blocked.len(),
        blocked.len(),
        failures.len()
    );
}
