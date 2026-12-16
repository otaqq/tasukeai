//! tasukeai: tell which machine should take a piece of work now (process form; see docs/design.md).
//!
//! Collects signals (PromQL, HTTP checks; `serve` collects them in the background every [metrics] cache_seconds),
//! decides, and keeps one lease book for
//! all callers: POST /pick and /spread lease, GET /rank does not; POST /holds keeps a machine out by hand.
//!
//! Authentication is optional: with TASUKEAI_API_KEY set, every route but /health needs the key (Authorization:
//! Bearer or X-API-Key), and the commands that talk to a server send it; without it the API is open.

use anyhow::Context;
use axum::{
    extract::{Path, Query, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tasukeai_core::{
    assess, assess_by, collect, events_path, history, model_signal, rank_by, Collected, Config, Leases, Order,
    RenewError, Rule, EVENT_SECONDS,
};

/// Rules of the caller for one decision, from the query: min.<signal>=<number>, max.<signal>=<number> (e.g. the free
/// VRAM a model needs: min.vram_free_gb=10), and model=<name> (a machine that serves that model; see `Models`). Like
/// configured rules, a missing or stale signal fails them.
fn caller_rules(params: &HashMap<String, String>) -> Result<Vec<Rule>, String> {
    let mut out = Vec::new();
    for (k, v) in params {
        if k == "model" {
            out.push(Rule {
                signal: model_signal(v),
                min: Some(1.0),
                max: None,
                because: Some("the model is not on this machine".into()),
                jobs: None,
            });
            continue;
        }
        let (signal, is_min) = match (k.strip_prefix("min."), k.strip_prefix("max.")) {
            (Some(s), _) => (s, true),
            (_, Some(s)) => (s, false),
            _ => continue,
        };
        let x: f64 = v.parse().map_err(|_| format!("{k}={v}: not a number"))?;
        out.push(Rule {
            signal: signal.to_string(),
            min: is_min.then_some(x),
            max: (!is_min).then_some(x),
            because: Some("asked by the caller".into()),
            jobs: None,
        });
    }
    out.sort_by(|a, b| a.signal.cmp(&b.signal));
    Ok(out)
}

#[derive(Deserialize)]
struct HoldRequest {
    machine: String,
    #[serde(default)]
    job: Option<String>,
    #[serde(default)]
    minutes: Option<u64>,
    #[serde(default)]
    note: String,
}

/// Exit code when no machine can take the job (EX_TEMPFAIL: try again later)
const NONE_FREE: i32 = 75;

#[derive(Parser)]
#[command(
    name = "tasukeai",
    version,
    about = "Tell which machine should take a piece of work now"
)]
struct Cli {
    /// Configuration file (TOML)
    #[arg(long, short, default_value = "tasukeai.toml", global = true)]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check the configuration and print the machines and jobs
    Check,
    /// Serve the HTTP API
    Serve {
        #[arg(long, default_value = "0.0.0.0:9660")]
        listen: String,
    },
    /// Which machines can take a job now, with the reasons for the others (no lease)
    Assess { job: String },
    /// The signals of every machine now, and what could not be collected
    Signals,
    /// Ask a running server for a machine (exclusive job); prints "machine lease-id", exit 75 when none is free
    Pick {
        job: String,
        #[arg(long, default_value = "http://127.0.0.1:9660")]
        server: String,
    },
    /// Give a lease back to a running server
    Release {
        lease: String,
        #[arg(long, default_value = "http://127.0.0.1:9660")]
        server: String,
    },
    /// Keep a machine out by hand on a running server (every job, or --job); prints the hold id
    Hold {
        machine: String,
        /// Only this job (default: every job)
        #[arg(long)]
        job: Option<String>,
        /// End by itself after this many minutes (default: until unhold)
        #[arg(long)]
        minutes: Option<u64>,
        /// Why, shown in the reasons ("playing a game")
        #[arg(long, default_value = "")]
        note: String,
        #[arg(long, default_value = "http://127.0.0.1:9660")]
        server: String,
    },
    /// End a hold on a running server
    Unhold {
        hold: String,
        #[arg(long, default_value = "http://127.0.0.1:9660")]
        server: String,
    },
    /// List the holds of a running server
    Holds {
        #[arg(long, default_value = "http://127.0.0.1:9660")]
        server: String,
    },
    /// Exit 0 when a running server answers /health (for container health checks; needs no configuration)
    Health {
        #[arg(long, default_value = "127.0.0.1:9660")]
        addr: String,
    },
}

/// GET /health over a plain TCP connection: no HTTP client needed for one line.
fn health_check(addr: &str) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect_timeout(&addr.parse()?, std::time::Duration::from_secs(3))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
    s.write_all(format!("GET /health HTTP/1.0\r\nHost: {addr}\r\n\r\n").as_bytes())?;
    let mut buf = [0u8; 64];
    let n = s.read(&mut buf)?;
    let head = String::from_utf8_lossy(&buf[..n]);
    anyhow::ensure!(
        head.starts_with("HTTP/1.0 200") || head.starts_with("HTTP/1.1 200"),
        "unhealthy: {}",
        head.lines().next().unwrap_or("")
    );
    Ok(())
}

/// The environment variable with the API key (server and client).
const API_KEY_ENV: &str = "TASUKEAI_API_KEY";

/// The API key from the environment: None when the variable is not set (no authentication). Set but empty (or only
/// spaces) is an error: most likely a secret that did not load, and serving without a key would open the API.
fn api_key_from_env() -> anyhow::Result<Option<String>> {
    parse_key(std::env::var(API_KEY_ENV))
}

fn parse_key(var: Result<String, std::env::VarError>) -> anyhow::Result<Option<String>> {
    match var {
        Ok(k) if k.trim().is_empty() => {
            anyhow::bail!("{API_KEY_ENV} is set but empty: unset it to serve without a key")
        }
        Ok(k) => Ok(Some(k.trim().to_string())),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(anyhow::anyhow!("{API_KEY_ENV}: {e}")),
    }
}

/// Equal in time that does not depend on where the first difference is (the length may show).
fn same_key(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The key a request presents: `Authorization: Bearer <key>` or `X-API-Key: <key>`.
fn presented_key(req: &Request) -> Option<&str> {
    let h = req.headers();
    if let Some(v) = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(k) = v.strip_prefix("Bearer ") {
            return Some(k.trim());
        }
    }
    h.get("x-api-key").and_then(|v| v.to_str().ok()).map(str::trim)
}

/// With an API key set, every route but /health needs it; 401 otherwise.
async fn require_key(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    if let Some(key) = &app.api_key {
        // /health, and the admin page's static files (no data in them; the page sends the key on its API calls)
        let path = req.uri().path();
        let ok = path == "/health"
            || (app.cfg.ui.enabled && (path == "/ui" || path.starts_with("/ui/")))
            || presented_key(&req).is_some_and(|k| same_key(k.as_bytes(), key.as_bytes()));
        if !ok {
            let mut r = err(
                StatusCode::UNAUTHORIZED,
                "missing or wrong API key (Authorization: Bearer <key> or X-API-Key)",
            );
            r.headers_mut()
                .insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
            return r;
        }
    }
    next.run(req).await
}

