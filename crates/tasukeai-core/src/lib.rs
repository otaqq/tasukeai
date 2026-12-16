//! tasukeai-core: decide which machine should take a piece of work now, among machines that also have other lives
//! (games, travel, heat). Configuration, rules, the three modes (exclusive, spread, rank) and the reasons behind each
//! decision. The `tasukeai` binary adds HTTP, a CLI and shared leases on top; see docs/design.md.

pub mod collect;
pub mod config;
pub mod decide;
pub mod leases;

pub use collect::{collect, history, Collected};
pub use config::{
    model_signal, Check, Config, ConfigError, Job, Machine, Metrics, Mode, Models, Order, Rule, State, Ui,
};
pub use decide::{
    assess, assess_by, assess_with, pick, pick_by, rank, rank_by, rank_with, spread, spread_by, Assessment, Candidate,
    DecideError, Hold, Lease, Rejected, Signals, Snapshot,
};
pub use leases::{events_path, Event, EventKind, Leases, RenewError, EVENT_SECONDS};

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"
stale_after_seconds = 120

[machines.desk]
priority = 1
accel = "cuda"
vram_gb = 12
ram_gb = 96
rules = [{ signal = "gpu_temp_celsius", max = 80, because = "hot" },
         { signal = "idle_seconds", min = 600, because = "someone is using it" }]
jobs = { train = 1, extract = 2, chat = 1 }

[machines.mini]
priority = 2
accel = "metal"
ram_gb = 16
rules = [{ signal = "thermal_state", max = 1 }]
jobs = { extract = 1, chat = 1 }

[machines.laptop]
priority = 4
accel = "metal"
ram_gb = 16
rules = [{ signal = "on_ac", min = 1, because = "on battery" }]
jobs = { extract = 1, chat = 1 }

[jobs.train]
mode = "exclusive"
accel = ["cuda"]
vram_gb = 11
lease_seconds = 1800

[jobs.extract]
mode = "spread"

