use anyhow::{Context, Result};
use serde_json::json;
use std::{
    collections::VecDeque,
    env,
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime},
};

const PAGE: &str = include_str!("../../web/control.html");
const SETUP_PAGE: &str = include_str!("../../web/setup.html");

struct NetworkStatus {
    target: String,
    samples: VecDeque<Option<f64>>,
    last_rtt_ms: Option<f64>,
    last_probe_epoch: Option<u64>,
    last_success_epoch: Option<u64>,
    consecutive_failures: u64,
    outage_started_epoch: Option<u64>,
    last_error: Option<String>,
}

impl NetworkStatus {
    fn new(target: String) -> Self {
        Self { target, samples: VecDeque::with_capacity(60), last_rtt_ms: None,
            last_probe_epoch: None, last_success_epoch: None, consecutive_failures: 0,
            outage_started_epoch: None, last_error: None }
    }

    fn record(&mut self, result: std::result::Result<f64, String>) {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default().as_secs();
        self.last_probe_epoch = Some(now);
        match result {
            Ok(ms) => {
                self.last_rtt_ms = Some(ms);
                self.last_success_epoch = Some(now);
                self.consecutive_failures = 0;
                self.outage_started_epoch = None;
                self.last_error = None;
                self.samples.push_back(Some(ms));
            }
            Err(error) => {
                self.consecutive_failures += 1;
                if self.outage_started_epoch.is_none() { self.outage_started_epoch = Some(now); }
                self.last_error = Some(error);
                self.samples.push_back(None);
            }
        }
        while self.samples.len() > 60 { self.samples.pop_front(); }
    }

    fn json(&self) -> serde_json::Value {
        let mut successful: Vec<f64> = self.samples.iter().filter_map(|v| *v).collect();
        successful.sort_by(|a, b| a.total_cmp(b));
        let avg = if successful.is_empty() { None } else {
            Some(successful.iter().sum::<f64>() / successful.len() as f64)
        };
        let min = successful.first().copied();
        let max = successful.last().copied();
        let jitter = self.samples.iter().filter_map(|v| *v).collect::<Vec<_>>()
            .windows(2).map(|pair| (pair[1] - pair[0]).abs()).collect::<Vec<_>>();
        let jitter_ms = if jitter.is_empty() { None } else {
            Some(jitter.iter().sum::<f64>() / jitter.len() as f64)
        };
        let failures = self.samples.iter().filter(|v| v.is_none()).count();
        let loss = if self.samples.is_empty() { 0.0 } else {
            failures as f64 * 100.0 / self.samples.len() as f64
        };
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default().as_secs();
        json!({
            "target": self.target,
            "state": if self.last_probe_epoch.is_none() { "starting" } else if self.consecutive_failures == 0 { "online" } else { "offline" },
            "last_rtt_ms": self.last_rtt_ms,
            "average_rtt_ms": avg,
            "min_rtt_ms": min,
            "max_rtt_ms": max,
            "jitter_ms": jitter_ms,
            "packet_loss_pct": loss,
            "samples": self.samples.len(),
            "consecutive_failures": self.consecutive_failures,
            "outage_seconds": self.outage_started_epoch.map(|start| now.saturating_sub(start)),
            "last_probe_epoch": self.last_probe_epoch,
            "last_success_epoch": self.last_success_epoch,
            "last_error": self.last_error
        })
    }
}

