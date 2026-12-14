use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::timeout;
use tokio_tungstenite::{connect_async, tungstenite::Message};

struct Exchange {
    name: &'static str,
    endpoint: &'static str,
}

struct ResultRow {
    name: String,
    endpoint: String,
    connected: bool,
    handshake_ms: u128,
    http_status: String,
    frames: usize,
    bytes: usize,
    error: String,
}

const EXCHANGES: &[Exchange] = &[
    Exchange {
        name: "Binance",
        endpoint: "wss://stream.binance.com:9443/ws",
    },
    Exchange {
        name: "Bybit",
        endpoint: "wss://stream.bybit.com/v5/public/spot",
    },
    Exchange {
        name: "Bitstamp",
        endpoint: "wss://ws.bitstamp.net",
    },
    Exchange {
        name: "CoinJar",
        endpoint: "wss://feed.exchange.coinjar.com/socket/websocket",
    },
    Exchange {
        name: "Bitget",
        endpoint: "wss://ws.bitget.com/v2/ws/public",
    },
    Exchange {
        name: "Coinbase",
        endpoint: "wss://advanced-trade-ws.coinbase.com",
    },
    Exchange {
        name: "OKX",
        endpoint: "wss://ws.okx.com:8443/ws/v5/public",
    },
    Exchange {
        name: "Kraken",
        endpoint: "wss://ws.kraken.com/v2",
    },
    Exchange {
        name: "MEXC",
        endpoint: "wss://wbs-api.mexc.com/ws",
    },
    Exchange {
        name: "Gate.io",
        endpoint: "wss://api.gateio.ws/ws/v4/",
    },
    Exchange {
        name: "Crypto.com",
        endpoint: "wss://stream.crypto.com/exchange/v1/market",
    },
    Exchange {
        name: "BTC Markets",
        endpoint: "wss://socket.btcmarkets.net/v2",
    },
    Exchange {
        name: "KuCoin",
        endpoint: "DYNAMIC_TOKEN",
    },
];

async fn kucoin_url() -> Result<String> {
    let client = reqwest::Client::new();

    let response = client
        .post("https://api.kucoin.com/api/v1/bullet-public")
        .send()
        .await?
        .error_for_status()?;

    let data: serde_json::Value = response.json().await?;

    let token = data["data"]["token"]
        .as_str()
        .context("KuCoin token missing")?;

    let server = data["data"]["instanceServers"][0]["endpoint"]
        .as_str()
        .context("KuCoin endpoint missing")?;

    let connect_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .to_string();

    let mut url = reqwest::Url::parse(server)?;

    url.query_pairs_mut()
        .append_pair("token", token)
        .append_pair("connectId", &connect_id);

    Ok(url.to_string())
}

async fn probe(exchange: &Exchange) -> ResultRow {
    let mut row = ResultRow {
        name: exchange.name.to_string(),
        endpoint: exchange.endpoint.to_string(),
        connected: false,
        handshake_ms: 0,
        http_status: String::new(),
        frames: 0,
        bytes: 0,
        error: String::new(),
    };

    let url = if exchange.name == "KuCoin" {
        match timeout(Duration::from_secs(15), kucoin_url()).await {
            Ok(Ok(url)) => url,
            Ok(Err(e)) => {
                row.error = format!("Token request: {e:#}");
                return row;
            }
            Err(_) => {
                row.error = "Token request timed out".into();
                return row;
            }
        }
    } else {
        exchange.endpoint.to_string()
    };

    let started = Instant::now();

    let connection = timeout(Duration::from_secs(12), connect_async(url.as_str())).await;

    let (mut socket, response) = match connection {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => {
            row.error = format!("WebSocket: {e}");
            return row;
        }
        Err(_) => {
            row.error = "Connection timed out".into();
            return row;
        }
    };

    row.connected = true;
    row.handshake_ms = started.elapsed().as_millis();
    row.http_status = response.status().as_u16().to_string();

    let deadline = Instant::now() + Duration::from_secs(4);

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());

        if remaining.is_zero() {
            break;
        }

        match timeout(remaining, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                row.frames += 1;
                row.bytes += text.len();
            }
            Ok(Some(Ok(Message::Binary(data)))) => {
                row.frames += 1;
                row.bytes += data.len();
            }
            Ok(Some(Ok(Message::Ping(data)))) => {
                let _ = socket.send(Message::Pong(data)).await;
            }
            Ok(Some(Ok(Message::Pong(_)))) => {
                row.frames += 1;
            }
            Ok(Some(Ok(Message::Close(_)))) => {
                row.error = "Server closed connection".into();
                break;
            }
            Ok(Some(Err(e))) => {
                row.error = format!("Receive error: {e}");
                break;
            }
            Ok(None) => {
                row.error = "Connection ended".into();
                break;
            }
            Err(_) => break,
            _ => {}
        }
    }

    let _ = socket.close(None).await;
    row
}

fn csv_field(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

#[tokio::main]
async fn main() -> Result<()> {
    println!("\nARBITRAGE WEBSOCKET CONNECTION TEST\n");

    let mut results = Vec::new();

    for exchange in EXCHANGES {
        print!("{:<15} ", exchange.name);

        let result = probe(exchange).await;

        if result.connected {
            println!(
                "CONNECTED {} ms HTTP {} frames {}",
                result.handshake_ms, result.http_status, result.frames
            );
        } else {
            println!("FAILED: {}", result.error);
        }

        results.push(result);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();

    let filename = format!("diagnostics/ws_probe_{timestamp}.csv");

    let mut csv =
        String::from("exchange,endpoint,connected,handshake_ms,http_status,frames,bytes,error\n");

    for r in &results {
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{}\n",
            csv_field(&r.name),
            csv_field(&r.endpoint),
            r.connected,
            r.handshake_ms,
            csv_field(&r.http_status),
            r.frames,
            r.bytes,
            csv_field(&r.error),
        ));
    }

    std::fs::write(&filename, csv)?;

    println!("\nResults saved to: {filename}");
    println!(
        "Connected: {}/{}",
        results.iter().filter(|r| r.connected).count(),
        results.len()
    );

    Ok(())
}
