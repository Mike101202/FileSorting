//! On-demand fresh CCXT REST order-book reads for PaperTrade.
//!
//! Each selected venue gets one long-lived public CCXT client. Market metadata
//! is loaded before opportunities are scanned; bounce requests then call
//! fetch_order_book directly, bypassing the collector's cached feed snapshots.
use ccxt::{Config, ExchangeVisitor, Params, TypedExchange};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BounceRequest {
    pub request_id: String,
    pub opportunity_id: String,
    pub stage: String,
    pub venue: String,
    /// CCXT unified spot symbol, e.g. BTC/USDT (not the exchange-native market ID).
    pub symbol: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BounceResponse {
    pub request_id: String,
    pub opportunity_id: String,
    pub stage: String,
    pub venue: String,
    pub symbol: String,
    pub request_started_at_ms: i64,
    pub received_at_ms: i64,
    pub request_latency_ms: u64,
    pub bids: Vec<[f64; 2]>,
    pub asks: Vec<[f64; 2]>,
    pub error: Option<String>,
}

struct VenueVisitor {
    requests: mpsc::Receiver<BounceRequest>,
    responses: mpsc::UnboundedSender<BounceResponse>,
}

impl ExchangeVisitor for VenueVisitor {
    type Output = ccxt::Result<()>;

    fn visit<E: TypedExchange + 'static>(self, mut exchange: E) -> impl std::future::Future<Output = Self::Output> + Send {
        async move {
            // One bootstrap per selected venue, not once per bounce.
            exchange.load_markets(false, ()).await?;
            let mut requests = self.requests;
            while let Some(request) = requests.recv().await {
                let started_at_ms = Utc::now().timestamp_millis();
                let started = Instant::now();
                let result = exchange.fetch_order_book(&request.symbol, Some(20), Params::none()).await;
                let request_latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                let received_at_ms = Utc::now().timestamp_millis();
                let (bids, asks, error) = match result {
                    Ok(book) => (book.bids, book.asks, None),
                    Err(error) => (Vec::new(), Vec::new(), Some(error.to_string())),
                };
                let response = BounceResponse {
                    request_id: request.request_id,
                    opportunity_id: request.opportunity_id,
                    stage: request.stage,
                    venue: request.venue,
                    symbol: request.symbol,
                    request_started_at_ms: started_at_ms,
                    received_at_ms,
                    request_latency_ms,
                    bids,
                    asks,
                    error,
                };
                // The request result is still written if Explorer has stopped waiting.
                let _ = self.responses.send(response);
            }
            Ok(())
        }
    }
}

#[derive(Deserialize)]
struct CoinJarBook {
    bids: Vec<[String; 2]>,
    asks: Vec<[String; 2]>,
}

fn coinjar_product_id(symbol: &str) -> Result<String, String> {
    let product_id = symbol.replace('/', "").to_ascii_uppercase();
    if product_id.is_empty() || !product_id.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return Err(format!("invalid CoinJar product symbol: {symbol}"));
    }
    Ok(product_id)
}

/// CoinJar is not included in the pinned CCXT Rust feature set, so use its
/// documented unauthenticated public Data API with one persistent HTTP client.
async fn run_coinjar_worker(
    mut requests: mpsc::Receiver<BounceRequest>,
    responses: mpsc::UnboundedSender<BounceResponse>,
) {
    let client = reqwest::Client::new();
    while let Some(request) = requests.recv().await {
        let request_started_at_ms = Utc::now().timestamp_millis();
        let started = Instant::now();
        let result: Result<CoinJarBook, String> = async {
            let product_id = coinjar_product_id(&request.symbol)?;
            let url = format!("https://data.exchange.coinjar.com/products/{product_id}/book?level=2");
            let response = client.get(url).send().await.map_err(|error| error.to_string())?
                .error_for_status().map_err(|error| error.to_string())?;
            response.json::<CoinJarBook>().await.map_err(|error| error.to_string())
        }.await;
        let request_latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let received_at_ms = Utc::now().timestamp_millis();
        let (bids, asks, error) = match result {
            Ok(book) => {
                let bids = book.bids.into_iter().filter_map(|[price, amount]| {
                    Some([price.parse::<f64>().ok()?, amount.parse::<f64>().ok()?])
                }).collect();
                let asks = book.asks.into_iter().filter_map(|[price, amount]| {
                    Some([price.parse::<f64>().ok()?, amount.parse::<f64>().ok()?])
                }).collect();
                (bids, asks, None)
            }
            Err(error) => (Vec::new(), Vec::new(), Some(error)),
        };
        let _ = responses.send(BounceResponse {
            request_id: request.request_id,
            opportunity_id: request.opportunity_id,
            stage: request.stage,
            venue: request.venue,
            symbol: request.symbol,
            request_started_at_ms,
            received_at_ms,
            request_latency_ms,
            bids,
            asks,
            error,
        });
    }
}

#[derive(Deserialize)]
struct SavedExplorerConfig {
    venues: Vec<String>,
}

async fn write_response(root: &Path, response: &BounceResponse) -> std::io::Result<()> {
    let directory = root.join("papertrade/responses");
    tokio::fs::create_dir_all(&directory).await?;
    let final_path = directory.join(format!("{}.json", response.request_id));
    let temporary_path = directory.join(format!("{}.json.tmp", response.request_id));
    let bytes = serde_json::to_vec(response)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    tokio::fs::write(&temporary_path, bytes).await?;
    tokio::fs::rename(temporary_path, final_path).await
}

