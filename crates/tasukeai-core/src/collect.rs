//! Signal collection: PromQL instant queries against a Prometheus-compatible API and quick HTTP checks, one thread per
//! machine. Blocking (no async runtime needed), so the library can be used from any program.
//!
//! A query that returns nothing leaves its signal out (unknown): a machine that stopped reporting has no series. A
//! failed request is reported in `errors` and its signal is unknown too. An HTTP check that fails gives 0, since "does
//! not answer" is itself the information a check is for.

use crate::config::{model_signal, Check, Config, Models};
use crate::decide::{Signals, Snapshot};
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Collected {
    pub snapshot: Snapshot,
    /// "machine signal: what went wrong", for /machines and logs.
    pub errors: Vec<String>,
}

/// The value of an instant query: the first sample of a vector, or a scalar. None when there is no result.
pub fn parse_query_response(body: &serde_json::Value) -> Result<Option<f64>, String> {
    if body.get("status").and_then(|s| s.as_str()) != Some("success") {
        return Err(format!(
            "query failed: {}",
            body.get("error").and_then(|e| e.as_str()).unwrap_or("no status")
        ));
    }
    let data = body.get("data").ok_or("no data")?;
    let value = match data.get("resultType").and_then(|t| t.as_str()) {
        Some("vector") => data["result"].as_array().and_then(|r| r.first()).map(|s| &s["value"]),
        Some("scalar") => Some(&data["result"]),
        Some(other) => return Err(format!("unexpected result type {other}")),
        None => return Err("no result type".into()),
    };
    let Some(v) = value else { return Ok(None) };
    let text = v.get(1).and_then(|x| x.as_str()).ok_or("sample without a value")?;
    let f: f64 = text.parse().map_err(|_| format!("not a number: {text}"))?;
    Ok(if f.is_nan() { None } else { Some(f) })
}

fn agent(timeout_ms: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
}

fn query(agent: &ureq::Agent, base: &str, expr: &str) -> Result<Option<f64>, String> {
    let url = format!("{}/api/v1/query", base.trim_end_matches('/'));
    let resp = agent.get(&url).query("query", expr).call().map_err(|e| e.to_string())?;
    let body: serde_json::Value = resp.into_json().map_err(|e| e.to_string())?;
    parse_query_response(&body)
}

/// The points of a range query: the first series of a matrix as (time, value), NaN left out. Empty when there is
/// no series.
pub fn parse_range_response(body: &serde_json::Value) -> Result<Vec<(u64, f64)>, String> {
    if body.get("status").and_then(|s| s.as_str()) != Some("success") {
        return Err(format!(
            "query failed: {}",
            body.get("error").and_then(|e| e.as_str()).unwrap_or("no status")
        ));
    }
    let data = body.get("data").ok_or("no data")?;
    if data.get("resultType").and_then(|t| t.as_str()) != Some("matrix") {
        return Err("expected a matrix".into());
    }
    let Some(values) = data["result"]
        .as_array()
        .and_then(|r| r.first())
        .and_then(|s| s["values"].as_array())
    else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(values.len());
    for v in values {
        let t = v.get(0).and_then(|x| x.as_f64()).ok_or("sample without a time")?;
        let text = v.get(1).and_then(|x| x.as_str()).ok_or("sample without a value")?;
        let f: f64 = text.parse().map_err(|_| format!("not a number: {text}"))?;
        if !f.is_nan() {
            out.push((t as u64, f));
        }
    }
    Ok(out)
}

/// The past of one signal of a machine: its configured PromQL (never one from a caller) as a range query from
/// `start` to `end` every `step` seconds. None when the signal has no query (unknown, or from an HTTP check, which
/// keeps no history).
pub fn history(
    cfg: &Config,
    machine: &str,
    signal: &str,
    start: u64,
    end: u64,
    step: u64,
    timeout_ms: u64,
) -> Result<Option<Vec<(u64, f64)>>, String> {
    let Some(expr) = cfg.queries_of(machine).remove(signal) else {
        return Ok(None);
    };
    let base = cfg.metrics.url.as_deref().ok_or("signals need [metrics] url")?;
    let url = format!("{}/api/v1/query_range", base.trim_end_matches('/'));
    let resp = agent(timeout_ms)
        .get(&url)
        .query("query", &expr)
        .query("start", &start.to_string())
        .query("end", &end.to_string())
        .query("step", &step.to_string())
        .call()
        .map_err(|e| e.to_string())?;
    let body: serde_json::Value = resp.into_json().map_err(|e| e.to_string())?;
    parse_range_response(&body).map(Some)
}

