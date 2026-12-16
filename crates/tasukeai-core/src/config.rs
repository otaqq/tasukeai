//! Configuration: machines (static facts, rules, job slots) and job kinds (needs, mode). One TOML file, the same for
//! the library and the process.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {0}: {1}")]
    Read(String, std::io::Error),
    #[error("bad configuration: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("bad configuration: {0}")]
    Invalid(String),
}

/// How a job kind is placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// One machine for one job, in priority order, with a lease.
    Exclusive,
    /// Up to N assignments over the machines' slots, in priority order, each with a lease.
    Spread,
    /// The usable machines in order, no lease (short requests).
    Rank,
}

/// The order in which the usable machines of a job are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    /// By the machines' `priority` (then name).
    #[default]
    Priority,
    /// By the energy one unit of the job takes there (`watts` of the machine x `seconds` of the job on it), least
    /// first; machines without both values follow in priority order.
    Energy,
}

/// A rule a machine must pass: a signal compared with a bound. A missing or stale signal fails the rule.
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
pub struct Rule {
    pub signal: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// Shown in the reason when the rule fails, e.g. "someone is using it".
    #[serde(default)]
    pub because: Option<String>,
    /// Only for these jobs (a machine rule such as "nobody is using it" for long batch work, but not for short chat
    /// requests). None: every job.
    #[serde(default)]
    pub jobs: Option<Vec<String>>,
}

impl Rule {
    /// Whether the rule counts for `job`.
    pub fn applies_to(&self, job: &str) -> bool {
        self.jobs.as_ref().is_none_or(|js| js.iter().any(|j| j == job))
    }
}

/// A quick HTTP check at decision time: the signal is 1 when the URL answers 2xx in time and 0 when it does not; with
/// `json`, the number (or boolean) at that JSON pointer instead, e.g. "/vram_free_mb".
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Check {
    pub signal: String,
    pub url: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub json: Option<String>,
}

/// Where to read the models a machine serves: a JSON list of objects, e.g. an OpenAI-compatible /v1/models
/// (`{"data": [{"id": ...}]}`, the default) or Ollama's /api/tags (list = "/models", field = "name"). Read with
/// the other signals; each model gives the signal `model:<name>` = 1 and their number the signal `models`, so a
/// request can ask for a machine that has a model (`model=<name>`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Models {
    pub url: String,
    /// JSON pointer to the list.
    #[serde(default = "default_models_list")]
    pub list: String,
    /// The field of each entry that holds the model's name.
    #[serde(default = "default_models_field")]
    pub field: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

fn default_models_list() -> String {
    "/data".into()
}

fn default_models_field() -> String {
    "id".into()
}

/// The signal that is 1 on a machine serving `model` (see `Models`).
pub fn model_signal(model: &str) -> String {
    format!("model:{model}")
}

/// Where signals come from: a Prometheus-compatible query API (Prometheus, VictoriaMetrics, Thanos ...).
#[derive(Debug, Clone, Deserialize)]
pub struct Metrics {
    /// Base URL, e.g. http://prometheus:9090 (the API is under /api/v1/query). None: only HTTP checks.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// The process keeps collected signals this long before asking again.
    #[serde(default = "default_cache")]
    pub cache_seconds: u64,
}

impl Default for Metrics {
    fn default() -> Self {
        Metrics {
            url: None,
            timeout_ms: default_timeout(),
            cache_seconds: default_cache(),
        }
    }
}

fn default_timeout() -> u64 {
    3000
}

fn default_cache() -> u64 {
    10
}