async fn write_error_response(root: &Path, request: &BounceRequest, message: String) {
    let now = Utc::now().timestamp_millis();
    let response = BounceResponse {
        request_id: request.request_id.clone(),
        opportunity_id: request.opportunity_id.clone(),
        stage: request.stage.clone(),
        venue: request.venue.clone(),
        symbol: request.symbol.clone(),
        request_started_at_ms: now,
        received_at_ms: now,
        request_latency_ms: 0,
        bids: Vec::new(),
        asks: Vec::new(),
        error: Some(message),
    };
    if let Err(error) = write_response(root, &response).await {
        eprintln!("PaperTrade could not persist failed bounce response: {error}");
    }
}

/// Start the file bridge used by the separate Explorer process. The collector
/// owns the CCXT clients; Explorer only places request files and reads responses.
pub fn launch_ccxt_bounce_bridge(output_root: PathBuf) -> JoinHandle<()> {
    tokio::spawn(async move {
        let request_dir = output_root.join("papertrade/requests");
        let processing_dir = output_root.join("papertrade/processing");
        if let Err(error) = tokio::fs::create_dir_all(&request_dir).await
            .and_then(|_| Ok(()))
        {
            eprintln!("PaperTrade request directory unavailable: {error}");
            return;
        }
        if let Err(error) = tokio::fs::create_dir_all(&processing_dir).await {
            eprintln!("PaperTrade processing directory unavailable: {error}");
            return;
        }

        let (response_tx, mut response_rx) = mpsc::unbounded_channel::<BounceResponse>();
        let mut venue_senders = BTreeMap::<String, mpsc::Sender<BounceRequest>>::new();
        let mut config_tick = tokio::time::interval(std::time::Duration::from_secs(1));
        let mut scan_tick = tokio::time::interval(std::time::Duration::from_millis(5));
        config_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        scan_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = config_tick.tick() => {
                    let config_path = output_root.join("setup/explorer_config.json");
                    if let Ok(bytes) = tokio::fs::read(&config_path).await {
                        if let Ok(config) = serde_json::from_slice::<SavedExplorerConfig>(&bytes) {
                            for venue in config.venues {
                                let venue = venue.trim().to_ascii_lowercase();
                                if venue.is_empty() || venue_senders.contains_key(&venue) { continue; }
                                let (request_tx, request_rx) = mpsc::channel::<BounceRequest>(128);
                                venue_senders.insert(venue.clone(), request_tx);
                                let worker_responses = response_tx.clone();
                                if venue == "coinjar" {
                                    tokio::spawn(run_coinjar_worker(request_rx, worker_responses));
                                } else {
                                    let visitor = VenueVisitor {
                                        requests: request_rx,
                                        responses: worker_responses,
                                    };
                                    tokio::spawn(async move {
                                        let config = Config::new()
                                            .enable_rate_limit(true)
                                            .timeout_ms(5_000);
                                        match ccxt::exchanges::with_exchange_config(&venue, config, visitor).await {
                                            Some(Ok(())) => {}
                                            Some(Err(error)) => eprintln!("PaperTrade CCXT worker {venue} stopped: {error}"),
                                            None => eprintln!("PaperTrade CCXT worker unsupported venue: {venue}"),
                                        }
                                    });
                                }
                            }
                        }
                    }
                }
                Some(response) = response_rx.recv() => {
                    if let Err(error) = write_response(&output_root, &response).await {
                        eprintln!("PaperTrade response write failed for {}: {error}", response.request_id);
                    }
                }
                _ = scan_tick.tick() => {
                    let mut entries = match tokio::fs::read_dir(&request_dir).await {
                        Ok(entries) => entries,
                        Err(error) => {
                            eprintln!("PaperTrade request scan failed: {error}");
                            continue;
                        }
                    };
                    while let Ok(Some(entry)) = entries.next_entry().await {
                        let source = entry.path();
                        if source.extension().and_then(|value| value.to_str()) != Some("json") {
                            continue;
                        }
                        let Some(name) = source.file_name() else { continue; };
                        let claimed = processing_dir.join(name);
                        if tokio::fs::rename(&source, &claimed).await.is_err() {
                            continue;
                        }
                        let request = match tokio::fs::read(&claimed).await
                            .ok()
                            .and_then(|bytes| serde_json::from_slice::<BounceRequest>(&bytes).ok()) {
                            Some(request) => request,
                            None => {
                                let _ = tokio::fs::remove_file(&claimed).await;
                                continue;
                            }
                        };
                        let sent = venue_senders.get(&request.venue)
                            .is_some_and(|sender| sender.try_send(request.clone()).is_ok());
                        if !sent {
                            write_error_response(
                                &output_root,
                                &request,
                                format!("No ready PaperTrade CCXT worker for venue {}", request.venue),
                            ).await;
                        }
                        let _ = tokio::fs::remove_file(&claimed).await;
                    }
                }
            }
        }
    })
}


#[cfg(test)]
mod coinjar_tests {
    use super::*;

    #[test]
    fn coinjar_symbol_is_converted_to_public_data_product_id() {
        assert_eq!(coinjar_product_id("BTC/AUD").unwrap(), "BTCAUD");
        assert_eq!(coinjar_product_id("ETH/GBP").unwrap(), "ETHGBP");
        assert!(coinjar_product_id("BTC/AUD?bad").is_err());
    }
}