[jobs.chat]
mode = "rank"
"#;

    const NOW: u64 = 10_000;

    fn snap(entries: &[(&str, &str, f64)]) -> Snapshot {
        let mut s = Snapshot::new();
        for (m, k, v) in entries {
            s.entry(m.to_string())
                .or_default()
                .insert(k.to_string(), (*v, NOW - 10));
        }
        s
    }

    fn all_fine() -> Snapshot {
        snap(&[
            ("desk", "gpu_temp_celsius", 50.0),
            ("desk", "idle_seconds", 3600.0),
            ("mini", "thermal_state", 0.0),
            ("laptop", "on_ac", 1.0),
        ])
    }

    #[test]
    fn exclusive_takes_the_first_and_respects_leases() {
        let cfg = Config::from_toml(CFG).unwrap();
        let (m, a) = pick(&cfg, "train", &all_fine(), &[], &[], NOW).unwrap();
        assert_eq!(m.as_deref(), Some("desk"));
        // mini cannot train: not installed, metal, no VRAM
        let mini = a.rejected.iter().find(|r| r.machine == "mini").unwrap();
        assert!(mini.reasons.iter().any(|r| r.contains("not installed")));
        assert!(mini.reasons.iter().any(|r| r.contains("needs cuda")));
        let lease = Lease {
            id: "l1".into(),
            machine: "desk".into(),
            job: "train".into(),
            until: NOW + 100,
            endpoint: None,
        };
        let (m, a) = pick(&cfg, "train", &all_fine(), std::slice::from_ref(&lease), &[], NOW).unwrap();
        assert_eq!(m, None);
        assert!(a.rejected[0].reasons.iter().any(|r| r.contains("leased")));
        // an expired lease does not count
        let old = Lease {
            until: NOW - 1,
            ..lease
        };
        assert_eq!(
            pick(&cfg, "train", &all_fine(), &[old], &[], NOW).unwrap().0.as_deref(),
            Some("desk")
        );
    }

    #[test]
    fn owner_rules_give_reasons() {
        let cfg = Config::from_toml(CFG).unwrap();
        let s = snap(&[("desk", "gpu_temp_celsius", 85.0), ("desk", "idle_seconds", 30.0)]);
        let (m, a) = pick(&cfg, "train", &s, &[], &[], NOW).unwrap();
        assert_eq!(m, None);
        let desk = &a.rejected.iter().find(|r| r.machine == "desk").unwrap().reasons;
        assert!(desk.contains(&"gpu_temp_celsius = 85 > 80 (hot)".to_string()));
        assert!(desk.contains(&"idle_seconds = 30 < 600 (someone is using it)".to_string()));
    }

    #[test]
    fn unknown_and_stale_signals_fail() {
        let cfg = Config::from_toml(CFG).unwrap();
        let mut s = all_fine();
        s.get_mut("laptop").unwrap().insert("on_ac".into(), (1.0, NOW - 500));
        s.remove("mini");
        let (order, a) = rank(&cfg, "chat", &s, &[], NOW).unwrap();
        assert_eq!(order, vec!["desk"]);
        let reasons = |m: &str| a.rejected.iter().find(|r| r.machine == m).unwrap().reasons.join("; ");
        assert!(reasons("laptop").contains("stale (500 s old)"));
        assert!(reasons("mini").contains("thermal_state unknown"));
    }

    #[test]
    fn spread_fills_slots_in_priority_order() {
        let cfg = Config::from_toml(CFG).unwrap();
        let (got, _) = spread(&cfg, "extract", 3, &all_fine(), &[], &[], NOW).unwrap();
        assert_eq!(got, vec!["desk", "desk", "mini"]);
        let (got, _) = spread(&cfg, "extract", 10, &all_fine(), &[], &[], NOW).unwrap();
        assert_eq!(got, vec!["desk", "desk", "mini", "laptop"]);
        let busy = Lease {
            id: "x".into(),
            machine: "desk".into(),
            job: "extract".into(),
            until: NOW + 60,
            endpoint: None,
        };
        let (got, _) = spread(&cfg, "extract", 10, &all_fine(), &[busy], &[], NOW).unwrap();
        assert_eq!(got, vec!["desk", "mini", "laptop"]);
    }

    #[test]
    fn an_exclusive_lease_holds_the_whole_machine() {
        let cfg = Config::from_toml(CFG).unwrap();
        let train = Lease {
            id: "t".into(),
            machine: "desk".into(),
            job: "train".into(),
            until: NOW + 60,
            endpoint: None,
        };
        let (got, a) = spread(&cfg, "extract", 10, &all_fine(), std::slice::from_ref(&train), &[], NOW).unwrap();
        assert_eq!(got, vec!["mini", "laptop"]);
        assert!(a.rejected[0].reasons.contains(&"held by train (exclusive)".to_string()));
        // a spread lease does not hold the exclusive job's slot, only its own
        let ex = Lease {
            id: "e".into(),
            machine: "desk".into(),
            job: "extract".into(),
            until: NOW + 60,
            endpoint: None,
        };
        assert_eq!(
            pick(&cfg, "train", &all_fine(), &[ex], &[], NOW).unwrap().0.as_deref(),
            Some("desk")
        );
        let _ = train;
    }

    #[test]
    fn modes_and_config_are_checked() {
        let cfg = Config::from_toml(CFG).unwrap();
        assert!(matches!(
            pick(&cfg, "chat", &all_fine(), &[], &[], NOW),
            Err(DecideError::WrongMode { .. })
        ));
        assert!(matches!(
            rank(&cfg, "nope", &all_fine(), &[], NOW),
            Err(DecideError::UnknownJob(_))
        ));
    }

    #[test]
    fn rules_for_some_jobs_and_rules_of_the_caller() {
        let cfg = Config::from_toml(
            r#"
[machines.desk]
priority = 1
accel = "cuda"
rules = [{ signal = "idle_seconds", min = 600, because = "someone is using it", jobs = ["extract"] }]
jobs = { extract = 1, chat = 1 }
[jobs.extract]
mode = "spread"
[jobs.chat]
mode = "rank"
"#,
        )
        .unwrap();
        let mut s = Snapshot::new();
        s.insert(
            "desk".into(),
            [
                ("idle_seconds".to_string(), (5.0, NOW)),
                ("vram_free_gb".to_string(), (6.0, NOW)),
            ]
            .into(),
        );
        // someone is using desk: no extract, but chat still goes there
        assert!(spread(&cfg, "extract", 1, &s, &[], &[], NOW).unwrap().0.is_empty());
        assert_eq!(rank(&cfg, "chat", &s, &[], NOW).unwrap().0, vec!["desk"]);
        // a caller's rule for one request: the model needs 10 GB free, desk has 6
        let need = Rule {
            signal: "vram_free_gb".into(),
            min: Some(10.0),
            max: None,
            because: Some("asked".into()),
            jobs: None,
        };
        let (order, a) = rank_with(&cfg, "chat", &s, &[], std::slice::from_ref(&need), NOW).unwrap();
        assert!(order.is_empty() && a.rejected[0].reasons == vec!["vram_free_gb = 6 < 10 (asked)".to_string()]);
        let fits = Rule { min: Some(4.0), ..need };
        assert_eq!(rank_with(&cfg, "chat", &s, &[], &[fits], NOW).unwrap().0, vec!["desk"]);
        // a rule naming a job that does not exist is a configuration error
        let bad = Config::from_toml(
            r#"
[machines.desk]
priority = 1
accel = "cuda"
rules = [{ signal = "up", min = 1, jobs = ["nope"] }]
"#,
        );
        assert!(bad.unwrap_err().to_string().contains("unknown job nope"));
        let bad = CFG.replace(
            "jobs = { extract = 1, chat = 1 }\n\n[machines.laptop]",
            "jobs = { paint = 1 }\n\n[machines.laptop]",
        );
        assert!(Config::from_toml(&bad)
            .unwrap_err()
            .to_string()
            .contains("unknown job paint"));
    }

    #[test]
    fn energy_order_prefers_less_energy_and_a_request_can_ask_for_priority() {
        let toml = r#"
[machines.desk]
priority = 1
accel = "cuda"
watts = 145
jobs = { train = 1, extract = 1, chat = 1 }
[machines.mini]
priority = 2
accel = "metal"
watts = 17
jobs = { train = 1, extract = 1, chat = 1 }
[machines.laptop]
priority = 3
accel = "metal"
jobs = { train = 1, extract = 1, chat = 1 }
[jobs.train]
mode = "exclusive"
order = "energy"
seconds = { desk = 3.0, mini = 10.2, laptop = 12.0 }
[jobs.extract]
mode = "spread"
order = "energy"
seconds = { desk = 3.0, mini = 10.2 }
[jobs.chat]
mode = "rank"
"#;
        let cfg = Config::from_toml(toml).unwrap();
        let s = Snapshot::new();
        // mini: 17 W x 10.2 s = 173 J < desk: 145 W x 3 s = 435 J; laptop has no watts, so it comes last
        let (m, a) = pick(&cfg, "train", &s, &[], &[], NOW).unwrap();
        assert_eq!(m.as_deref(), Some("mini"));
        assert_eq!(a.order, Order::Energy);
        let names: Vec<_> = a.usable.iter().map(|c| c.machine.as_str()).collect();
        assert_eq!(names, ["mini", "desk", "laptop"]);
        assert!((a.usable[0].energy_j.unwrap() - 173.4).abs() < 1e-9 && a.usable[2].energy_j.is_none());
        assert_eq!(
            spread(&cfg, "extract", 2, &s, &[], &[], NOW).unwrap().0,
            ["mini", "desk"]
        );
        // urgent work asks for the priority order for one request
        let (m, a) = pick_by(&cfg, "train", &s, &[], &[], &[], Some(Order::Priority), NOW).unwrap();
        assert_eq!((m.as_deref(), a.order), (Some("desk"), Order::Priority));
        // a job without order keeps priority; energy can still be asked for (machines without seconds follow)
        assert_eq!(rank(&cfg, "chat", &s, &[], NOW).unwrap().0, ["desk", "mini", "laptop"]);
        assert_eq!(
            rank_by(&cfg, "chat", &s, &[], &[], Some(Order::Energy), NOW).unwrap().0,
            ["desk", "mini", "laptop"]
        );
        // the lease book takes the same order
        let mut book = Leases::default();
        assert_eq!(book.pick(&cfg, "train", &s, NOW).unwrap().0.unwrap().machine, "mini");
        // configuration errors
        let bad = |from: &str, to: &str| Config::from_toml(&toml.replace(from, to)).unwrap_err().to_string();
        assert!(bad("laptop = 12.0", "nowhere = 12.0").contains("seconds names unknown machine nowhere"));
        assert!(bad("laptop = 12.0", "laptop = 0").contains("must be above 0"));
        assert!(bad("watts = 17", "watts = -1").contains("watts must be above 0"));
        assert!(bad("seconds = { desk = 3.0, mini = 10.2 }\n", "").contains("order = \"energy\" needs seconds"));
    }

    #[test]
    fn jobs_that_are_not_together_do_not_share_a_machine() {
        let toml = r#"
[machines.a]
priority = 1
accel = "metal"
jobs = { extract = 2, ocr = 1, chat = 1 }
[machines.b]
priority = 2
accel = "metal"
jobs = { extract = 2, ocr = 1, chat = 1 }
[jobs.extract]
mode = "spread"
[jobs.ocr]
mode = "spread"
not_with = ["extract"]
[jobs.chat]
mode = "rank"
"#;
        let cfg = Config::from_toml(toml).unwrap();
        let s = Snapshot::new();
        let on_a = |job: &str| Lease {
            id: job.into(),
            machine: "a".into(),
            job: job.into(),
            until: NOW + 60,
            endpoint: None,
        };
        // named on ocr only, it works both ways
        let (got, a) = spread(&cfg, "ocr", 2, &s, &[on_a("extract")], &[], NOW).unwrap();
        assert_eq!(got, ["b"]);
        assert_eq!(a.rejected[0].reasons, ["leased for extract (not together with ocr)"]);
        assert_eq!(
            spread(&cfg, "extract", 4, &s, &[on_a("ocr")], &[], NOW).unwrap().0,
            ["b", "b"]
        );
        // more of the same job and a lease that ran out are not affected
        assert_eq!(
            spread(&cfg, "extract", 4, &s, &[on_a("extract")], &[], NOW)
                .unwrap()
                .0
                .len(),
            3
        );
        let mut old = on_a("extract");
        old.until = NOW;
        assert_eq!(spread(&cfg, "ocr", 2, &s, &[old], &[], NOW).unwrap().0, ["a", "b"]);
        // through the book: the first keeps its lease on renew, the other waits until it is given back
        let mut book = Leases::default();
        let held = book.spread(&cfg, "extract", 4, &s, NOW).unwrap().0;
        assert!(book.spread(&cfg, "ocr", 2, &s, NOW).unwrap().0.is_empty());
        assert!(book.renew(&cfg, &held[0].id, &s, NOW + 1).is_ok());
        // configuration errors
        let bad = |to: &str| {
            let t = toml.replace("not_with = [\"extract\"]", to);
            Config::from_toml(&t).unwrap_err().to_string()
        };
        assert!(bad("not_with = [\"nothing\"]").contains("not_with names unknown job nothing"));
        assert!(bad("not_with = [\"chat\"]").contains("a rank job takes no lease"));
        assert!(bad("not_with = [\"ocr\"]").contains("not_with names the job itself"));
    }
}