fn ping_once(target: &str) -> std::result::Result<f64, String> {
    let output = Command::new("ping")
        .args(["-n", "-c", "1", "-W", "2", target])
        .output()
        .map_err(|e| format!("could not run ping: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(if stderr.trim().is_empty() { "no ping reply".into() } else { stderr.trim().to_string() });
    }
    for token in stdout.split_whitespace() {
        if let Some(value) = token.strip_prefix("time=") {
            if let Ok(ms) = value.trim_end_matches("ms").parse::<f64>() { return Ok(ms); }
        }
        if let Some(value) = token.strip_prefix("time<") {
            if let Ok(ms) = value.trim_end_matches("ms").parse::<f64>() { return Ok(ms / 2.0); }
        }
    }
    Err("ping succeeded but RTT was not present in output".into())
}

fn start_network_monitor(status: Arc<Mutex<NetworkStatus>>, output_path: PathBuf) {
    thread::spawn(move || loop {
        let target = match status.lock() {
            Ok(state) => state.target.clone(),
            Err(_) => return,
        };
        let result = ping_once(&target);
        let snapshot = if let Ok(mut state) = status.lock() {
            state.record(result);
            state.json()
        } else { return; };
        if let Some(parent) = output_path.parent() { let _ = fs::create_dir_all(parent); }
        let temporary = output_path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec(&snapshot) {
            if fs::write(&temporary, bytes).is_ok() { let _ = fs::rename(&temporary, &output_path); }
        }
        thread::sleep(Duration::from_secs(5));
    });
}

struct Controller {
    root: PathBuf,
    engine: Option<Child>,
    collector: Option<Child>,
    explorer: Option<Child>,
    configure: Option<Child>,
    started_at: Option<SystemTime>,
    last_exit: Option<String>,
    network: Arc<Mutex<NetworkStatus>>,
    explorer_only: bool,
}

fn executable(name: &str) -> Result<PathBuf> {
    let current = env::current_exe().context("locate control executable")?;
    let dir = current.parent().context("control executable has no parent")?;
    Ok(dir.join(if cfg!(windows) { format!("{name}.exe") } else { name.into() }))
}

fn spawn_logged(root: &Path, name: &str, args: &[String], log_name: &str, envs: &[(&str, &str)]) -> Result<Child> {
    let path = executable(name)?;
    if !path.is_file() {
        anyhow::bail!("{name} executable not found at {}; build all binaries with cargo build --release --bins", path.display());
    }
    let log_path = root.join("data/logs").join(log_name);
    fs::create_dir_all(log_path.parent().context("log path has no parent")?)?;
    let log = OpenOptions::new().create(true).append(true).open(&log_path)?;
    let error_log = log.try_clone()?;
    let mut command = Command::new(path);
    command.args(args).current_dir(root)
        .stdin(Stdio::null()).stdout(Stdio::from(log)).stderr(Stdio::from(error_log));
    for (key, value) in envs { command.env(key, value); }
    command.spawn().with_context(|| format!("start {name}"))
}

fn stop_child(slot: &mut Option<Child>, label: &str, last_exit: &mut Option<String>) -> Result<()> {
    if let Some(mut child) = slot.take() {
        let status = terminate_child(&mut child).with_context(|| format!("stop {label}"))?;
        *last_exit = Some(format!("{label}: {status}"));
    }
    Ok(())
}

impl Controller {
    fn refresh(&mut self) -> Result<()> {
        for (label, slot) in [
            ("engine", &mut self.engine),
            ("collector", &mut self.collector),
            ("explorer", &mut self.explorer),
            ("setup", &mut self.configure),
        ] {
            if let Some(child) = slot.as_mut() {
                if let Some(status) = child.try_wait()? {
                    self.last_exit = Some(format!("{label}: {status}"));
                    *slot = None;
                }
            }
        }
        Ok(())
    }

    fn start_explorer_only(&mut self) -> Result<()> {
        self.refresh()?;
        if self.engine.is_some() || self.collector.is_some() || self.explorer.is_some() {
            anyhow::bail!("Stop the current system before starting Explorer independently");
        }

        // Prepare the selected live-market universe exactly as the full-system
        // launcher does, but do not start the execution engine.
        let logs = self.root.join("data/logs");
        fs::create_dir_all(&logs)?;
        let catalogue_log = OpenOptions::new().create(true).append(true)
            .open(logs.join("arb_catalogue.log"))?;
        let catalogue_error_log = catalogue_log.try_clone()?;
        let catalogue = executable("arb_catalogue")?;
        let catalogue_status = Command::new(catalogue)
            .current_dir(&self.root).env("ARB_DATA_DIR", &self.root)
            .stdin(Stdio::null()).stdout(Stdio::from(catalogue_log))
            .stderr(Stdio::from(catalogue_error_log)).status()
            .context("run public exchange catalogue collection and normalisation")?;
        if !catalogue_status.success() {
            anyhow::bail!("market catalogue collection/normalisation failed (status {catalogue_status}); inspect data/logs/arb_catalogue.log");
        }
        let market_catalogue = self.root.join("normalized_market_data/markets.jsonl");
        let asset_registry = self.root.join("normalized_market_data/exchange_asset_registry.jsonl");
        if !market_catalogue.is_file() || !asset_registry.is_file() {
            anyhow::bail!("catalogue stage did not produce normalized markets and asset registry");
        }
        let setup = executable("arb_setup")?;
        let output = Command::new(setup).current_dir(&self.root)
            .env("ARB_DATA_DIR", &self.root).output()
            .context("run market selection builder")?;
        let selected = self.root.join("data/setup/selected_markets.jsonl");
        // Explorer is a selector/research service as well as a live scanner.
        // If the current saved filters produce no verified feed markets, still
        // launch the service: it can populate selectors from the verified master
        // catalogue. Do not start a collector with an empty/invalid market file.
        let selected_ready = output.status.success()
            && selected.is_file()
            && fs::metadata(&selected).map(|m| m.len() > 0).unwrap_or(false);
        if !selected_ready {
            eprintln!("Explorer-only: selected live-market feed unavailable; starting selector service from verified master catalogue. Setup output: {}", String::from_utf8_lossy(&output.stderr));
        }
        let data_dir = self.root.join("data");
        fs::create_dir_all(&data_dir)?;
        OpenOptions::new().create(true).append(true).open(data_dir.join("live_books.jsonl"))?;
        let feed_dir = data_dir.to_string_lossy().to_string();
        if selected_ready {
            let selected_arg = selected.to_string_lossy().to_string();
            let assets_arg = asset_registry.to_string_lossy().to_string();
            let setup_config: serde_json::Value = serde_json::from_slice(
                &fs::read(self.root.join("config/setup.json")).context("read saved setup configuration")?
            ).context("decode saved setup configuration")?;
            let rest_discovery = if setup_config.get("rest_discovery")
                .and_then(serde_json::Value::as_bool).unwrap_or(false) { "1" } else { "0" };
            self.collector = Some(spawn_logged(&self.root, "market_collector",
                &[selected_arg, assets_arg], "market_collector.log",
                &[("ARB_FEED_DATA_DIR", &feed_dir), ("ARB_ENABLE_REST_DISCOVERY", rest_discovery)])?);
        }
        match spawn_logged(&self.root, "explorer", &[], "explorer.log",
            &[("ARB_FEED_DATA_DIR", &feed_dir)]) {
            Ok(child) => self.explorer = Some(child),
            Err(error) => {
                let _ = stop_child(&mut self.collector, "collector", &mut self.last_exit);
                return Err(error);
            }
        }
        self.explorer_only = true;
        self.started_at = Some(SystemTime::now());
        self.last_exit = None;
        Ok(())
    }

    fn stop_explorer_only(&mut self) -> Result<()> {
        self.refresh()?;
        if !self.explorer_only {
            anyhow::bail!("Explorer was not started in independent mode");
        }
        stop_child(&mut self.explorer, "explorer", &mut self.last_exit)?;
        stop_child(&mut self.collector, "collector", &mut self.last_exit)?;
        self.explorer_only = false;
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        self.refresh()?;
        if self.engine.is_some() || self.collector.is_some() || self.explorer.is_some() {
            anyhow::bail!("system is already running");
        }

        // Build the public market catalogue from the saved exchange selection.
        // This makes a fresh checkout usable from the single control program:
        // no manual catalogue/normalisation command is required first.
        let logs = self.root.join("data/logs");
        fs::create_dir_all(&logs)?;
        let catalogue_log = OpenOptions::new().create(true).append(true)
            .open(logs.join("arb_catalogue.log"))?;
        let catalogue_error_log = catalogue_log.try_clone()?;
        let catalogue = executable("arb_catalogue")?;
        let catalogue_status = Command::new(catalogue)
            .current_dir(&self.root)
            .env("ARB_DATA_DIR", &self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::from(catalogue_log))
            .stderr(Stdio::from(catalogue_error_log))
            .status()
            .context("run public exchange catalogue collection and normalisation")?;
        if !catalogue_status.success() {
            anyhow::bail!("market catalogue collection/normalisation failed (status {catalogue_status}); inspect data/logs/arb_catalogue.log and market_catalogues/download_report.json");
        }
        let market_catalogue = self.root.join("normalized_market_data/markets.jsonl");
        let asset_registry = self.root.join("normalized_market_data/exchange_asset_registry.jsonl");
        if !market_catalogue.is_file() || !asset_registry.is_file() {
            anyhow::bail!("catalogue stage did not produce both normalized markets and exchange asset registry");
        }

        // Apply the selected coin/exchange filters to the freshly normalised catalogue.
        let setup = executable("arb_setup")?;
        let output = Command::new(setup).current_dir(&self.root)
            .env("ARB_DATA_DIR", &self.root)
            .output()
            .context("run market selection builder")?;
        if !output.status.success() {
            anyhow::bail!("market selection failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        let selected = self.root.join("data/setup/selected_markets.jsonl");
        if !selected.is_file() || fs::metadata(&selected)?.len() == 0 {
            anyhow::bail!("market selection produced no selected markets");
        }

        let data_dir = self.root.join("data");
        fs::create_dir_all(&data_dir)?;
        // Explorer tails this file; create it before the collector is launched.
        OpenOptions::new().create(true).append(true).open(data_dir.join("live_books.jsonl"))?;

        let selected_arg = selected.to_string_lossy().to_string();
        let assets_arg = self.root.join("normalized_market_data/exchange_asset_registry.jsonl").to_string_lossy().to_string();
        let feed_dir = data_dir.to_string_lossy().to_string();
        let root = self.root.to_string_lossy().to_string();
        let setup_config: serde_json::Value = serde_json::from_slice(
            &fs::read(self.root.join("config/setup.json")).context("read saved setup configuration")?
        ).context("decode saved setup configuration")?;
        let rest_discovery = if setup_config.get("rest_discovery")
            .and_then(serde_json::Value::as_bool).unwrap_or(false) { "1" } else { "0" };
        let transfer_scan = if setup_config.get("transfer_scan")
            .and_then(serde_json::Value::as_bool).unwrap_or(false) { "1" } else { "0" };

        self.collector = Some(spawn_logged(&self.root, "market_collector",
            &[selected_arg, assets_arg], "market_collector.log",
            &[("ARB_FEED_DATA_DIR", &feed_dir), ("ARB_ENABLE_REST_DISCOVERY", rest_discovery)])?);

        // Low detection threshold for live-market testing; can be overridden when launching arb_control.
        let min_net_return_pct = env::var("ARB_MIN_NET_RETURN_PCT")
            .unwrap_or_else(|_| "0.01".to_string());
        match spawn_logged(&self.root, "arb_engine", &[], "arb_engine.log",
            &[("ARB_DATA_DIR", &root), ("ARB_ENABLE_BOOK_FEEDS", "0"),
              ("ARB_ENABLE_TRANSFER_SCAN", transfer_scan),
              ("ARB_MIN_NET_RETURN_PCT", &min_net_return_pct)]) {
            Ok(child) => self.engine = Some(child),
            Err(error) => {
                let _ = stop_child(&mut self.collector, "collector", &mut self.last_exit);
                return Err(error);
            }
        }

        match spawn_logged(&self.root, "explorer", &[], "explorer.log",
            &[("ARB_FEED_DATA_DIR", &feed_dir)]) {
            Ok(child) => self.explorer = Some(child),
            Err(error) => {
                let _ = stop_child(&mut self.engine, "engine", &mut self.last_exit);
                let _ = stop_child(&mut self.collector, "collector", &mut self.last_exit);
                return Err(error);
            }
        }
        self.started_at = Some(SystemTime::now());
        self.last_exit = None;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.refresh()?;
        let mut errors = Vec::new();
        for (label, slot) in [
            ("explorer", &mut self.explorer),
            ("engine", &mut self.engine),
            ("collector", &mut self.collector),
        ] {
            if let Err(error) = stop_child(slot, label, &mut self.last_exit) {
                errors.push(format!("{label}: {error}"));
            }
        }
        self.explorer_only = false;
        if errors.is_empty() { Ok(()) } else { anyhow::bail!(errors.join("; ")) }
    }

    fn status(&mut self) -> Result<serde_json::Value> {
        self.refresh()?;
        let engine = self.engine.is_some();
        let collector = self.collector.is_some();
        let explorer = self.explorer.is_some();
        let pid = self.engine.as_ref().map(Child::id);
        let uptime_seconds = self.started_at.and_then(|started| {
            SystemTime::now().duration_since(started).ok().map(|d| d.as_secs())
        });
        let direct = tail_jsonl(&self.root.join("data/opportunities/direct.jsonl"), 30);
        let cycles = tail_jsonl(&self.root.join("data/opportunities/cycles.jsonl"), 30);
        let multi_venue = tail_jsonl(&self.root.join("data/opportunities/multi_venue.jsonl"), 30);
        let network = self.network.lock().map_err(|_| anyhow::anyhow!("network monitor lock poisoned"))?.json();
        Ok(json!({
            "running": engine || collector || explorer, "fully_running": engine && collector && explorer,
            "engine_running": engine, "collector_running": collector, "explorer_running": explorer, "explorer_only": self.explorer_only,
            "pid": pid, "uptime_seconds": if engine { uptime_seconds } else { None },
            "last_exit": self.last_exit.clone(), "root": self.root.display().to_string(),
            "network": network,
            "catalogue_log": tail_text(&self.root.join("data/logs/arb_catalogue.log"), 8000),
            "engine_log": tail_text(&self.root.join("data/logs/arb_engine.log"), 12000),
            "collector_log": tail_text(&self.root.join("data/logs/market_collector.log"), 8000),
            "opportunities": { "direct": direct, "cycles": cycles, "multi_venue": multi_venue }
        }))
    }
}

#[cfg(unix)]
fn terminate_child(child: &mut Child) -> Result<ExitStatus> {
    let result = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    if result != 0 { return Err(std::io::Error::last_os_error()).context("send SIGTERM"); }
    child.wait().context("wait for process to stop")
}
#[cfg(windows)]
fn terminate_child(child: &mut Child) -> Result<ExitStatus> {
    child.kill().context("terminate process")?;
    child.wait().context("wait for process to stop")
}

fn tail_text(path: &Path, max_bytes: usize) -> String {
    let Ok(content) = fs::read_to_string(path) else { return String::new(); };
    let start = content.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&content.as_bytes()[start..]).into_owned()
}
fn tail_jsonl(path: &Path, limit: usize) -> Vec<serde_json::Value> {
    let Ok(content) = fs::read_to_string(path) else { return Vec::new(); };
    content.lines().rev().take(limit).filter_map(|line| serde_json::from_str(line).ok())
        .collect::<Vec<_>>().into_iter().rev().collect()
}
fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n", body.len())?;
    stream.write_all(body)?; Ok(())
}
fn json(stream: &mut TcpStream, status: &str, value: serde_json::Value) -> Result<()> {
    respond(stream, status, "application/json; charset=utf-8", &serde_json::to_vec(&value)?)
}
fn proxy_setup(stream: &mut TcpStream, method: &str, path: &str, body: &[u8]) -> Result<()> {
    let mut upstream = TcpStream::connect("127.0.0.1:8765")
        .context("connect to internal setup API")?;
    write!(upstream, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n", body.len())?;
    upstream.write_all(body)?;
    let mut response = Vec::new();
    upstream.read_to_end(&mut response)?;
    stream.write_all(&response)?;
    Ok(())
}

fn handle(mut stream: TcpStream, controller: Arc<Mutex<Controller>>) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut request = Vec::with_capacity(1024); let mut byte = [0u8; 1];
    while !request.ends_with(b"\r\n\r\n") {
        if request.len() >= 16 * 1024 { anyhow::bail!("HTTP headers too large"); }
        if stream.read(&mut byte)? == 0 { anyhow::bail!("connection closed"); }
        request.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&request);
    let content_length = line.lines().find_map(|l| l.split_once(':')
        .filter(|(n,_)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_,v)| v.trim().parse::<usize>().ok())).unwrap_or(0);
    if content_length > 1024 * 1024 { anyhow::bail!("request body too large"); }
    let mut body = vec![0u8; content_length];
    stream.read_exact(&mut body)?;
    let host = line.lines().find_map(|l| l.split_once(':')
        .filter(|(n,_)| n.eq_ignore_ascii_case("host")).map(|(_,v)|v.trim().to_ascii_lowercase()));
    if !host.as_deref().is_some_and(|v| v.starts_with("127.0.0.1:") || v.starts_with("localhost:") || v.starts_with("[::1]:")) {
        anyhow::bail!("request Host header is not a loopback host");
    }
    let origin = line.lines().find_map(|l| l.split_once(':')
        .filter(|(n,_)| n.eq_ignore_ascii_case("origin")).map(|(_,v)|v.trim().to_ascii_lowercase()));
    if let Some(v)=origin { if !(v.starts_with("http://127.0.0.1:") || v.starts_with("http://localhost:") || v.starts_with("http://[::1]:")) { anyhow::bail!("cross-origin control request rejected"); } }
    let mut parts=line.lines().next().unwrap_or("").split_whitespace();
    let method=parts.next().unwrap_or(""); let path=parts.next().unwrap_or("");
    match (method,path) {
        ("GET","/")|("GET","/control") => respond(&mut stream,"200 OK","text/html; charset=utf-8",PAGE.as_bytes())?,
        ("GET","/setup") => respond(&mut stream,"200 OK","text/html; charset=utf-8",SETUP_PAGE.as_bytes())?,
        ("GET","/api/catalogue")|("GET","/api/config")|("POST","/api/config") => {
            proxy_setup(&mut stream, method, path, &body)?;
        },
        ("GET","/api/status") => {
            let result=controller.lock().map_err(|_|anyhow::anyhow!("controller lock poisoned"))?.status();
            match result { Ok(v)=>json(&mut stream,"200 OK",v)?, Err(e)=>json(&mut stream,"500 Internal Server Error",json!({"error":e.to_string()}))? }
        },
        ("POST","/api/start") => {
            let result=controller.lock().map_err(|_|anyhow::anyhow!("controller lock poisoned"))?.start();
            match result { Ok(())=>json(&mut stream,"200 OK",json!({"ok":true,"message":"Collector, scanner and Explorer started"}))?, Err(e)=>json(&mut stream,"409 Conflict",json!({"ok":false,"error":e.to_string()}))? }
        },
        ("POST","/api/explorer/start") => {
            let result=controller.lock().map_err(|_|anyhow::anyhow!("controller lock poisoned"))?.start_explorer_only();
            match result { Ok(())=>json(&mut stream,"200 OK",json!({"ok":true,"message":"Market collector and Explorer started without the arbitrage engine"}))?, Err(e)=>json(&mut stream,"409 Conflict",json!({"ok":false,"error":e.to_string()}))? }
        },
        ("POST","/api/explorer/stop") => {
            let result=controller.lock().map_err(|_|anyhow::anyhow!("controller lock poisoned"))?.stop_explorer_only();
            match result { Ok(())=>json(&mut stream,"200 OK",json!({"ok":true,"message":"Explorer and its independently managed collector stopped"}))?, Err(e)=>json(&mut stream,"409 Conflict",json!({"ok":false,"error":e.to_string()}))? }
        },
        ("POST","/api/stop") => {
            let result=controller.lock().map_err(|_|anyhow::anyhow!("controller lock poisoned"))?.stop();
            match result { Ok(())=>json(&mut stream,"200 OK",json!({"ok":true,"message":"Collector, scanner and Explorer stopped"}))?, Err(e)=>json(&mut stream,"500 Internal Server Error",json!({"ok":false,"error":e.to_string()}))? }
        },
        _=>json(&mut stream,"404 Not Found",json!({"error":"not found"}))?,
    }
    Ok(())
}
fn main() -> Result<()> {
    let root=PathBuf::from(env::var_os("ARB_DATA_DIR").unwrap_or(env::current_dir()?.into_os_string()));
    let address=env::var("ARB_CONTROL_BIND").unwrap_or_else(|_|"127.0.0.1:8766".into());
    if !address.starts_with("127.0.0.1:") && !address.starts_with("[::1]:") { anyhow::bail!("control server must bind to localhost; refusing {address}"); }
    let listener=TcpListener::bind(&address).with_context(||format!("bind control page at {address}"))?;
    let ping_target=env::var("ARB_PING_TARGET").unwrap_or_else(|_| "8.8.8.8".into());
    let network=Arc::new(Mutex::new(NetworkStatus::new(ping_target)));
    start_network_monitor(Arc::clone(&network), root.join("data/network_status.json"));
    let mut controller=Controller{root:root.clone(),engine:None,collector:None,explorer:None,configure:None,started_at:None,last_exit:None,network,explorer_only:false};
    // The configuration page is a companion service started by this one command.
    controller.configure=Some(spawn_logged(&root,"arb_configure",&[],"arb_configure.log",&[("ARB_CONFIG_ROOT",root.to_string_lossy().as_ref())])?);
    let controller=Arc::new(Mutex::new(controller));
    println!("Unified arbitrage control: http://{address}");
    println!("Companion setup page: http://127.0.0.1:8765");
    println!("Start runs setup generation, market collector, earlier arbitrage scanner and Explorer. Live orders remain disabled.");
    for connection in listener.incoming() {
        match connection { Ok(stream)=>{let shared=Arc::clone(&controller);thread::spawn(move||{if let Err(e)=handle(stream,shared){eprintln!("control request failed: {e:#}");}});}, Err(e)=>eprintln!("control connection failed: {e}") }
    }
    Ok(())
}