#[derive(Debug, Clone, Deserialize)]
pub struct Machine {
    /// Lower is tried first.
    pub priority: i64,
    /// cuda, rocm, metal, cpu ...
    pub accel: String,
    #[serde(default)]
    pub vram_gb: f64,
    #[serde(default)]
    pub ram_gb: f64,
    /// Owner rules: apply to every job on this machine.
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Job kinds installed here, with how many can run at once (slots).
    #[serde(default)]
    pub jobs: BTreeMap<String, u32>,
    /// The value of the `instance` label of its metrics; defaults to the machine's name.
    #[serde(default)]
    pub instance: Option<String>,
    /// Presets whose signals this machine has (built-in node, node_darwin, windows, otel, or the configuration's own);
    /// later ones win for the same signal.
    #[serde(default)]
    pub presets: Vec<String>,
    /// Signals of this machine only (PromQL, {instance} replaced); they win over presets.
    #[serde(default)]
    pub queries: BTreeMap<String, String>,
    #[serde(default)]
    pub checks: Vec<Check>,
    /// Where to read the models it serves (see `Models`).
    #[serde(default)]
    pub models: Option<Models>,
    /// Named addresses of services on this machine, e.g. llm = "http://desk:11434/v1". A job that names one gets
    /// its URL with each lease (and in rank answers), so callers keep no address table of their own.
    #[serde(default)]
    pub endpoints: BTreeMap<String, String>,
    /// Power while working, in watts, measured once (what it covers, the accelerator or the wall, is up to the
    /// configuration). Used by jobs with order = "energy".
    #[serde(default)]
    pub watts: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Job {
    pub mode: Mode,
    /// Accelerators the job can use; empty means any.
    #[serde(default)]
    pub accel: Vec<String>,
    /// Installed VRAM / RAM the job needs at least (static check; usable amounts are rules on signals).
    #[serde(default)]
    pub vram_gb: f64,
    #[serde(default)]
    pub ram_gb: f64,
    /// Rules of the job, on top of the machine's.
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// How long a lease lasts, in seconds.
    #[serde(default = "default_lease")]
    pub lease_seconds: u64,
    /// The machine endpoint this job sends its work to (a key of [machines.x.endpoints]); every machine with a slot
    /// for the job must have it.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// How the usable machines are ordered; a request may ask for another order.
    #[serde(default)]
    pub order: Order,
    /// Seconds one unit of this job takes on each machine (measured once; any unit, the same for every machine).
    /// With the machine's `watts`, the energy for order = "energy".
    #[serde(default)]
    pub seconds: BTreeMap<String, f64>,
    /// Jobs that must not hold the same machine at the same time as this one (both ways: naming it on one is enough).
    #[serde(default)]
    pub not_with: Vec<String>,
}

impl Job {
    /// Joules one unit of this job takes on `machine`, when both its watts and its seconds are known.
    pub fn energy_on(&self, machine: &str, m: &Machine) -> Option<f64> {
        Some(m.watts? * self.seconds.get(machine)?)
    }
}

fn default_lease() -> u64 {
    600
}

/// Where the process keeps its leases and holds across restarts.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct State {
    /// A JSON file, written whole on each change (to a temporary file, then renamed). None: memory only.
    #[serde(default)]
    pub path: Option<String>,
}

/// The admin page at /ui (static files; the browser reads the JSON API).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Ui {
    /// Serve the page. Off by default: a node that does not serve it adds no routes.
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// Signals older than this many seconds count as unknown.
    #[serde(default = "default_stale")]
    pub stale_after_seconds: u64,
    #[serde(default)]
    pub metrics: Metrics,
    /// Presets of this configuration, added to (and overriding) the built-in ones.
    #[serde(default)]
    pub presets: BTreeMap<String, BTreeMap<String, String>>,
    pub machines: BTreeMap<String, Machine>,
    #[serde(default)]
    pub jobs: BTreeMap<String, Job>,
    #[serde(default)]
    pub state: State,
    #[serde(default)]
    pub ui: Ui,
}

