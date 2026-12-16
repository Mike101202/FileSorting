//! Public-market WebSocket smoke tests for the eleven CCXT Pro single-symbol venues.
//! This is intentionally read-only: no credentials and no private API calls.
use ccxt::Params;
use ccxt_pro::ExchangeRuntime;
use std::time::Duration;

macro_rules! probe {
    ($name:literal, $exchange:ty, $symbol:literal) => {
        async fn $name() -> Result<(), String> {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                let mut exchange = <$exchange>::new(None);
                exchange
                    .load_markets(false, ())
                    .await
                    .map_err(|e| format!("market catalogue: {e}"))?;
                let book = exchange
                    .watch_order_book($symbol, Some(10), Params::none())
                    .await
                    .map_err(|e| format!("watch_order_book: {e}"))?;
                let bid = book.bids.first().ok_or("empty bid side")?;
                let ask = book.asks.first().ok_or("empty ask side")?;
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
                Ok::<_, String>((book.timestamp, book.nonce, bid[0], ask[0]))
            })
            .await
            .map_err(|_| "20-second WebSocket probe timed out".to_string())??;
            println!(
                "WS_SMOKE venue={} symbol={} timestamp={:?} nonce={:?} bid={} ask={} status=PASS",
                $name, $symbol, result.0, result.1, result.2, result.3
            );
            Ok(())
        }
    };
}

probe!("bingx", ccxt_pro::Bingx, "BTC/USDT");
probe!("bitfinex", ccxt_pro::Bitfinex, "BTC/USDT");
probe!("bitrue", ccxt_pro::Bitrue, "BTC/USDT");
probe!("bitvavo", ccxt_pro::Bitvavo, "BTC/EUR");
probe!("lbank", ccxt_pro::Lbank, "BTC/USDT");
probe!("phemex", ccxt_pro::Phemex, "BTC/USDT");
probe!("poloniex", ccxt_pro::Poloniex, "BTC/USDT");
probe!("toobit", ccxt_pro::Toobit, "BTC/USDT");
probe!("upbit", ccxt_pro::Upbit, "BTC/KRW");
probe!("whitebit", ccxt_pro::Whitebit, "BTC/USDT");
probe!("woo", ccxt_pro::Woo, "BTC/USDT");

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
