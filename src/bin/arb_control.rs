use anyhow::{Context, Result};
use serde_json::json;
use std::{
    env,
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime},
};

const PAGE: &str = include_str!("../../web/control.html");

struct Controller {
    root: PathBuf,
    engine: Option<Child>,
    started_at: Option<SystemTime>,
    last_exit: Option<String>,
}

impl Controller {
    fn refresh(&mut self) -> Result<()> {
        let finished = match self.engine.as_mut() {
            Some(child) => child.try_wait()?,
            None => None,
        };
        if let Some(status) = finished {
            self.last_exit = Some(status.to_string());
            self.engine = None;
        }
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        self.refresh()?;
        if self.engine.is_some() {
            anyhow::bail!("engine is already running");
        }
        let executable = env::current_exe().context("locate dashboard executable")?;
        let engine_path = executable
            .parent()
            .context("dashboard executable has no parent directory")?
            .join(if cfg!(windows) {
                "arb_engine.exe"
            } else {
                "arb_engine"
            });
        if !engine_path.is_file() {
            anyhow::bail!(
                "engine executable not found at {}; build it first with cargo build --release --bin arb_engine",
                engine_path.display()
            );
        }
        let log_path = self.root.join("data/logs/arb_engine.log");
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        let error_log = log.try_clone()?;
        let child = Command::new(engine_path)
            .current_dir(&self.root)
            .env("ARB_DATA_DIR", &self.root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log))
            .stderr(std::process::Stdio::from(error_log))
            .spawn()
            .context("start arbitrage engine")?;
        self.started_at = Some(SystemTime::now());
        self.last_exit = None;
        self.engine = Some(child);
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.refresh()?;
        if let Some(mut child) = self.engine.take() {
            let status = terminate_child(&mut child)?;
            self.last_exit = Some(status.to_string());
        }
        Ok(())
    }

    fn status(&mut self) -> Result<serde_json::Value> {
        self.refresh()?;
        let running = self.engine.is_some();
        let pid = self.engine.as_ref().map(Child::id);
        let uptime_seconds = self.started_at.and_then(|started| {
            SystemTime::now()
                .duration_since(started)
                .ok()
                .map(|d| d.as_secs())
        });
        let direct = tail_jsonl(&self.root.join("data/opportunities/direct.jsonl"), 30);
        let cycles = tail_jsonl(&self.root.join("data/opportunities/cycles.jsonl"), 30);
        let multi_venue = tail_jsonl(&self.root.join("data/opportunities/multi_venue.jsonl"), 30);
        let engine_log = tail_text(&self.root.join("data/logs/arb_engine.log"), 12000);
        Ok(json!({
            "running": running,
            "pid": pid,
            "uptime_seconds": if running { uptime_seconds } else { None },
            "last_exit": self.last_exit.clone(),
            "root": self.root.display().to_string(),
            "engine_log": engine_log,
            "opportunities": {
                "direct": direct,
                "cycles": cycles,
                "multi_venue": multi_venue
            }
        }))
    }
}

#[cfg(unix)]
fn terminate_child(child: &mut Child) -> Result<ExitStatus> {
    let result = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("send SIGTERM to engine");
    }
    child.wait().context("wait for engine to stop")
}

#[cfg(windows)]
fn terminate_child(child: &mut Child) -> Result<ExitStatus> {
    child.kill().context("terminate engine process")?;
    child.wait().context("wait for engine to stop")
}

fn tail_text(path: &Path, max_bytes: usize) -> String {
    let Ok(content) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let start = content.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&content.as_bytes()[start..]).into_owned()
}

fn tail_jsonl(path: &Path, limit: usize) -> Vec<serde_json::Value> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    content
        .lines()
        .rev()
        .take(limit)
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    Ok(())
}

fn json(stream: &mut TcpStream, status: &str, value: serde_json::Value) -> Result<()> {
    respond(
        stream,
        status,
        "application/json; charset=utf-8",
        &serde_json::to_vec(&value)?,
    )
}