/// The value of one HTTP check (see `Check`). Err only when the JSON pointer finds no number.
pub fn run_check(c: &Check, default_timeout_ms: u64) -> Result<f64, String> {
    let resp = match agent(c.timeout_ms.unwrap_or(default_timeout_ms)).get(&c.url).call() {
        Ok(r) => r,
        Err(_) => return Ok(0.0), // refused, timed out, 4xx/5xx: does not answer as wanted
    };
    let Some(pointer) = &c.json else { return Ok(1.0) };
    let body: serde_json::Value = resp.into_json().map_err(|e| format!("not JSON: {e}"))?;
    match body.pointer(pointer) {
        Some(serde_json::Value::Number(n)) => n.as_f64().ok_or_else(|| "number out of range".into()),
        Some(serde_json::Value::Bool(b)) => Ok(if *b { 1.0 } else { 0.0 }),
        Some(other) => Err(format!("{pointer} is not a number: {other}")),
        None => Err(format!("{pointer} not found")),
    }
}

/// The names of the models a machine serves (see `Models`).
pub fn read_models(m: &Models, default_timeout_ms: u64) -> Result<Vec<String>, String> {
    let resp = agent(m.timeout_ms.unwrap_or(default_timeout_ms))
        .get(&m.url)
        .call()
        .map_err(|e| e.to_string())?;
    let body: serde_json::Value = resp.into_json().map_err(|e| format!("not JSON: {e}"))?;
    let list = body
        .pointer(&m.list)
        .and_then(|l| l.as_array())
        .ok_or_else(|| format!("{} is not a list", m.list))?;
    Ok(list
        .iter()
        .filter_map(|e| e.get(&m.field).and_then(|n| n.as_str()).map(str::to_string))
        .collect())
}

fn collect_machine(cfg: &Config, name: &str, now: u64) -> (Signals, Vec<String>) {
    let (mut signals, mut errors) = (Signals::new(), Vec::new());
    let queries = cfg.queries_of(name);
    if !queries.is_empty() {
        match &cfg.metrics.url {
            None => errors.push(format!("{name}: signals need [metrics] url")),
            Some(base) => {
                let a = agent(cfg.metrics.timeout_ms);
                for (signal, expr) in queries {
                    match query(&a, base, &expr) {
                        Ok(Some(v)) => {
                            signals.insert(signal, (v, now));
                        }
                        Ok(None) => {}
                        Err(e) => errors.push(format!("{name} {signal}: {e}")),
                    }
                }
            }
        }
    }
    for c in &cfg.machines[name].checks {
        match run_check(c, cfg.metrics.timeout_ms) {
            Ok(v) => {
                signals.insert(c.signal.clone(), (v, now));
            }
            Err(e) => errors.push(format!("{name} {}: {e}", c.signal)),
        }
    }
    if let Some(m) = &cfg.machines[name].models {
        match read_models(m, cfg.metrics.timeout_ms) {
            Ok(names) => {
                signals.insert("models".into(), (names.len() as f64, now));
                for n in names {
                    signals.insert(model_signal(&n), (1.0, now));
                }
            }
            Err(e) => errors.push(format!("{name} models: {e}")),
        }
    }
    (signals, errors)
}

