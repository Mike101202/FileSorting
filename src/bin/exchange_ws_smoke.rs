//! Public-market WebSocket smoke tests for the eleven CCXT Pro single-symbol venues.
//! This is intentionally read-only: no credentials and no private API calls.
use ccxt::Params;
use ccxt_pro::ExchangeRuntime;
use std::time::Duration;

macro_rules! probe {
    ($function:ident, $name:literal, $exchange:ty, $symbol:literal) => {
        async fn $function() -> Result<(), String> {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                let mut exchange = <$exchange>::new(None);
                exchange
                    .load_markets(false, ())
                    .await
                    .map_err(|e| format!("market catalogue: {e}"))?;
                let book = exchange
                    .watch_order_book($symbol, Some(10), Params::none())
                    .await
                    .map_err(|e| format!("first watch_order_book update: {e}"))?;
                let next_book = exchange
                    .watch_order_book($symbol, Some(10), Params::none())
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
                Ok::<_, String>((next_book.timestamp, next_book.nonce, bid[0], ask[0], book.timestamp))
            })
            .await
            .map_err(|_| "20-second WebSocket probe timed out".to_string())??;
            println!(
                "WS_SMOKE venue={} symbol={} updates=2 first_timestamp={:?} latest_timestamp={:?} nonce={:?} bid={} ask={} status=PASS",
                $name, $symbol, result.4, result.0, result.1, result.2, result.3
            );
            Ok(())
        }
    };
}

probe!(bingx, "bingx", ccxt_pro::Bingx, "BTC/USDT");
probe!(bitfinex, "bitfinex", ccxt_pro::Bitfinex, "BTC/USDT");
probe!(bitrue, "bitrue", ccxt_pro::Bitrue, "BTC/USDT");
probe!(bitvavo, "bitvavo", ccxt_pro::Bitvavo, "BTC/EUR");
probe!(lbank, "lbank", ccxt_pro::Lbank, "BTC/USDT");
probe!(phemex, "phemex", ccxt_pro::Phemex, "BTC/USDT");
probe!(poloniex, "poloniex", ccxt_pro::Poloniex, "BTC/USDT");
probe!(toobit, "toobit", ccxt_pro::Toobit, "BTC/USDT");
probe!(upbit, "upbit", ccxt_pro::Upbit, "BTC/KRW");
probe!(whitebit, "whitebit", ccxt_pro::Whitebit, "BTC/USDT");
probe!(woo, "woo", ccxt_pro::Woo, "BTC/USDT");

#[tokio::main]
async fn main() {
    let mut failures = Vec::new();
    macro_rules! run {
        ($venue:literal, $probe:ident) => {
            if let Err(error) = $probe().await {
                eprintln!("WS_SMOKE venue={} status=FAIL error={}", $venue, error);
                failures.push($venue);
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
    println!("All eleven public WebSocket smoke tests passed.");
}