fn default_stale() -> u64 {
    120
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let mut c: Config = toml::from_str(text)?;
        let builtin: BTreeMap<String, BTreeMap<String, String>> =
            toml::from_str(include_str!("presets.toml")).expect("built-in presets parse");
        for (name, signals) in builtin {
            let own = c.presets.remove(&name).unwrap_or_default();
            let mut merged = signals;
            merged.extend(own);
            c.presets.insert(name, merged);
        }
        c.validate()?;
        Ok(c)
    }

    /// The PromQL expression of every signal of a machine, {instance} replaced.
    pub fn queries_of(&self, machine: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let Some(m) = self.machines.get(machine) else {
            return out;
        };
        let instance = m.instance.clone().unwrap_or_else(|| machine.to_string());
        for p in &m.presets {
            if let Some(signals) = self.presets.get(p) {
                out.extend(
                    signals
                        .iter()
                        .map(|(k, v)| (k.clone(), v.replace("{instance}", &instance))),
                );
            }
        }
        out.extend(
            m.queries
                .iter()
                .map(|(k, v)| (k.clone(), v.replace("{instance}", &instance))),
        );
        out
    }

    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|e| ConfigError::Read(path.display().to_string(), e))?;
        Self::from_toml(&text)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        for (name, m) in &self.machines {
            for (job, slots) in &m.jobs {
                let Some(j) = self.jobs.get(job) else {
                    return Err(ConfigError::Invalid(format!("machine {name} lists unknown job {job}")));
                };
                if let Some(e) = &j.endpoint {
                    if *slots > 0 && !m.endpoints.contains_key(e) {
                        return Err(ConfigError::Invalid(format!(
                            "job {job} uses endpoint {e}, which machine {name} does not have"
                        )));
                    }
                }
            }
            for r in &m.rules {
                check_rule(r, &format!("machine {name}"), &self.jobs)?;
            }
            if m.watts.is_some_and(|w| w.is_nan() || w <= 0.0) {
                return Err(ConfigError::Invalid(format!("machine {name}: watts must be above 0")));
            }
            for p in &m.presets {
                if !self.presets.contains_key(p) {
                    return Err(ConfigError::Invalid(format!("machine {name} uses unknown preset {p}")));
                }
            }
        }
        for (name, j) in &self.jobs {
            for (machine, secs) in &j.seconds {
                if !self.machines.contains_key(machine) {
                    return Err(ConfigError::Invalid(format!(
                        "job {name}: seconds names unknown machine {machine}"
                    )));
                }
                if secs.is_nan() || *secs <= 0.0 {
                    return Err(ConfigError::Invalid(format!(
                        "job {name}: seconds on {machine} must be above 0"
                    )));
                }
            }
            if j.order == Order::Energy && j.seconds.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "job {name}: order = \"energy\" needs seconds (and watts on the machines)"
                )));
            }
            for other in &j.not_with {
                if other == name {
                    return Err(ConfigError::Invalid(format!(
                        "job {name}: not_with names the job itself (its slots limit that)"
                    )));
                }
                let Some(o) = self.jobs.get(other) else {
                    return Err(ConfigError::Invalid(format!(
                        "job {name}: not_with names unknown job {other}"
                    )));
                };
                if j.mode == Mode::Rank || o.mode == Mode::Rank {
                    return Err(ConfigError::Invalid(format!(
                        "job {name}: not_with {other}: a rank job takes no lease, so it cannot be kept apart"
                    )));
                }
            }
            for r in &j.rules {
                check_rule(r, &format!("job {name}"), &self.jobs)?;
            }
        }
        Ok(())
    }
}

fn check_rule(r: &Rule, at: &str, jobs: &BTreeMap<String, Job>) -> Result<(), ConfigError> {
    if r.min.is_none() && r.max.is_none() {
        return Err(ConfigError::Invalid(format!(
            "{at}: rule on {} has neither min nor max",
            r.signal
        )));
    }
    for j in r.jobs.iter().flatten() {
        if !jobs.contains_key(j) {
            return Err(ConfigError::Invalid(format!(
                "{at}: rule on {} names unknown job {j}",
                r.signal
            )));
        }
    }
    Ok(())
}