/// Every machine's signals now, collected in parallel (one thread per machine).
pub fn collect(cfg: &Config, now: u64) -> Collected {
    let mut out = Collected::default();
    std::thread::scope(|s| {
        let handles: Vec<_> = cfg
            .machines
            .keys()
            .map(|n| (n.clone(), s.spawn(move || collect_machine(cfg, n, now))))
            .collect();
        for (name, h) in handles {
            match h.join() {
                Ok((signals, errors)) => {
                    out.snapshot.insert(name, signals);
                    out.errors.extend(errors);
                }
                Err(_) => out.errors.push(format!("{name}: collector panicked")),
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn parses_vector_scalar_and_empty() {
        let v = json!({"status": "success", "data": {"resultType": "vector", "result": [{"metric": {}, "value": [1, "42.5"]}]}});
        assert_eq!(parse_query_response(&v), Ok(Some(42.5)));
        let s = json!({"status": "success", "data": {"resultType": "scalar", "result": [1, "3"]}});
        assert_eq!(parse_query_response(&s), Ok(Some(3.0)));
        let e = json!({"status": "success", "data": {"resultType": "vector", "result": []}});
        assert_eq!(parse_query_response(&e), Ok(None));
        let nan = json!({"status": "success", "data": {"resultType": "vector", "result": [{"metric": {}, "value": [1, "NaN"]}]}});
        assert_eq!(parse_query_response(&nan), Ok(None));
        let bad = json!({"status": "error", "error": "parse error"});
        assert!(parse_query_response(&bad).unwrap_err().contains("parse error"));
    }

    /// A tiny HTTP server answering each request with the body `answer(path_and_query)` returns (None: 500).
    fn serve(answer: fn(&str) -> Option<String>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let resp = match answer(&path) {
                    Some(b) => format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()),
                    None => "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn prom(path: &str) -> Option<String> {
        // up{instance="desk"} -> 1; MemAvailable -> 8 GiB; anything with "absent" -> no series
        let q = path.replace("%22", "\"").replace("%7B", "{").replace("%7D", "}");
        let v = if q.contains("absent") {
            return Some(r#"{"status":"success","data":{"resultType":"vector","result":[]}}"#.into());
        } else if q.contains("MemAvailable") {
            "8589934592"
        } else if q.contains("up") {
            "1"
        } else {
            return None;
        };
        Some(format!(
            r#"{{"status":"success","data":{{"resultType":"vector","result":[{{"metric":{{}},"value":[1,"{v}"]}}]}}}}"#
        ))
    }

    fn status(path: &str) -> Option<String> {
        match path {
            "/ok" => Some(r#"{"vram_free_mb": 9000, "hot": false}"#.into()),
            "/v1/models" => Some(r#"{"object": "list", "data": [{"id": "small:1b"}, {"id": "big:12b"}]}"#.into()),
            "/api/tags" => Some(r#"{"models": [{"name": "tagged:3b"}]}"#.into()),
            _ => None,
        }
    }

    #[test]
    fn collects_queries_and_checks() {
        let p = serve(prom);
        let h = serve(status);
        let cfg = Config::from_toml(&format!(
            r#"
[metrics]
url = "{p}"
[machines.desk]
priority = 1
accel = "cuda"
presets = ["node"]
queries = {{ gone = 'absent_metric{{instance="{{instance}}"}}' }}
checks = [{{ signal = "status_up", url = "{h}/ok" }},
          {{ signal = "vram_free_mb", url = "{h}/ok", json = "/vram_free_mb" }},
          {{ signal = "hot", url = "{h}/ok", json = "/hot" }},
          {{ signal = "down", url = "{h}/missing" }},
          {{ signal = "nowhere", url = "http://127.0.0.1:9/" }}]
models = {{ url = "{h}/v1/models" }}
[machines.mac]
priority = 2
accel = "metal"
models = {{ url = "{h}/api/tags", list = "/models", field = "name" }}
[machines.off]
priority = 3
accel = "metal"
models = {{ url = "http://127.0.0.1:9/v1/models" }}
"#
        ))
        .unwrap();
        let got = collect(&cfg, 100);
        let s = &got.snapshot["desk"];
        assert_eq!(s["up"], (1.0, 100));
        assert_eq!(s["ram_usable_bytes"].0, 8589934592.0);
        assert!(!s.contains_key("gone"), "no series = unknown");
        assert_eq!(s["status_up"].0, 1.0);
        assert_eq!(s["vram_free_mb"].0, 9000.0);
        assert_eq!(s["hot"].0, 0.0);
        assert_eq!(s["down"].0, 0.0);
        assert_eq!(s["nowhere"].0, 0.0);
        assert_eq!(s["models"].0, 2.0);
        assert_eq!(s["model:big:12b"].0, 1.0);
        assert!(!s.contains_key("model:tagged:3b"));
        let mac = &got.snapshot["mac"];
        assert_eq!((mac["models"].0, mac["model:tagged:3b"].0), (1.0, 1.0));
        let off = &got.snapshot["off"];
        assert!(off.is_empty(), "models not read = unknown: {off:?}");
        assert!(
            got.errors.iter().any(|e| e.starts_with("off models:")),
            "{:?}",
            got.errors
        );
        // the node preset's cpu_busy_ratio and others hit the fake server's 500
        assert!(got.errors.iter().any(|e| e.starts_with("desk cpu_busy_ratio")));
    }

    #[test]
    fn parses_matrix() {
        let m = json!({"status": "success", "data": {"resultType": "matrix", "result": [
            {"metric": {}, "values": [[100, "1"], [115.0, "NaN"], [130, "2.5"]]}]}});
        assert_eq!(parse_range_response(&m), Ok(vec![(100, 1.0), (130, 2.5)]));
        let e = json!({"status": "success", "data": {"resultType": "matrix", "result": []}});
        assert_eq!(parse_range_response(&e), Ok(vec![]));
        let v = json!({"status": "success", "data": {"resultType": "vector", "result": []}});
        assert!(parse_range_response(&v).is_err());
    }

    fn prom_range(path: &str) -> Option<String> {
        if !path.starts_with("/api/v1/query_range?") {
            return None;
        }
        // the configured query is sent, with the range asked for
        assert!(
            path.contains("MemAvailable") && path.contains("start=100") && path.contains("step=15"),
            "{path}"
        );
        Some(r#"{"status":"success","data":{"resultType":"matrix","result":[{"metric":{},"values":[[100,"4"],[115,"5"]]}]}}"#.into())
    }

    #[test]
    fn history_uses_the_configured_query_only() {
        let p = serve(prom_range);
        let cfg = Config::from_toml(&format!(
            "[metrics]\nurl = \"{p}\"\n[machines.desk]\npriority = 1\naccel = \"cpu\"\npresets = [\"node\"]\n\
             checks = [{{ signal = \"status_up\", url = \"http://127.0.0.1:9/\" }}]\n"
        ))
        .unwrap();
        let got = history(&cfg, "desk", "ram_usable_bytes", 100, 130, 15, 2000).unwrap();
        assert_eq!(got, Some(vec![(100, 4.0), (115, 5.0)]));
        assert_eq!(
            history(&cfg, "desk", "status_up", 100, 130, 15, 2000),
            Ok(None),
            "checks keep no history"
        );
        assert_eq!(history(&cfg, "desk", "nope", 100, 130, 15, 2000), Ok(None));
        assert_eq!(history(&cfg, "nobody", "up", 100, 130, 15, 2000), Ok(None));
    }

    #[test]
    fn presets_and_instance_labels() {
        let cfg = Config::from_toml(
            r#"
[presets.gpu]
vram_free_bytes = 'my_gpu_free{instance="{instance}"}'
[machines.a]
priority = 1
accel = "cpu"
instance = "a.example:9100"
presets = ["node", "gpu"]
queries = { load15 = 'custom_load{instance="{instance}"}' }
"#,
        )
        .unwrap();
        let q = cfg.queries_of("a");
        assert_eq!(q["vram_free_bytes"], r#"my_gpu_free{instance="a.example:9100"}"#);
        assert_eq!(
            q["load15"], r#"custom_load{instance="a.example:9100"}"#,
            "machine queries win over presets"
        );
        assert!(q["ram_usable_bytes"].contains("MemAvailable"));
        let bad = Config::from_toml("[machines.a]\npriority = 1\naccel = \"cpu\"\npresets = [\"nope\"]\n");
        assert!(bad.unwrap_err().to_string().contains("unknown preset nope"));
    }

    #[test]
    fn otel_preset_reads_host_name() {
        let cfg = Config::from_toml("[machines.desk]\npriority = 1\naccel = \"cpu\"\npresets = [\"otel\"]\n").unwrap();
        let q = cfg.queries_of("desk");
        for s in ["up", "ram_usable_bytes", "ram_total_bytes", "cpu_busy_ratio", "load15"] {
            assert!(q[s].contains(r#"host_name="desk""#), "{s}: {}", q[s]);
        }
    }
}
