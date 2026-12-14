use anyhow::Result;
use ccxt_pro::{Binance, ExchangeRuntime, Params};
use std::time::Instant;
use tokio::time::{timeout, Duration};

#[tokio::main]
async fn main() -> Result<()> {
    println!("CCXT PRO - BINANCE ORDER BOOK TEST");

    let mut exchange = Binance::new(None);

    println!("Loading Binance markets...");
    let started = Instant::now();

    let markets = exchange.load_markets(false, ()).await?;

    println!(
        "Loaded {} markets in {:.2}s",
        markets.len(),
        started.elapsed().as_secs_f64()
    );

    let symbol = "BTC/USDT";

    println!("Starting WebSocket subscription: {symbol}");

    for count in 1..=10 {
        let started = Instant::now();

        match timeout(
            Duration::from_secs(15),
            exchange.watch_order_book(symbol, Some(10), Params::none()),
        )
        .await
        {
            Ok(Ok(book)) => {
                println!("\nUPDATE {count}");
                println!(
                    "Received in: {:.2} ms",
                    started.elapsed().as_secs_f64() * 1000.0
                );
                println!("{:#?}", book);
            }
            Ok(Err(error)) => {
                eprintln!("Exchange error: {error}");
                break;
            }
            Err(_) => {
                eprintln!("Timed out waiting for order book update");
                break;
            }
        }
    }

    println!("\nTest complete.");
    Ok(())
}
