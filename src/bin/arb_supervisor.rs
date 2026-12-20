use anyhow::{bail, Context, Result};
use axum::{
    extract::State,
    http::StatusCode,
    response::Html,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, BTreeMap},
    env, fs::{self, OpenOptions}, io::{BufRead, BufReader, Write},
    path::{Path, PathBuf}, process::{Child, Command, Stdio},
    sync::{Arc, Mutex}, time::{Duration, SystemTime},
};

const PAGE: &str = include_str!("../../web/unified.html");

#[derive(Clone)]
struct AppState {
    root: PathBuf,
    bin_dir: PathBuf,
    inner: Arc<Mutex<Supervisor>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SetupConfig {
    schema_version: u32,
    exchanges: Vec<String>,
    assets: Vec<String>,
    #[serde(default = "spot")]
    market_type: String,
}
fn spot() -> String { "spot".into() }

struct Service {
    name: String,
    child: Child,
}
#[derive(Default)]
struct Supervisor {
    services: Vec<Service>,
    started_at: Option<SystemTime>,
    last_exit: BTreeMap<String, String>,
}
impl Supervisor {
    fn refresh(&mut self) {
        let mut alive = Vec::new();
        for mut service in self.services.drain(..) {
            match service.child.try_wait() {
                Ok(Some(status)) => { self.last_exit.insert(service.name, status.to_string()); }
                Ok(None) => alive.push(service),
                Err(error) => { self.last_exit.insert(service.name, error.to_string()); }
            }
        }
        self.services = alive;
    }
    fn start(&mut self, state: &AppState) -> Result<()> {
        self.refresh();
        if !self.services.is_empty() { bail!("system is already running"); }
        let setup = state.bin_dir.join(executable_name("arb_setup"));
        if !setup.is_file() { bail!("arb_setup executable missing; build all binaries first"); }
        let output = Command::new(setup)
            .current_dir(&state.root)
            .env("ARB_DATA_DIR", &state.root)
            .output().context("run selected-market catalogue builder")?;
        if !output.status.success() {
            bail!("market selection failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        let selected = state.root.join("data/setup/selected_markets.jsonl");
        let assets = state.root.join("normalized_market_data/exchange_asset_registry.jsonl");
        if !selected.is_file() || !assets.is_file() {
            bail!("selected market catalogue or exchange asset registry is missing");
        }
        fs::create_dir_all(state.root.join("data/logs"))?;
        let specs = [
            ("market_collector", vec![selected.to_string_lossy().to_string(), assets.to_string_lossy().to_string()]),
            ("arb_engine", Vec::new()),
            ("explorer", Vec::new()),
        ];
        let mut started = Vec::new();
        for (name, args) in specs {
            match spawn_service(state, name, &args) {
                Ok(child) => { started.push(Service { name: name.into(), child }); if name == "market_collector" { std::thread::sleep(Duration::from_millis(750)); } },
                Err(error) => {
                    for mut service in started { let _ = service.child.kill(); let _ = service.child.wait(); }
                    bail!("could not start {name}; previously started services were stopped: {error:#}");
                }
            }
        }
        self.last_exit.clear();
        self.services = started;
        self.started_at = Some(SystemTime::now());
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        self.refresh();
        let mut errors = Vec::new();
        for mut service in self.services.drain(..) {
            if let Err(e) = service.child.kill() { errors.push(format!("{}: {e}", service.name)); }
            if let Err(e) = service.child.wait() { errors.push(format!("{} wait: {e}", service.name)); }
        }
        if errors.is_empty() { Ok(()) } else { bail!(errors.join("; ")) }
    }
    fn status(&mut self, root: &Path) -> Value {
        self.refresh();
        let names = ["market_collector", "arb_engine", "explorer"];
        let services: BTreeMap<String, bool> = names.iter().map(|n| {
            ((*n).to_string(), self.services.iter().any(|s| s.name == *n))
        }).collect();
        let uptime = if self.services.is_empty() { None } else {
            self.started_at.and_then(|t| SystemTime::now().duration_since(t).ok()).map(|d| d.as_secs())
        };
        json!({
            "running": !self.services.is_empty(),
            "services": services,
            "uptime_seconds": uptime,
            "last_exit": self.last_exit,
            "root": root.display().to_string(),
            "opportunities": {
                "direct": tail_jsonl(&root.join("data/opportunities/direct.jsonl"), 20),
                "cycles": tail_jsonl(&root.join("data/opportunities/cycles.jsonl"), 20),
                "multi_venue": tail_jsonl(&root.join("data/opportunities/multi_venue.jsonl"), 20)
            },
            "engine_log": tail_text(&root.join("data/logs/arb_engine.log"), 10000)
        })
    }
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}
fn spawn_service(state: &AppState, name: &str, args: &[String]) -> Result<Child> {
    let exe = state.bin_dir.join(executable_name(name));
    if !exe.is_file() { bail!("{name} executable not found at {}", exe.display()); }
    let log_path = state.root.join("data/logs").join(format!("{name}.log"));
    let log = OpenOptions::new().create(true).append(true).open(&log_path)?;
    let err = log.try_clone()?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(&state.root).args(args)
        .stdout(Stdio::from(log)).stderr(Stdio::from(err))
        .env("ARB_DATA_DIR", &state.root)
        .env("ARB_FEED_DATA_DIR", state.root.join("data"));
    if name == "arb_engine" { cmd.env("ARB_ENABLE_BOOK_FEEDS", "0"); }
    let child = cmd.spawn().with_context(|| format!("spawn {name}"))?;
    Ok(child)
}
fn tail_text(path: &Path, max_bytes: usize) -> String {
    let Ok(s) = fs::read_to_string(path) else { return String::new(); };
    let start = s.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&s.as_bytes()[start..]).into_owned()
}
fn tail_jsonl(path: &Path, limit: usize) -> Vec<Value> {
    let Ok(file) = fs::File::open(path) else { return Vec::new(); };
    let rows: Vec<Value> = BufReader::new(file).lines().filter_map(Result::ok)
        .filter_map(|line| serde_json::from_str(&line).ok()).collect();
    rows.into_iter().rev().take(limit).collect::<Vec<_>>().into_iter().rev().collect()
}
fn read_config(root: &Path) -> Result<SetupConfig> {
    let path = root.join("config/setup.json");
    let fallback = root.join("config/setup.example.json");
    let data = if path.exists() { fs::read(path)? } else { fs::read(fallback)? };
    Ok(serde_json::from_slice(&data)?)
}
fn save_config(root: &Path, mut config: SetupConfig) -> Result<()> {
    if config.schema_version != 1 || config.market_type != "spot" { bail!("unsupported setup schema or market type"); }
    config.exchanges.sort(); config.exchanges.dedup();
    config.assets = config.assets.into_iter().map(|x| x.trim().to_ascii_uppercase()).collect();
    config.assets.sort(); config.assets.dedup();
    if config.exchanges.is_empty() || config.assets.is_empty() { bail!("select at least one exchange and one asset"); }
    if config.exchanges.iter().any(|x| x.is_empty() || x.len() > 40) ||
       config.assets.iter().any(|x| x.is_empty() || x.len() > 24 || !x.chars().all(|c| c.is_ascii_alphanumeric())) {
        bail!("invalid exchange or asset selection");
    }
    let path = root.join("config/setup.json");
    fs::create_dir_all(path.parent().context("config directory missing")?)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(&config)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}
fn catalogue(root: &Path) -> Result<Value> {
    let path = root.join("normalized_market_data/markets.jsonl");
    let file = fs::File::open(&path).with_context(|| format!("open full market catalogue {}", path.display()))?;
    let mut exchanges = BTreeSet::new();
    let mut assets = BTreeSet::new();
    for (n, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() { continue; }
        let row: Value = serde_json::from_str(&line).with_context(|| format!("catalogue line {}", n + 1))?;
        let get = |keys: &[&str]| keys.iter().find_map(|k| row.get(*k).and_then(Value::as_str));
        if let Some(v) = get(&["exchange", "venue"]) { exchanges.insert(v.to_string()); }
        for code in [get(&["base", "base_asset_code", "base_asset"]), get(&["quote", "quote_asset_code", "quote_asset"])] {
            if let Some(c) = code { if !c.trim().is_empty() { assets.insert(c.trim().to_ascii_uppercase()); } }
        }
    }
    Ok(json!({"exchanges": exchanges, "assets": assets}))
}

async fn index() -> Html<&'static str> { Html(PAGE) }
async fn get_catalogue(State(s): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    catalogue(&s.root).map(Json).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}
async fn get_config(State(s): State<AppState>) -> Result<Json<SetupConfig>, (StatusCode, String)> {
    read_config(&s.root).map(Json).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}
async fn post_config(State(s): State<AppState>, Json(c): Json<SetupConfig>) -> Result<Json<Value>, (StatusCode, String)> {
    save_config(&s.root, c).map(|_| Json(json!({"saved":true}))).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))
}
async fn start(State(s): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let mut inner = s.inner.lock().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    inner.start(&s).map(|_| Json(json!({"started":true}))).map_err(|e| (StatusCode::CONFLICT, e.to_string()))
}
async fn stop(State(s): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let mut inner = s.inner.lock().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    inner.stop().map(|_| Json(json!({"stopped":true}))).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}
async fn status(State(s): State<AppState>) -> Json<Value> {
    let Ok(mut inner) = s.inner.lock() else { return Json(json!({"error":"supervisor lock poisoned"})); };
    Json(inner.status(&s.root))
}
#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(env::var_os("ARB_DATA_DIR").unwrap_or(env::current_dir()?.into_os_string()));
    let bin_dir = env::current_exe()?.parent().context("supervisor executable has no parent")?.to_path_buf();
    let bind = env::var("ARB_SUPERVISOR_BIND").unwrap_or_else(|_| "127.0.0.1:8766".into());
    if !(bind.starts_with("127.0.0.1:") || bind.starts_with("[::1]:")) { bail!("supervisor must bind to localhost"); }
    let state = AppState { root, bin_dir, inner: Arc::new(Mutex::new(Supervisor::default())) };
    let app = Router::new().route("/", get(index)).route("/api/catalogue", get(get_catalogue))
        .route("/api/config", get(get_config).post(post_config))
        .route("/api/start", post(start)).route("/api/stop", post(stop)).route("/api/status", get(status))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    println!("Unified arbitrage supervisor: http://{bind}");
    println!("Starts/stops selected-market collector, arbitrage scanner, and Explorer. Live orders remain disabled.");
    axum::serve(listener, app).await?;
    Ok(())
}