fn handle(mut stream: TcpStream, controller: Arc<Mutex<Controller>>) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut request = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while !request.ends_with(b"\r\n\r\n") {
        if request.len() >= 16 * 1024 {
            anyhow::bail!("HTTP headers too large");
        }
        if stream.read(&mut byte)? == 0 {
            anyhow::bail!("connection closed");
        }
        request.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&request);
    let host = line.lines().find_map(|line| {
        line.split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
            .map(|(_, value)| value.trim().to_ascii_lowercase())
    });
    if !host.as_deref().is_some_and(|value| {
        value.starts_with("127.0.0.1:")
            || value.starts_with("localhost:")
            || value.starts_with("[::1]:")
    }) {
        anyhow::bail!("request Host header is not a loopback host");
    }
    let origin = line.lines().find_map(|line| {
        line.split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("origin"))
            .map(|(_, value)| value.trim().to_ascii_lowercase())
    });
    if let Some(origin) = origin {
        if !(origin.starts_with("http://127.0.0.1:")
            || origin.starts_with("http://localhost:")
            || origin.starts_with("http://[::1]:"))
        {
            anyhow::bail!("cross-origin control request rejected");
        }
    }
    let mut parts = line.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    match (method, path) {
        ("GET", "/") | ("GET", "/control") => {
            respond(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                PAGE.as_bytes(),
            )?;
        }
        ("GET", "/api/status") => {
            let result = controller
                .lock()
                .map_err(|_| anyhow::anyhow!("controller lock poisoned"))?
                .status();
            match result {
                Ok(value) => json(&mut stream, "200 OK", value)?,
                Err(error) => json(
                    &mut stream,
                    "500 Internal Server Error",
                    json!({"error": error.to_string()}),
                )?,
            }
        }
        ("POST", "/api/start") => {
            let result = controller
                .lock()
                .map_err(|_| anyhow::anyhow!("controller lock poisoned"))?
                .start();
            match result {
                Ok(()) => json(
                    &mut stream,
                    "200 OK",
                    json!({"ok": true, "message": "Engine started"}),
                )?,
                Err(error) => json(
                    &mut stream,
                    "409 Conflict",
                    json!({"ok": false, "error": error.to_string()}),
                )?,
            }
        }
        ("POST", "/api/stop") => {
            let result = controller
                .lock()
                .map_err(|_| anyhow::anyhow!("controller lock poisoned"))?
                .stop();
            match result {
                Ok(()) => json(
                    &mut stream,
                    "200 OK",
                    json!({"ok": true, "message": "Engine stopped"}),
                )?,
                Err(error) => json(
                    &mut stream,
                    "500 Internal Server Error",
                    json!({"ok": false, "error": error.to_string()}),
                )?,
            }
        }
        _ => json(&mut stream, "404 Not Found", json!({"error": "not found"}))?,
    }
    Ok(())
}

fn main() -> Result<()> {
    let root =
        PathBuf::from(env::var_os("ARB_DATA_DIR").unwrap_or(env::current_dir()?.into_os_string()));
    let address = env::var("ARB_CONTROL_BIND").unwrap_or_else(|_| "127.0.0.1:8766".into());
    if !address.starts_with("127.0.0.1:") && !address.starts_with("[::1]:") {
        anyhow::bail!(
            "control server must bind to localhost; refusing non-local address {address}"
        );
    }
    let listener = TcpListener::bind(&address)
        .with_context(|| format!("bind HTTP control page at {address}"))?;
    let controller = Arc::new(Mutex::new(Controller {
        root,
        engine: None,
        started_at: None,
        last_exit: None,
    }));
    println!("Arbitrage HTTP control page: http://{address}");
    println!("Localhost-only control. Live order placement remains disabled.");
    for connection in listener.incoming() {
        match connection {
            Ok(stream) => {
                let shared = Arc::clone(&controller);
                thread::spawn(move || {
                    if let Err(error) = handle(stream, shared) {
                        eprintln!("control request failed: {error:#}");
                    }
                });
            }
            Err(error) => eprintln!("control connection failed: {error}"),
        }
    }
    Ok(())
}
