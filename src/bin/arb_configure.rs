use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs,
    io::{BufRead, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

const PAGE: &str = include_str!("../../web/setup.html");
const VENUES: &[&str] = &[
    "binance","bybit","bitstamp","coinjar","bitget","coinbase","okx","kraken",
    "mexc","gate","kucoin","cryptocom","btcmarkets","bingx","bitfinex","bitrue",
    "bitvavo","lbank","phemex","poloniex","toobit","upbit","whitebit",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SetupConfig {
    schema_version: u32,
    exchanges: Vec<String>,
    assets: Vec<String>,
    #[serde(default = "spot")]
    market_type: String,
    #[serde(default)]
    rest_discovery: bool,
    #[serde(default)]
    transfer_scan: bool,
}
fn spot() -> String { "spot".into() }

fn response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> Result<()> {
    write!(stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len())?;
    stream.write_all(body)?;
    Ok(())
}
fn json_response(stream: &mut TcpStream, status: &str, value: &serde_json::Value) -> Result<()> {
    response(stream, status, "application/json; charset=utf-8", &serde_json::to_vec(value)?)
}
fn read_request(stream: &mut TcpStream) -> Result<(String, String, Vec<u8>)> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        if header.len() >= 16 * 1024 { bail!("HTTP headers too large"); }
        if stream.read(&mut byte)? == 0 { bail!("connection closed before headers"); }
        header.push(byte[0]);
    }
    let header_text = String::from_utf8(header)?;
    let mut lines = header_text.split("\r\n");
    let mut request_line = lines.next().context("missing request line")?.split_whitespace();
    let method = request_line.next().unwrap_or("").to_string();
    let path = request_line.next().unwrap_or("").to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().context("invalid Content-Length")?;
            }
        }
    }
    if content_length > 1024 * 1024 { bail!("request body too large"); }
    let mut body = vec![0; content_length];
    stream.read_exact(&mut body)?;
    Ok((method, path, body))
}
fn config_path(root: &Path) -> PathBuf { root.join("config/setup.json") }
fn read_config(root: &Path) -> Result<SetupConfig> {
    let path = config_path(root);
    if path.exists() {
        return Ok(serde_json::from_slice(&fs::read(&path)?).context("invalid config/setup.json")?);
    }
    let example = root.join("config/setup.example.json");
    Ok(serde_json::from_slice(&fs::read(&example).context("read config/setup.example.json")?)?)
}
fn normalize_venue(value: &str) -> String {
    let lower = value.trim().to_ascii_lowercase();
    match lower.as_str() { "gate.io" => "gate".into(), "coinbase exchange" => "coinbase".into(), "crypto.com" => "cryptocom".into(), "btc markets" => "btcmarkets".into(), "coinjar exchange" => "coinjar".into(), _ => lower.chars().filter(|c| c.is_ascii_alphanumeric()).collect() }
}
fn discovered_catalogue(root: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let path = root.join("normalized_market_data/markets.jsonl");
    if !path.exists() {
        // The first run must allow selection before the supervisor downloads
        // and normalises the exchange catalogues.
        return Ok((VENUES.iter().map(|venue| (*venue).to_string()).collect(), Vec::new()));
    }
    let file = fs::File::open(&path).with_context(|| format!("open discovered market catalogue {}", path.display()))?;
    let mut venues = std::collections::BTreeSet::new();
    let mut assets = std::collections::BTreeSet::new();
    for (line_no, line) in std::io::BufReader::new(file).lines().enumerate() {
        let line = line?; if line.trim().is_empty() { continue; }
        let row: serde_json::Value = serde_json::from_str(&line).with_context(|| format!("decode market catalogue line {}", line_no + 1))?;
        if row.get("tradable").and_then(serde_json::Value::as_bool) == Some(false) { continue; }
        let kind = row.get("market_type").or_else(|| row.get("type")).and_then(serde_json::Value::as_str).unwrap_or("spot");
        if !kind.eq_ignore_ascii_case("spot") { continue; }
        if let Some(v) = row.get("exchange").or_else(|| row.get("venue")).and_then(serde_json::Value::as_str) { if !v.trim().is_empty() { venues.insert(normalize_venue(v)); } }
        for key in ["base", "base_asset_code", "base_asset", "quote", "quote_asset_code", "quote_asset"] {
            if let Some(a) = row.get(key).and_then(serde_json::Value::as_str) { let a=a.trim().to_ascii_uppercase(); if !a.is_empty() && a.len() <= 24 && a.chars().all(|c| c.is_ascii_alphanumeric()) { assets.insert(a); } }
        }
    }
    Ok((venues.into_iter().collect(), assets.into_iter().collect()))
}
fn save_config(root: &Path, config: &SetupConfig) -> Result<()> {
    if config.schema_version != 1 { bail!("unsupported setup schema version"); }
    if config.market_type != "spot" { bail!("only spot markets are supported"); }
    if config.exchanges.is_empty() || config.assets.is_empty() {
        bail!("select at least one exchange and one asset");
    }
    let (discovered_venues, _) = discovered_catalogue(root)?;
    for venue in &config.exchanges {
        if !discovered_venues.contains(&normalize_venue(venue)) && !VENUES.contains(&venue.as_str()) { bail!("exchange is not in the discovered catalogue: {venue}"); }
    }
    for asset in &config.assets {
        if asset.is_empty() || asset.len() > 24 ||
            !asset.chars().all(|c| c.is_ascii_alphanumeric()) {
            bail!("invalid asset symbol: {asset}");
        }
    }
    let path = config_path(root);
    fs::create_dir_all(path.parent().context("config path has no parent")?)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(config)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}