/// A request to a running server, with the API key when TASUKEAI_API_KEY is set.
fn client(method: &str, url: &str) -> anyhow::Result<ureq::Request> {
    Ok(request_with(method, url, api_key_from_env()?.as_deref()))
}

fn request_with(method: &str, url: &str, key: Option<&str>) -> ureq::Request {
    let r = ureq::request(method, url);
    match key {
        Some(k) => r.set("Authorization", &format!("Bearer {k}")),
        None => r,
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct App {
    cfg: Config,
    cache: Mutex<Option<(Instant, Collected)>>,
    /// Set by refresh_in_background: the cache is kept fresh there, so requests never collect themselves.
    refreshing: AtomicBool,
    leases: Mutex<Leases>,
    /// [state] path: the leases and holds are saved there after every change and loaded on start.
    state: Option<PathBuf>,
    /// TASUKEAI_API_KEY: required on every route but /health when set.
    api_key: Option<String>,
}

impl App {
    #[cfg(test)]
    fn new(cfg: Config) -> anyhow::Result<Arc<Self>> {
        Self::with_key(cfg, None)
    }

    fn with_key(cfg: Config, api_key: Option<String>) -> anyhow::Result<Arc<Self>> {
        let state = cfg.state.path.as_ref().map(PathBuf::from);
        let mut book = match &state {
            Some(p) => Leases::load(p, now()).with_context(|| format!("loading the state file {}", p.display()))?,
            None => Leases::new(),
        };
        if let Some(p) = &state {
            let e = events_path(p);
            book.load_events(&e, now())
                .with_context(|| format!("loading the events file {}", e.display()))?;
        }
        Ok(Arc::new(App {
            cfg,
            cache: Mutex::new(None),
            refreshing: AtomicBool::new(false),
            leases: Mutex::new(book),
            state,
            api_key,
        }))
    }

    /// Save the book after a change (under its lock, so saves never interleave). A failed save is logged: the change
    /// stands in memory, and the next change tries again.
    fn save(&self, book: &mut Leases) {
        if let Some(p) = &self.state {
            if let Err(e) = book.save(p) {
                eprintln!("tasukeai: cannot save the state to {}: {e}", p.display());
            }
        }
        self.save_events(book);
    }

    /// Append the new events to the events file (next to the state file), if there is one.
    fn save_events(&self, book: &mut Leases) {
        if let Some(p) = &self.state {
            let e = events_path(p);
            if let Err(err) = book.save_events(&e) {
                eprintln!("tasukeai: cannot save the events to {}: {err}", e.display());
            }
        }
    }

    /// After each collection: note for every job on every machine whether it is usable now (an event when that
    /// changed), and save the events noted meanwhile (leases and holds that ran out).
    fn note_usable(&self, c: &Collected) {
        let t = now();
        let mut book = self.leases.lock().unwrap();
        let (leases, holds) = (book.active(t).to_vec(), book.holds(t).to_vec());
        for job in self.cfg.jobs.keys() {
            let Ok(a) = assess(&self.cfg, job, &c.snapshot, &leases, &holds, t) else {
                continue;
            };
            for u in &a.usable {
                book.note_usable(job, &u.machine, true, &[], t);
            }
            for r in &a.rejected {
                book.note_usable(job, &r.machine, false, &r.reasons, t);
            }
        }
        self.save_events(&mut book);
    }

    /// Collect now (on a blocking thread: checks of a machine that is off can take seconds) and keep the result.
    async fn collect_now(self: &Arc<Self>) -> Collected {
        let app = self.clone();
        let fresh = tokio::task::spawn_blocking(move || collect(&app.cfg, now()))
            .await
            .unwrap_or_default();
        *self.cache.lock().unwrap() = Some((Instant::now(), fresh.clone()));
        fresh
    }

    /// The last collected signals. While refresh_in_background runs, they are returned at once, however slow the
    /// collection is (a signal older than stale_after_seconds still counts as unknown, so a stuck refresh fails safe).
    /// Without it, or before its first round, they are collected again when older than [metrics] cache_seconds.
    async fn signals(self: &Arc<Self>) -> Collected {
        if let Some((at, c)) = self.cache.lock().unwrap().as_ref() {
            if self.refreshing.load(Ordering::Relaxed) || at.elapsed().as_secs() < self.cfg.metrics.cache_seconds {
                return c.clone();
            }
        }
        self.collect_now().await
    }

    /// Collect every [metrics] cache_seconds (at least 1 s) until the process ends, so that /rank, /pick and /spread
    /// never wait for a slow query or a machine that does not answer.
    fn refresh_in_background(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let app = self.clone();
        tokio::spawn(async move {
            let every = Duration::from_secs(app.cfg.metrics.cache_seconds.max(1));
            loop {
                let c = app.collect_now().await;
                app.note_usable(&c);
                app.refreshing.store(true, Ordering::Relaxed);
                tokio::time::sleep(every).await;
            }
        })
    }
}

#[derive(Deserialize)]
struct JobQuery {
    job: String,
    #[serde(default = "one")]
    count: u32,
    /// priority or energy: another order than the job's for this one request (e.g. urgent work by priority).
    #[serde(default)]
    order: Option<Order>,
}

fn one() -> u32 {
    1
}

fn err(status: StatusCode, msg: impl ToString) -> Response {
    (status, Json(json!({"error": msg.to_string()}))).into_response()
}

/// GET /jobs: the job names and modes (for the admin page; no rules, URLs or other configuration).
async fn list_jobs(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let jobs: Vec<_> = app
        .cfg
        .jobs
        .iter()
        .map(|(name, j)| json!({"name": name, "mode": j.mode}))
        .collect();
    Json(json!({"jobs": jobs, "stale_after_seconds": app.cfg.stale_after_seconds}))
}

// The admin page ([ui] enabled): static files built into the binary; the browser reads the JSON API.
const UI_HTML: &str = include_str!("../ui/index.html");
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
// Served at /ui/<path>; the libraries in ui/vendor/ (versions and licenses in ui/vendor/README.md)
const UI_FILES: &[(&str, &str, &str)] = &[
    ("app.mjs", JS, include_str!("../ui/app.mjs")),
    ("style.css", CSS, include_str!("../ui/style.css")),
    ("icon.svg", "image/svg+xml", include_str!("../ui/icon.svg")),
    ("vendor/preact.mjs", JS, include_str!("../ui/vendor/preact.mjs")),
    (
        "vendor/preact-hooks.mjs",
        JS,
        include_str!("../ui/vendor/preact-hooks.mjs"),
    ),
    ("vendor/htm.mjs", JS, include_str!("../ui/vendor/htm.mjs")),
    (
        "vendor/uPlot.iife.min.js",
        JS,
        include_str!("../ui/vendor/uPlot.iife.min.js"),
    ),
    ("vendor/uPlot.min.css", CSS, include_str!("../ui/vendor/uPlot.min.css")),
    ("vendor/d3.min.js", JS, include_str!("../ui/vendor/d3.min.js")),
    (
        "vendor/plot.umd.min.js",
        JS,
        include_str!("../ui/vendor/plot.umd.min.js"),
    ),
];

fn page(kind: &'static str, body: &'static str) -> Response {
    (
        [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-cache")],
        body,
    )
        .into_response()
}

async fn ui_html() -> Response {
    page("text/html; charset=utf-8", UI_HTML)
}

async fn ui_file(Path(file): Path<String>) -> Response {
    match UI_FILES.iter().find(|(p, _, _)| *p == file) {
        Some((_, kind, body)) => page(kind, body),
        None => err(StatusCode::NOT_FOUND, format!("no file ui/{file}")),
    }
}

async fn health() -> &'static str {
    "ok"
}

async fn machines(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let mut v = serde_json::to_value(app.signals().await).unwrap_or_default();
    v["now"] = json!(now()); // the server's clock, for the age of each signal
    Json(v)
}

async fn assess_job(
    State(app): State<Arc<App>>,
    Query(q): Query<JobQuery>,
    Query(all): Query<HashMap<String, String>>,
) -> Response {
    let extra = match caller_rules(&all) {
        Ok(r) => r,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let c = app.signals().await;
    let (leases, holds) = {
        let mut book = app.leases.lock().unwrap();
        (book.active(now()).to_vec(), book.holds(now()).to_vec())
    };
    match assess_by(&app.cfg, &q.job, &c.snapshot, &leases, &holds, &extra, q.order, now()) {
        Ok(a) => Json(a).into_response(),
        Err(e) => err(StatusCode::NOT_FOUND, e),
    }
}

/// POST /pick?job=[&model=][&min.<signal>=x][&max.<signal>=x]: one machine and its lease; 409 with the reasons when
/// none can take it. The caller's rules count for this pick only (a renew does not look at them again).
async fn pick_job(
    State(app): State<Arc<App>>,
    Query(q): Query<JobQuery>,
    Query(all): Query<HashMap<String, String>>,
) -> Response {
    let extra = match caller_rules(&all) {
        Ok(r) => r,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let c = app.signals().await;
    let result = {
        let mut book = app.leases.lock().unwrap();
        let r = book.pick_by(&app.cfg, &q.job, &c.snapshot, &extra, q.order, now());
        if matches!(r, Ok((Some(_), _))) {
            app.save(&mut book);
        }
        r
    };
    match result {
        Ok((Some(l), a)) => Json(json!({"machine": l.machine, "lease": l, "assessment": a})).into_response(),
        Ok((None, a)) => (StatusCode::CONFLICT, Json(json!({"machine": null, "assessment": a}))).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// POST /spread?job=&count=[&model=][&min.<signal>=x][&max.<signal>=x]: up to count leases (a machine once per slot);
/// 409 when none.
async fn spread_job(
    State(app): State<Arc<App>>,
    Query(q): Query<JobQuery>,
    Query(all): Query<HashMap<String, String>>,
) -> Response {
    let extra = match caller_rules(&all) {
        Ok(r) => r,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let c = app.signals().await;
    let result = {
        let mut book = app.leases.lock().unwrap();
        let r = book.spread_by(&app.cfg, &q.job, q.count, &c.snapshot, &extra, q.order, now());
        if matches!(&r, Ok((ls, _)) if !ls.is_empty()) {
            app.save(&mut book);
        }
        r
    };
    match result {
        Ok((ls, a)) => {
            let status = if ls.is_empty() {
                StatusCode::CONFLICT
            } else {
                StatusCode::OK
            };
            (status, Json(json!({"leases": ls, "assessment": a}))).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// GET /rank?job=[&min.<signal>=x][&max.<signal>=x][&order=priority|energy]: the usable machines in order, no lease
/// (holds count); with the
/// job's endpoint URLs, in the same order.
async fn rank_job(
    State(app): State<Arc<App>>,
    Query(q): Query<JobQuery>,
    Query(all): Query<HashMap<String, String>>,
) -> Response {
    let extra = match caller_rules(&all) {
        Ok(r) => r,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let c = app.signals().await;
    let holds = app.leases.lock().unwrap().holds(now()).to_vec();
    match rank_by(&app.cfg, &q.job, &c.snapshot, &holds, &extra, q.order, now()) {
        Ok((order, a)) => {
            let endpoints: Vec<_> = a.usable.iter().map(|c| c.endpoint.clone()).collect();
            Json(json!({"machines": order, "endpoints": endpoints, "assessment": a})).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn list_leases(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    Json(json!(app.leases.lock().unwrap().active(now())))
}

/// POST /leases/{id}/renew: extend the lease after assessing its machine again; 409 with the reasons (and the lease
/// dropped) when the machine no longer passes.
async fn renew_lease(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let c = app.signals().await;
    let mut book = app.leases.lock().unwrap();
    let r = book.renew(&app.cfg, &id, &c.snapshot, now());
    match r {
        Ok(l) => {
            app.save(&mut book);
            Json(l).into_response()
        }
        Err(RenewError::Revoked { lease, reasons }) => {
            app.save(&mut book);
            (
                StatusCode::CONFLICT,
                Json(json!({"error": "revoked", "lease": lease, "reasons": reasons})),
            )
                .into_response()
        }
        Err(RenewError::NotFound) => err(StatusCode::NOT_FOUND, format!("no lease {id}")),
    }
}

async fn release_lease(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let mut book = app.leases.lock().unwrap();
    if book.release(&id, now()) {
        app.save(&mut book);
        StatusCode::NO_CONTENT.into_response()
    } else {
        err(StatusCode::NOT_FOUND, format!("no lease {id}"))
    }
}

/// POST /holds {machine, job?, minutes?, note?}: keep a machine out by hand; 201 with the hold.
async fn add_hold(State(app): State<Arc<App>>, Json(r): Json<HoldRequest>) -> Response {
    let until = r.minutes.map(|m| now() + m * 60);
    let mut book = app.leases.lock().unwrap();
    match book.hold(&app.cfg, &r.machine, r.job.as_deref(), until, &r.note, now()) {
        Ok(h) => {
            app.save(&mut book);
            (StatusCode::CREATED, Json(h)).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct HistoryQuery {
    machine: Option<String>,
    signal: Option<String>,
    /// How far back from `end`, in seconds (default an hour, at most 7 days).
    #[serde(default = "an_hour")]
    seconds: u64,
    /// Unix seconds; default now.
    end: Option<u64>,
}

fn an_hour() -> u64 {
    3600
}

const HISTORY_MAX_SECONDS: u64 = 7 * 24 * 3600;
const HISTORY_POINTS: u64 = 1000;

/// GET /history?machine=&signal=&seconds=: the past of the configured queries (one machine's signals, one signal on
/// every machine, or one of one) from the metrics server, about 1000 points each. Signals from HTTP checks have none.
async fn signal_history(State(app): State<Arc<App>>, Query(q): Query<HistoryQuery>) -> Response {
    if q.machine.is_none() && q.signal.is_none() {
        return err(StatusCode::BAD_REQUEST, "give machine, signal or both");
    }
    if let Some(m) = &q.machine {
        if !app.cfg.machines.contains_key(m) {
            return err(StatusCode::NOT_FOUND, format!("no machine {m}"));
        }
    }
    let seconds = q.seconds.clamp(60, HISTORY_MAX_SECONDS);
    let step = seconds.div_ceil(HISTORY_POINTS).max(15);
    let end = q.end.unwrap_or_else(now);
    let start = (end - seconds.min(end)) / step * step;
    // (machine, signal) pairs with a query, and those whose signal comes from a check (no history)
    let machines: Vec<String> = match &q.machine {
        Some(m) => vec![m.clone()],
        None => app.cfg.machines.keys().cloned().collect(),
    };
    let (mut pairs, mut none) = (Vec::new(), Vec::new());
    for m in &machines {
        let queries = app.cfg.queries_of(m);
        let checks = app.cfg.machines[m].checks.iter().map(|c| c.signal.clone());
        match &q.signal {
            Some(s) if queries.contains_key(s) => pairs.push((m.clone(), s.clone())),
            Some(s) => {
                if checks.into_iter().any(|c| &c == s) {
                    none.push(json!({"machine": m, "signal": s}));
                }
            }
            None => {
                pairs.extend(queries.into_keys().map(|s| (m.clone(), s)));
                none.extend(checks.map(|s| json!({"machine": m, "signal": s})));
            }
        }
    }
    let timeout = app.cfg.metrics.timeout_ms.max(10_000);
    let a = app.clone();
    let results = tokio::task::spawn_blocking(move || {
        std::thread::scope(|sc| {
            let hs: Vec<_> = pairs
                .iter()
                .map(|(m, s)| sc.spawn(|| history(&a.cfg, m, s, start, end, step, timeout)))
                .collect();
            pairs
                .iter()
                .zip(hs)
                .map(|((m, s), h)| {
                    (
                        m.clone(),
                        s.clone(),
                        h.join().unwrap_or_else(|_| Err("panicked".into())),
                    )
                })
                .collect::<Vec<_>>()
        })
    })
    .await
    .unwrap_or_default();
    let (mut series, mut errors) = (Vec::new(), Vec::new());
    for (m, s, r) in results {
        match r {
            Ok(Some(points)) => series.push(json!({"machine": m, "signal": s, "points": points})),
            Ok(None) => {}
            Err(e) => errors.push(format!("{m} {s}: {e}")),
        }
    }
    Json(json!({"start": start, "end": end, "step": step, "series": series, "no_history": none, "errors": errors}))
        .into_response()
}

/// GET /rules: the rules of every machine and job (signal, min, max, because, jobs) and the machines each job can
/// run on, for drawing thresholds; no URLs, queries or other configuration.
async fn list_rules(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let machines: serde_json::Map<_, _> = app
        .cfg
        .machines
        .iter()
        .map(|(n, m)| (n.clone(), json!({"rules": m.rules})))
        .collect();
    let jobs: serde_json::Map<_, _> = app
        .cfg
        .jobs
        .iter()
        .map(|(n, j)| {
            let on: Vec<&String> = app
                .cfg
                .machines
                .iter()
                .filter(|(_, m)| m.jobs.contains_key(n))
                .map(|(k, _)| k)
                .collect();
            (n.clone(), json!({"rules": j.rules, "machines": on}))
        })
        .collect();
    Json(json!({"machines": machines, "jobs": jobs}))
}

#[derive(Deserialize)]
struct EventsQuery {
    /// How far back, in seconds (default and at most the 7 days kept).
    seconds: Option<u64>,
    machine: Option<String>,
    job: Option<String>,
}

/// GET /events?seconds=&machine=&job=: what happened (leases, holds, usable or not), oldest first.
async fn list_events(State(app): State<Arc<App>>, Query(q): Query<EventsQuery>) -> Json<serde_json::Value> {
    let t = now();
    let since = t.saturating_sub(q.seconds.unwrap_or(EVENT_SECONDS).min(EVENT_SECONDS));
    let mut book = app.leases.lock().unwrap();
    book.active(t); // note what ran out
    let events: Vec<_> = book
        .events(since)
        .iter()
        .filter(|e| q.machine.as_ref().is_none_or(|m| &e.machine == m))
        .filter(|e| q.job.as_ref().is_none_or(|j| e.job.as_ref() == Some(j)))
        .collect();
    Json(json!({"now": t, "since": since, "kept_seconds": EVENT_SECONDS, "events": events}))
}

async fn list_holds(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    Json(json!(app.leases.lock().unwrap().holds(now())))
}

async fn end_hold(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let mut book = app.leases.lock().unwrap();
    if book.unhold(&id, now()) {
        app.save(&mut book);
        StatusCode::NO_CONTENT.into_response()
    } else {
        err(StatusCode::NOT_FOUND, format!("no hold {id}"))
    }
}

fn router(app: Arc<App>) -> Router {
    let mut r = Router::new();
    if app.cfg.ui.enabled {
        r = r.route("/ui", get(ui_html)).route("/ui/{*file}", get(ui_file));
    }
    r.route("/health", get(health))
        .route("/jobs", get(list_jobs))
        .route("/machines", get(machines))
        .route("/assess", get(assess_job))
        .route("/pick", post(pick_job))
        .route("/spread", post(spread_job))
        .route("/rank", get(rank_job))
        .route("/leases", get(list_leases))
        .route("/leases/{id}/renew", post(renew_lease))
        .route("/leases/{id}", delete(release_lease))
        .route("/holds", post(add_hold).get(list_holds))
        .route("/history", get(signal_history))
        .route("/rules", get(list_rules))
        .route("/events", get(list_events))
        .route("/holds/{id}", delete(end_hold))
        .layer(middleware::from_fn_with_state(app.clone(), require_key))
        .with_state(app)
}

/// tasukeai pick: ask a running server; print "machine lease-id", or the reasons and exit 75.
fn pick_remote(server: &str, job: &str) -> anyhow::Result<()> {
    let url = format!("{}/pick", server.trim_end_matches('/'));
    match client("POST", &url)?.query("job", job).call() {
        Ok(r) => {
            let v: serde_json::Value = r.into_json()?;
            println!(
                "{} {}",
                v["machine"].as_str().unwrap_or(""),
                v["lease"]["id"].as_str().unwrap_or("")
            );
            Ok(())
        }
        Err(ureq::Error::Status(409, r)) => {
            let v: serde_json::Value = r.into_json().unwrap_or_default();
            for rej in v["assessment"]["rejected"].as_array().into_iter().flatten() {
                let reasons: Vec<&str> = rej["reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str())
                    .collect();
                eprintln!("{}: {}", rej["machine"].as_str().unwrap_or(""), reasons.join("; "));
            }
            std::process::exit(NONE_FREE)
        }
        Err(e) => Err(e.into()),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // Commands that talk to a running server need no configuration
    match &cli.cmd {
        Cmd::Health { addr } => return health_check(addr),
        Cmd::Pick { job, server } => {
            let (job, server) = (job.clone(), server.clone());
            return tokio::task::spawn_blocking(move || pick_remote(&server, &job)).await?;
        }
        Cmd::Release { lease, server } => {
            let url = format!("{}/leases/{lease}", server.trim_end_matches('/'));
            tokio::task::spawn_blocking(move || client("DELETE", &url)?.call().map(drop).map_err(anyhow::Error::from))
                .await??;
            return Ok(());
        }
        Cmd::Hold {
            machine,
            job,
            minutes,
            note,
            server,
        } => {
            let url = format!("{}/holds", server.trim_end_matches('/'));
            let body = json!({"machine": machine, "job": job, "minutes": minutes, "note": note});
            let v: serde_json::Value =
                tokio::task::spawn_blocking(move || match client("POST", &url)?.send_json(body) {
                    Ok(r) => r.into_json().map_err(anyhow::Error::from),
                    Err(ureq::Error::Status(_, r)) => {
                        let v: serde_json::Value = r.into_json().unwrap_or_default();
                        Err(anyhow::anyhow!("{}", v["error"].as_str().unwrap_or("refused")))
                    }
                    Err(e) => Err(e.into()),
                })
                .await??;
            println!("{}", v["id"].as_str().unwrap_or(""));
            return Ok(());
        }
        Cmd::Unhold { hold, server } => {
            let url = format!("{}/holds/{hold}", server.trim_end_matches('/'));
            tokio::task::spawn_blocking(move || client("DELETE", &url)?.call().map(drop).map_err(anyhow::Error::from))
                .await??;
            return Ok(());
        }
        Cmd::Holds { server } => {
            let url = format!("{}/holds", server.trim_end_matches('/'));
            let v: serde_json::Value = tokio::task::spawn_blocking(move || {
                client("GET", &url)?.call()?.into_json().map_err(anyhow::Error::from)
            })
            .await??;
            println!("{}", serde_json::to_string_pretty(&v)?);
            return Ok(());
        }
        _ => {}
    }
    let cfg = Config::from_file(&cli.config).with_context(|| format!("loading {}", cli.config.display()))?;
    match cli.cmd {
        Cmd::Check => {
            for (name, m) in &cfg.machines {
                println!(
                    "machine {name}: priority {}, {}, jobs {:?}",
                    m.priority, m.accel, m.jobs
                );
            }
            for (name, j) in &cfg.jobs {
                println!("job {name}: {:?}", j.mode);
            }
        }
        Cmd::Assess { job } => {
            let c = tokio::task::spawn_blocking({
                let cfg = cfg.clone();
                move || collect(&cfg, now())
            })
            .await?;
            for e in &c.errors {
                eprintln!("signal: {e}");
            }
            let a = assess(&cfg, &job, &c.snapshot, &[], &[], now())?;
            println!("{}", serde_json::to_string_pretty(&a)?);
        }
        Cmd::Signals => {
            let c = tokio::task::spawn_blocking({
                let cfg = cfg.clone();
                move || collect(&cfg, now())
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&c)?);
        }
        Cmd::Serve { listen } => {
            let key = api_key_from_env()?;
            let listener = tokio::net::TcpListener::bind(&listen)
                .await
                .with_context(|| format!("listening on {listen}"))?;
            eprintln!("tasukeai listening on {listen}");
            if key.is_none() {
                eprintln!(
                    "tasukeai: no {API_KEY_ENV}: the API has no authentication, anyone who reaches the port can use it"
                );
            }
            let app = App::with_key(cfg, key)?;
            if let Some(p) = &app.state {
                eprintln!("tasukeai keeps leases and holds in {}", p.display());
            }
            app.refresh_in_background();
            axum::serve(listener, router(app))
                .with_graceful_shutdown(shutdown())
                .await?;
        }
        Cmd::Health { .. }
        | Cmd::Pick { .. }
        | Cmd::Release { .. }
        | Cmd::Hold { .. }
        | Cmd::Unhold { .. }
        | Cmd::Holds { .. } => unreachable!(),
    }
    Ok(())
}

/// Ctrl-C, or SIGTERM from a container runtime (as PID 1 in a container, a signal without a handler is ignored).
async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await.ok();
    eprintln!("tasukeai stopping");
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"
[machines.a]
priority = 1
accel = "cuda"
jobs = { big = 1, many = 2, chat = 1 }
endpoints = { llm = "http://a/v1" }
[machines.b]
priority = 2
accel = "cuda"
jobs = { many = 1, chat = 1 }
endpoints = { llm = "http://b/v1" }
[jobs.big]
mode = "exclusive"
[jobs.many]
mode = "spread"
endpoint = "llm"
[jobs.chat]
mode = "rank"
endpoint = "llm"
"#;

    /// The real router on a random port, called over HTTP.
    async fn server() -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(l, router(App::new(Config::from_toml(CFG).unwrap()).unwrap()))
                .await
                .unwrap()
        });
        format!("http://{addr}")
    }

    fn call(method: &str, url: &str) -> (u16, serde_json::Value) {
        match ureq::request(method, url).call() {
            Ok(r) => (r.status(), r.into_json().unwrap_or_default()),
            Err(ureq::Error::Status(s, r)) => (s, r.into_json().unwrap_or_default()),
            Err(e) => panic!("{e}"),
        }
    }

    /// The real router with an API key, on a random port.
    async fn server_with_key(key: &str) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = App::with_key(Config::from_toml(CFG).unwrap(), Some(key.into())).unwrap();
        tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
        format!("http://{addr}")
    }

    fn status(r: Result<ureq::Response, ureq::Error>) -> u16 {
        match r {
            Ok(r) => r.status(),
            Err(ureq::Error::Status(s, _)) => s,
            Err(e) => panic!("{e}"),
        }
    }

    /// The real router with this configuration text and API key, on a random port.
    async fn server_with(cfg: &str, key: Option<&str>) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = App::with_key(Config::from_toml(cfg).unwrap(), key.map(String::from)).unwrap();
        tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn events_over_http() {
        let on = server().await;
        tokio::task::spawn_blocking(move || {
            let p: serde_json::Value = ureq::post(&format!("{on}/pick?job=big"))
                .call()
                .unwrap()
                .into_json()
                .unwrap();
            let id = p["lease"]["id"].as_str().unwrap().to_string();
            assert_eq!(status(ureq::delete(&format!("{on}/leases/{id}")).call()), 204);
            let v: serde_json::Value = ureq::get(&format!("{on}/events?machine=a"))
                .call()
                .unwrap()
                .into_json()
                .unwrap();
            let kinds: Vec<_> = v["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["kind"].clone())
                .collect();
            assert_eq!(kinds, vec![json!("lease_taken"), json!("lease_released")]);
            assert_eq!(v["events"][0]["job"], "big");
            assert_eq!(v["kept_seconds"], 604800);
            let none: serde_json::Value = ureq::get(&format!("{on}/events?job=chat"))
                .call()
                .unwrap()
                .into_json()
                .unwrap();
            assert_eq!(none["events"], json!([]));
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rules_for_thresholds() {
        let cfg = "[machines.a]\npriority = 1\naccel = \"cuda\"\njobs = { big = 1 }\nendpoints = { llm = \"http://a/v1\" }\n\
                   rules = [{ signal = \"idle_seconds\", min = 300, because = \"someone is using it\", jobs = [\"big\"] }]\n\
                   [machines.b]\npriority = 2\naccel = \"cuda\"\n\
                   [jobs.big]\nmode = \"exclusive\"\nrules = [{ signal = \"vram_free_gb\", min = 10 }]\n";
        let on = server_with(cfg, None).await;
        tokio::task::spawn_blocking(move || {
            let v: serde_json::Value = ureq::get(&format!("{on}/rules")).call().unwrap().into_json().unwrap();
            assert_eq!(
                v["machines"]["a"]["rules"],
                json!([{"signal": "idle_seconds", "min": 300.0, "max": null, "because": "someone is using it", "jobs": ["big"]}])
            );
            assert_eq!(v["machines"]["b"]["rules"], json!([]));
            assert_eq!(v["jobs"]["big"]["rules"][0]["min"], 10.0);
            assert_eq!(v["jobs"]["big"]["machines"], json!(["a"]), "only where the job has a slot");
            assert!(!v.to_string().contains("http://a/v1"), "no endpoints or other configuration");
        })
        .await
        .unwrap();
    }

    /// A metrics server that answers every range query with two points and records nothing else.
    fn fake_metrics() -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("/api/v1/query_range?") {
                    r#"{"status":"success","data":{"resultType":"matrix","result":[{"metric":{},"values":[[100,"1"],[160,"0"]]}]}}"#
                } else {
                    r#"{"status":"success","data":{"resultType":"vector","result":[]}}"#
                };
                let _ = s.write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                        .as_bytes(),
                );
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn history_of_configured_queries() {
        let p = fake_metrics();
        let cfg = format!(
            "[metrics]\nurl = \"{p}\"\n[machines.a]\npriority = 1\naccel = \"cpu\"\nqueries = {{ up = 'up{{instance=\"a\"}}' }}\n\
             checks = [{{ signal = \"llm_up\", url = \"http://127.0.0.1:9/\" }}]\n\
             [machines.b]\npriority = 2\naccel = \"cpu\"\nqueries = {{ up = 'up{{instance=\"b\"}}' }}\n"
        );
        let on = server_with(&cfg, None).await;
        tokio::task::spawn_blocking(move || {
            let get = |q: &str| -> serde_json::Value {
                ureq::get(&format!("{on}/history?{q}"))
                    .call()
                    .unwrap()
                    .into_json()
                    .unwrap()
            };
            let v = get("signal=up&seconds=3600&end=7200");
            assert_eq!(v["step"], 15, "an hour in about 1000 points, at least 15 s");
            assert_eq!(v["start"], 3600);
            let ms: Vec<_> = v["series"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["machine"].clone())
                .collect();
            assert_eq!(ms, vec![json!("a"), json!("b")], "one signal on every machine");
            assert_eq!(v["series"][0]["points"], json!([[100, 1.0], [160, 0.0]]));
            let v = get("machine=a&seconds=604800&end=700000");
            assert_eq!(v["step"], 605, "7 days in about 1000 points");
            assert_eq!(v["series"].as_array().unwrap().len(), 1);
            assert_eq!(
                v["no_history"],
                json!([{"machine": "a", "signal": "llm_up"}]),
                "checks keep no history"
            );
            assert_eq!(status(ureq::get(&format!("{on}/history")).call()), 400);
            assert_eq!(status(ureq::get(&format!("{on}/history?machine=zz")).call()), 404);
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_page_only_when_enabled() {
        let off = server().await;
        let on = server_with(&format!("[ui]\nenabled = true\n{CFG}"), None).await;
        let keyed = server_with(&format!("[ui]\nenabled = true\n{CFG}"), Some("s3cret")).await;
        tokio::task::spawn_blocking(move || {
            assert_eq!(status(ureq::get(&format!("{off}/ui")).call()), 404, "off by default");
            let r = ureq::get(&format!("{on}/ui")).call().unwrap();
            assert!(r.content_type().starts_with("text/html"));
            assert!(r.into_string().unwrap().contains("ui/app.mjs"));
            for f in [
                "app.mjs",
                "style.css",
                "icon.svg",
                "vendor/preact.mjs",
                "vendor/preact-hooks.mjs",
                "vendor/htm.mjs",
                "vendor/uPlot.iife.min.js",
                "vendor/uPlot.min.css",
                "vendor/d3.min.js",
                "vendor/plot.umd.min.js",
            ] {
                assert_eq!(status(ureq::get(&format!("{on}/ui/{f}")).call()), 200, "{f}");
            }
            let js = ureq::get(&format!("{on}/ui/vendor/htm.mjs")).call().unwrap();
            assert!(
                js.content_type().starts_with("text/javascript"),
                "modules need a JavaScript type"
            );
            assert_eq!(status(ureq::get(&format!("{on}/ui/nothing.js")).call()), 404);
            // what the page reads
            let v: serde_json::Value = ureq::get(&format!("{on}/jobs")).call().unwrap().into_json().unwrap();
            assert_eq!(
                v["jobs"],
                json!([{"name": "big", "mode": "exclusive"}, {"name": "chat", "mode": "rank"},
                                         {"name": "many", "mode": "spread"}])
            );
            let m: serde_json::Value = ureq::get(&format!("{on}/machines"))
                .call()
                .unwrap()
                .into_json()
                .unwrap();
            assert!(m["now"].as_u64().unwrap() > 0, "the server's clock for signal ages");
            // with a key: the page's files need none, its data does
            assert_eq!(status(ureq::get(&format!("{keyed}/ui")).call()), 200);
            assert_eq!(status(ureq::get(&format!("{keyed}/ui/app.mjs")).call()), 200);
            assert_eq!(status(ureq::get(&format!("{keyed}/jobs")).call()), 401);
            assert_eq!(
                status(request_with("GET", &format!("{keyed}/jobs"), Some("s3cret")).call()),
                200
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn api_key_when_set() {
        let base = server_with_key("s3cret").await;
        tokio::task::spawn_blocking(move || {
            assert_eq!(
                status(ureq::get(&format!("{base}/health")).call()),
                200,
                "health needs no key"
            );
            assert_eq!(status(ureq::get(&format!("{base}/rank?job=chat")).call()), 401);
            assert_eq!(
                status(request_with("GET", &format!("{base}/rank?job=chat"), Some("wrong")).call()),
                401
            );
            assert_eq!(
                status(request_with("GET", &format!("{base}/rank?job=chat"), Some("s3cret")).call()),
                200
            );
            let r = ureq::get(&format!("{base}/machines")).set("X-API-Key", "s3cret").call();
            assert_eq!(status(r), 200, "X-API-Key works too");
            // the client of the CLI commands: pick, then release, with the key
            let v: serde_json::Value = request_with("POST", &format!("{base}/pick?job=big"), Some("s3cret"))
                .call()
                .unwrap()
                .into_json()
                .unwrap();
            let id = v["lease"]["id"].as_str().unwrap();
            assert_eq!(status(ureq::delete(&format!("{base}/leases/{id}")).call()), 401);
            assert_eq!(
                status(request_with("DELETE", &format!("{base}/leases/{id}"), Some("s3cret")).call()),
                204
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_key_no_authentication() {
        let base = server().await;
        tokio::task::spawn_blocking(move || {
            assert_eq!(status(ureq::get(&format!("{base}/rank?job=chat")).call()), 200);
            assert_eq!(
                status(request_with("GET", &format!("{base}/rank?job=chat"), Some("any")).call()),
                200
            );
        })
        .await
        .unwrap();
    }

    #[test]
    fn api_key_from_the_environment() {
        assert_eq!(parse_key(Err(std::env::VarError::NotPresent)).unwrap(), None);
        assert_eq!(parse_key(Ok(" k ".into())).unwrap(), Some("k".into()));
        assert!(parse_key(Ok("".into())).is_err(), "set but empty: refuse to start");
        assert!(parse_key(Ok("  ".into())).is_err());
        assert!(same_key(b"abc", b"abc") && !same_key(b"abc", b"abd") && !same_key(b"abc", b"ab"));
    }

    /// A server that answers every request with this JSON body.
    fn fake_json(body: &'static str) -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pick_a_machine_that_has_the_model() {
        let a = fake_json(r#"{"data": [{"id": "small:1b"}]}"#);
        let b = fake_json(r#"{"data": [{"id": "small:1b"}, {"id": "big:12b"}]}"#);
        let base = server_with(
            &format!(
                "[machines.a]\npriority = 1\naccel = \"metal\"\njobs = {{ eval = 1, fill = 2 }}\n\
                 models = {{ url = \"{a}/v1/models\" }}\n\
                 [machines.b]\npriority = 2\naccel = \"metal\"\njobs = {{ eval = 1, fill = 2 }}\n\
                 models = {{ url = \"{b}/v1/models\" }}\n\
                 [machines.c]\npriority = 3\naccel = \"metal\"\njobs = {{ eval = 1 }}\n\
                 [jobs.eval]\nmode = \"exclusive\"\n[jobs.fill]\nmode = \"spread\"\n"
            ),
            None,
        )
        .await;
        tokio::task::spawn_blocking(move || {
            let (s, v) = call("POST", &format!("{base}/pick?job=eval&model=big:12b"));
            assert_eq!((s, v["machine"].as_str()), (200, Some("b")), "{v}");
            let why = v["assessment"]["rejected"].to_string();
            assert!(
                why.contains("model:big:12b unknown (the model is not on this machine)"),
                "{why}"
            );
            let id = v["lease"]["id"].as_str().unwrap().to_string();
            // b is taken and nobody else has the model (c reads no models: unknown), so the next one waits
            assert_eq!(call("POST", &format!("{base}/pick?job=eval&model=big:12b")).0, 409);
            // a renew does not ask for the model again
            assert_eq!(call("POST", &format!("{base}/leases/{id}/renew")).0, 200);
            let (s, v) = call("POST", &format!("{base}/spread?job=fill&count=4&model=small:1b"));
            let on: Vec<_> = v["leases"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["machine"].clone())
                .collect();
            assert_eq!((s, on), (200, vec![json!("a"), json!("a")]), "b is held by eval: {v}");
            let (_, v) = call("GET", &format!("{base}/assess?job=eval&model=small:1b&min.models=2"));
            assert_eq!(v["usable"], json!([]), "a has 1 model, b is leased: {v}");
            assert_eq!(call("POST", &format!("{base}/pick?job=eval&min.models=x")).0, 400);
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn leases_over_http() {
        let base = server().await;
        tokio::task::spawn_blocking(move || {
            let (s, v) = call("POST", &format!("{base}/pick?job=big"));
            assert_eq!((s, v["machine"].as_str()), (200, Some("a")));
            let id = v["lease"]["id"].as_str().unwrap().to_string();
            let (s, v) = call("POST", &format!("{base}/pick?job=big"));
            assert_eq!(s, 409);
            assert!(v["assessment"]["rejected"].to_string().contains("leased"));
            // the exclusive lease holds machine a for every job
            let (s, v) = call("POST", &format!("{base}/spread?job=many&count=5"));
            assert_eq!((s, v["leases"].as_array().unwrap().len()), (200, 1));
            assert_eq!(v["leases"][0]["machine"], "b");
            let (_, v) = call("GET", &format!("{base}/rank?job=chat"));
            assert_eq!(v["machines"], json!(["a", "b"]), "rank ignores leases");
            let (s, v) = call("POST", &format!("{base}/leases/{id}/renew"));
            assert_eq!((s, v["id"].as_str()), (200, Some(id.as_str())));
            assert_eq!(call("GET", &format!("{base}/leases")).1.as_array().unwrap().len(), 2);
            assert_eq!(call("DELETE", &format!("{base}/leases/{id}")).0, 204);
            assert_eq!(call("DELETE", &format!("{base}/leases/{id}")).0, 404);
            assert_eq!(call("POST", &format!("{base}/pick?job=big")).1["machine"], "a");
            assert_eq!(
                call("POST", &format!("{base}/pick?job=chat")).0,
                400,
                "chat is a rank job"
            );
        })
        .await
        .unwrap();
    }

    fn send(method: &str, url: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
        match ureq::request(method, url).send_json(body) {
            Ok(r) => (r.status(), r.into_json().unwrap_or_default()),
            Err(ureq::Error::Status(s, r)) => (s, r.into_json().unwrap_or_default()),
            Err(e) => panic!("{e}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_file_survives_a_restart() {
        let path = std::env::temp_dir().join(format!("tasukeai-http-{}.json", std::process::id()));
        let cfg = format!("[state]\npath = {:?}\n{CFG}", path.display().to_string());
        let start = |cfg: String| async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            let app = App::new(Config::from_toml(&cfg).unwrap()).unwrap();
            let task = tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
            (format!("http://{addr}"), task)
        };
        let (base, first) = start(cfg.clone()).await;
        let b = base.clone();
        tokio::task::spawn_blocking(move || {
            assert_eq!(
                send(
                    "POST",
                    &format!("{b}/holds"),
                    json!({"machine": "a", "job": "many", "note": "fan"})
                )
                .0,
                201
            );
            assert_eq!(call("POST", &format!("{b}/pick?job=big")).0, 200);
        })
        .await
        .unwrap();
        first.abort();
        let (base, _second) = start(cfg).await; // as after a restart: everything comes from the file
        tokio::task::spawn_blocking(move || {
            let holds = call("GET", &format!("{base}/holds")).1;
            assert_eq!(holds[0]["note"], "fan");
            assert_eq!(call("GET", &format!("{base}/leases")).1.as_array().unwrap().len(), 1);
            assert_eq!(
                call("POST", &format!("{base}/pick?job=big")).0,
                409,
                "a is still leased"
            );
        })
        .await
        .unwrap();
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn caller_rules_over_http() {
        let base = server().await;
        tokio::task::spawn_blocking(move || {
            // no machine reports vram_free_gb here: a rule of the caller on it fails closed, with the reason
            let (s, v) = call("GET", &format!("{base}/rank?job=chat&min.vram_free_gb=10"));
            assert_eq!((s, v["machines"].clone()), (200, json!([])));
            assert!(
                v["assessment"]["rejected"]
                    .to_string()
                    .contains("vram_free_gb unknown (asked by the caller)"),
                "{v}"
            );
            assert_eq!(
                call("GET", &format!("{base}/assess?job=chat&max.gpu_temp_celsius=80")).1["usable"],
                json!([])
            );
            assert_eq!(
                call("GET", &format!("{base}/rank?job=chat&min.vram_free_gb=lots")).0,
                400
            );
            assert_eq!(
                call("GET", &format!("{base}/rank?job=chat")).1["machines"],
                json!(["a", "b"]),
                "without them as before"
            );
            // another order for one request; the answer says which order it used
            let (s, v) = call("GET", &format!("{base}/rank?job=chat&order=energy"));
            assert_eq!((s, v["assessment"]["order"].clone()), (200, json!("energy")), "{v}");
            assert_eq!(call("GET", &format!("{base}/rank?job=chat&order=fastest")).0, 400);
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn renew_refuses_a_machine_that_no_longer_passes() {
        let base = server().await;
        tokio::task::spawn_blocking(move || {
            let (_, v) = call("POST", &format!("{base}/spread?job=many&count=3"));
            let b = v["leases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|l| l["machine"] == "b")
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(call("POST", &format!("{base}/leases/{b}/renew")).0, 200);
            let (s, _) = send(
                "POST",
                &format!("{base}/holds"),
                json!({"machine": "b", "note": "game"}),
            );
            assert_eq!(s, 201);
            let (s, v) = call("POST", &format!("{base}/leases/{b}/renew"));
            assert_eq!((s, v["error"].as_str()), (409, Some("revoked")));
            assert!(v["reasons"].to_string().contains("game"), "{v}");
            assert_eq!(
                call("POST", &format!("{base}/leases/{b}/renew")).0,
                404,
                "the lease is gone"
            );
            assert_eq!(
                call("GET", &format!("{base}/leases")).1.as_array().unwrap().len(),
                2,
                "a keeps its two"
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn holds_and_endpoints_over_http() {
        let base = server().await;
        tokio::task::spawn_blocking(move || {
            // leases and rank carry the job's endpoint
            let (_, v) = call("POST", &format!("{base}/spread?job=many&count=1"));
            assert_eq!(v["leases"][0]["endpoint"], "http://a/v1");
            assert!(
                call("POST", &format!("{base}/pick?job=big")).1["lease"]
                    .get("endpoint")
                    .is_none(),
                "big names no endpoint"
            );
            let (_, v) = call("GET", &format!("{base}/rank?job=chat"));
            assert_eq!(v["endpoints"], json!(["http://a/v1", "http://b/v1"]));
            // a hold on a keeps it out of rank, with the note in the reason
            let (s, h) = send(
                "POST",
                &format!("{base}/holds"),
                json!({"machine": "a", "minutes": 60, "note": "game"}),
            );
            assert_eq!(s, 201);
            let (_, v) = call("GET", &format!("{base}/rank?job=chat"));
            assert_eq!(v["machines"], json!(["b"]));
            assert!(v["assessment"]["rejected"].to_string().contains("held by hand"), "{v}");
            assert_eq!(
                v["assessment"]["rejected"][0]["endpoint"], "http://a/v1",
                "left-out machines show their endpoint too"
            );
            assert!(v["assessment"]["rejected"].to_string().contains("game"));
            assert_eq!(call("GET", &format!("{base}/holds")).1.as_array().unwrap().len(), 1);
            assert_eq!(
                send("POST", &format!("{base}/holds"), json!({"machine": "nope"})).0,
                400
            );
            let id = h["id"].as_str().unwrap();
            assert_eq!(call("DELETE", &format!("{base}/holds/{id}")).0, 204);
            assert_eq!(call("DELETE", &format!("{base}/holds/{id}")).0, 404);
            assert_eq!(
                call("GET", &format!("{base}/rank?job=chat")).1["machines"],
                json!(["a", "b"])
            );
        })
        .await
        .unwrap();
    }

    /// A machine whose check never answers (as a machine that is off): with the background refresh, /rank answers at
    /// once, also after the cache time has passed; it does not wait for the check's timeout.
    #[tokio::test(flavor = "multi_thread")]
    async fn rank_does_not_wait_for_a_slow_check() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); // accepts, never answers
        let cfg = format!(
            "[metrics]\ncache_seconds = 1\n{CFG}\n[[machines.b.checks]]\nsignal = \"slow\"\nurl = \"http://{}/\"\ntimeout_ms = 1500\n",
            silent.local_addr().unwrap()
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let app = App::new(Config::from_toml(&cfg).unwrap()).unwrap();
        app.refresh_in_background();
        tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
        tokio::time::sleep(Duration::from_millis(2000)).await; // the first round (one slow check) is done
        for _ in 0..3 {
            let b = base.clone();
            let took = tokio::task::spawn_blocking(move || {
                let t = Instant::now();
                assert_eq!(call("GET", &format!("{b}/rank?job=chat")).0, 200);
                t.elapsed()
            })
            .await
            .unwrap();
            assert!(took < Duration::from_millis(500), "/rank took {took:?}");
            tokio::time::sleep(Duration::from_millis(1100)).await; // past cache_seconds
        }
    }
}