fn handle(mut stream: TcpStream, root: &Path) -> Result<()> {
    let request = read_request(&mut stream);
    let (method, path, body) = match request {
        Ok(v) => v,
        Err(e) => {
            let _ = json_response(&mut stream, "400 Bad Request", &serde_json::json!({"error":e.to_string()}));
            return Ok(());
        }
    };
    match (method.as_str(), path.as_str()) {
        ("GET", "/") | ("GET", "/setup") => response(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE.as_bytes())?,
        ("GET", "/api/catalogue") => match discovered_catalogue(root) {
            Ok((venues, assets)) => json_response(&mut stream, "200 OK", &serde_json::json!({"exchanges":venues,"assets":assets}))?,
            Err(e) => json_response(&mut stream, "500 Internal Server Error", &serde_json::json!({"error":e.to_string()}))?,
        },
        ("GET", "/api/config") => match read_config(root) {
            Ok(c) => json_response(&mut stream, "200 OK", &serde_json::to_value(c)?)?,
            Err(e) => json_response(&mut stream, "500 Internal Server Error", &serde_json::json!({"error":e.to_string()}))?,
        },
        ("POST", "/api/config") => match serde_json::from_slice::<SetupConfig>(&body)
            .context("invalid setup JSON").and_then(|c| { save_config(root, &c)?; Ok(c) }) {
            Ok(c) => json_response(&mut stream, "200 OK", &serde_json::json!({"saved":true,"config":c}))?,
            Err(e) => json_response(&mut stream, "400 Bad Request", &serde_json::json!({"error":e.to_string()}))?,
        },
        _ => json_response(&mut stream, "404 Not Found", &serde_json::json!({"error":"not found"}))?,
    }
    Ok(())
}
fn main() -> Result<()> {
    let root = PathBuf::from(env::var("ARB_CONFIG_ROOT").unwrap_or_else(|_| ".".into()));
    let listener = TcpListener::bind("127.0.0.1:8765")
        .context("could not start setup page on 127.0.0.1:8765")?;
    println!("Arbitrage setup page: http://127.0.0.1:8765");
    println!("Select exchanges and assets, then save. Press Ctrl-C to stop.");
    for connection in listener.incoming() {
        match connection {
            Ok(stream) => {
                let root = root.clone();
                thread::spawn(move || { if let Err(e) = handle(stream, &root) { eprintln!("setup request: {e:#}"); } });
            }
            Err(e) => eprintln!("setup connection: {e}"),
        }
    }
    Ok(())
}
