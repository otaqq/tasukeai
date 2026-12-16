//! Decisions: which machines can take a job now, in priority order, with the reasons for the others.
//! Pure functions over a snapshot of signals and the current leases, so they are easy to test and to use from a
//! library caller that collects signals itself.

use crate::config::{Config, Job, Mode, Order, Rule};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The signals of one machine at a moment: name -> (value, unix seconds when it was measured).
pub type Signals = BTreeMap<String, (f64, u64)>;

/// Every machine's signals.
pub type Snapshot = BTreeMap<String, Signals>;

/// A reservation of one slot of a machine for a job until a time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Lease {
    pub id: String,
    pub machine: String,
    pub job: String,
    pub until: u64,
    /// The URL of the job's endpoint on that machine, when the job names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// A machine kept out by a person: for every job (job None) or one job, until a time (None: until removed).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hold {
    pub id: String,
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl Hold {
    pub fn active(&self, now: u64) -> bool {
        self.until.is_none_or(|u| u > now)
    }

    fn reason(&self) -> String {
        let job = self.job.as_deref().map(|j| format!(" for {j}")).unwrap_or_default();
        let until = self.until.map(|u| format!(" until {u}")).unwrap_or_default();
        let note = if self.note.is_empty() {
            String::new()
        } else {
            format!(": {}", self.note)
        };
        format!("held by hand{job}{until}{note}")
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Candidate {
    pub machine: String,
    pub priority: i64,
    /// Slots left for this job now (after leases).
    pub free_slots: u32,
    /// The URL of the job's endpoint on this machine, when the job names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Joules one unit of the job takes here (the machine's watts x the job's seconds on it), when both are known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub energy_j: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Rejected {
    pub machine: String,
    pub reasons: Vec<String>,
    /// The URL of the job's endpoint on this machine, when the job names one: callers that route by address can tell
    /// a machine left out from one tasukeai does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// The usable machines in order, and why the others are not.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Assessment {
    pub job: String,
    /// The order of `usable` (the job's, or the one the request asked for).
    pub order: Order,
    pub usable: Vec<Candidate>,
    pub rejected: Vec<Rejected>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum DecideError {
    #[error("unknown job {0}")]
    UnknownJob(String),
    #[error("job {job} is {mode:?}, not {wanted:?}")]
    WrongMode { job: String, mode: Mode, wanted: Mode },
}

fn rule_reason(rule: &Rule, signals: &Signals, now: u64, stale_after: u64) -> Option<String> {
    let because = rule.because.as_deref().map(|b| format!(" ({b})")).unwrap_or_default();
    match signals.get(&rule.signal) {
        None => Some(format!("{} unknown{because}", rule.signal)),
        Some((_, at)) if now.saturating_sub(*at) > stale_after => Some(format!(
            "{} stale ({} s old){because}",
            rule.signal,
            now.saturating_sub(*at)
        )),
        Some((v, _)) => {
            if let Some(min) = rule.min {
                if *v < min {
                    return Some(format!("{} = {v} < {min}{because}", rule.signal));
                }
            }
            if let Some(max) = rule.max {
                if *v > max {
                    return Some(format!("{} = {v} > {max}{because}", rule.signal));
                }
            }
            None
        }
    }
}

/// Which machines can take `job` now. Static checks (job installed, accelerator, installed memory) come first, then
/// leases and holds by hand, then the machine's and the job's rules on the signals; every failed check is a reason.
pub fn assess(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    leases: &[Lease],
    holds: &[Hold],
    now: u64,
) -> Result<Assessment, DecideError> {
    assess_with(cfg, job, snap, leases, holds, &[], now)
}

/// `assess` with rules of the caller on top, for this one decision (e.g. the free VRAM a given model needs).
pub fn assess_with(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    leases: &[Lease],
    holds: &[Hold],
    extra: &[Rule],
    now: u64,
) -> Result<Assessment, DecideError> {
    assess_by(cfg, job, snap, leases, holds, extra, None, now)
}

/// `assess_with` in a given order (None: the job's own), e.g. by priority for urgent work on a job ordered by energy.
#[allow(clippy::too_many_arguments)]
pub fn assess_by(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    leases: &[Lease],
    holds: &[Hold],
    extra: &[Rule],
    order: Option<Order>,
    now: u64,
) -> Result<Assessment, DecideError> {
    let j: &Job = cfg
        .jobs
        .get(job)
        .ok_or_else(|| DecideError::UnknownJob(job.to_string()))?;
    let order = order.unwrap_or(j.order);
    let mut machines: Vec<_> = cfg.machines.iter().collect();
    machines.sort_by_key(|(name, m)| (m.priority, (*name).clone()));
    if order == Order::Energy {
        // Least energy first; machines without a value keep their priority order after them (the sort is stable).
        machines.sort_by(|(a, ma), (b, mb)| match (j.energy_on(a, ma), j.energy_on(b, mb)) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
    }
    let empty = Signals::new();
    let (mut usable, mut rejected) = (Vec::new(), Vec::new());
    for (name, m) in machines {
        let mut reasons = Vec::new();
        let slots = m.jobs.get(job).copied().unwrap_or(0);
        if slots == 0 {
            reasons.push("job not installed here".to_string());
        }
        if !j.accel.is_empty() && !j.accel.iter().any(|a| a == &m.accel) {
            reasons.push(format!("needs {}, has {}", j.accel.join("/"), m.accel));
        }
        if m.vram_gb < j.vram_gb {
            reasons.push(format!("{} GB VRAM installed, needs {}", m.vram_gb, j.vram_gb));
        }
        if m.ram_gb < j.ram_gb {
            reasons.push(format!("{} GB RAM installed, needs {}", m.ram_gb, j.ram_gb));
        }
        let live: Vec<&Lease> = leases.iter().filter(|l| &l.machine == name && l.until > now).collect();
        // A lease of an exclusive job holds the whole machine; other leases hold slots of their own job only.
        if let Some(l) = live
            .iter()
            .find(|l| l.job != job && cfg.jobs.get(&l.job).map(|o| o.mode) == Some(Mode::Exclusive))
        {
            reasons.push(format!("held by {} (exclusive)", l.job));
        }
        // Jobs that do not share a machine (not_with, named on either of the two).
        let apart: BTreeSet<&str> = live
            .iter()
            .map(|l| l.job.as_str())
            .filter(|o| {
                j.not_with.iter().any(|n| n == o)
                    || cfg.jobs.get(*o).is_some_and(|x| x.not_with.iter().any(|n| n == job))
            })
            .collect();
        for other in apart {
            reasons.push(format!("leased for {other} (not together with {job})"));
        }
        let held = live.iter().filter(|l| l.job == job).count() as u32;
        let free_slots = slots.saturating_sub(held);
        if slots > 0 && free_slots == 0 && j.mode != Mode::Rank {
            reasons.push(format!("all {slots} slot(s) leased"));
        }
        for h in holds
            .iter()
            .filter(|h| h.active(now) && &h.machine == name && h.job.as_deref().is_none_or(|hj| hj == job))
        {
            reasons.push(h.reason());
        }
        let signals = snap.get(name).unwrap_or(&empty);
        for rule in m
            .rules
            .iter()
            .filter(|r| r.applies_to(job))
            .chain(j.rules.iter())
            .chain(extra.iter())
        {
            if let Some(r) = rule_reason(rule, signals, now, cfg.stale_after_seconds) {
                reasons.push(r);
            }
        }
        let endpoint = j.endpoint.as_ref().and_then(|e| m.endpoints.get(e)).cloned();
        if reasons.is_empty() {
            usable.push(Candidate {
                machine: name.clone(),
                priority: m.priority,
                free_slots,
                endpoint,
                energy_j: j.energy_on(name, m),
            });
        } else {
            rejected.push(Rejected {
                machine: name.clone(),
                reasons,
                endpoint,
            });
        }
    }
    Ok(Assessment {
        job: job.to_string(),
        order,
        usable,
        rejected,
    })
}

fn expect_mode(cfg: &Config, job: &str, wanted: Mode) -> Result<(), DecideError> {
    let mode = cfg
        .jobs
        .get(job)
        .ok_or_else(|| DecideError::UnknownJob(job.to_string()))?
        .mode;
    if mode != wanted {
        return Err(DecideError::WrongMode {
            job: job.to_string(),
            mode,
            wanted,
        });
    }
    Ok(())
}

/// `exclusive`: the first usable machine, or None. The caller records a lease for it.
pub fn pick(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    leases: &[Lease],
    holds: &[Hold],
    now: u64,
) -> Result<(Option<String>, Assessment), DecideError> {
    pick_by(cfg, job, snap, leases, holds, &[], None, now)
}

/// `pick` with rules of the caller on top (see `assess_with`) in a given order (None: the job's own).
#[allow(clippy::too_many_arguments)]
pub fn pick_by(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    leases: &[Lease],
    holds: &[Hold],
    extra: &[Rule],
    order: Option<Order>,
    now: u64,
) -> Result<(Option<String>, Assessment), DecideError> {
    expect_mode(cfg, job, Mode::Exclusive)?;
    let a = assess_by(cfg, job, snap, leases, holds, extra, order, now)?;
    Ok((a.usable.first().map(|c| c.machine.clone()), a))
}

/// `spread`: up to `count` machines (a machine appears once per slot it gives), filling slots in the job's order.
pub fn spread(
    cfg: &Config,
    job: &str,
    count: u32,
    snap: &Snapshot,
    leases: &[Lease],
    holds: &[Hold],
    now: u64,
) -> Result<(Vec<String>, Assessment), DecideError> {
    spread_by(cfg, job, count, snap, leases, holds, &[], None, now)
}

/// `spread` with rules of the caller on top (see `assess_with`) in a given order (None: the job's own).
#[allow(clippy::too_many_arguments)]
pub fn spread_by(
    cfg: &Config,
    job: &str,
    count: u32,
    snap: &Snapshot,
    leases: &[Lease],
    holds: &[Hold],
    extra: &[Rule],
    order: Option<Order>,
    now: u64,
) -> Result<(Vec<String>, Assessment), DecideError> {
    expect_mode(cfg, job, Mode::Spread)?;
    let a = assess_by(cfg, job, snap, leases, holds, extra, order, now)?;
    let mut out = Vec::new();
    for c in &a.usable {
        for _ in 0..c.free_slots {
            if out.len() as u32 >= count {
                return Ok((out, a));
            }
            out.push(c.machine.clone());
        }
    }
    Ok((out, a))
}

/// `rank`: the usable machines in order (no lease; holds by hand still count).
pub fn rank(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    holds: &[Hold],
    now: u64,
) -> Result<(Vec<String>, Assessment), DecideError> {
    rank_with(cfg, job, snap, holds, &[], now)
}

/// `rank` with rules of the caller on top (see `assess_with`).
pub fn rank_with(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    holds: &[Hold],
    extra: &[Rule],
    now: u64,
) -> Result<(Vec<String>, Assessment), DecideError> {
    rank_by(cfg, job, snap, holds, extra, None, now)
}

/// `rank_with` in a given order (None: the job's own).
pub fn rank_by(
    cfg: &Config,
    job: &str,
    snap: &Snapshot,
    holds: &[Hold],
    extra: &[Rule],
    order: Option<Order>,
    now: u64,
) -> Result<(Vec<String>, Assessment), DecideError> {
    expect_mode(cfg, job, Mode::Rank)?;
    let a = assess_by(cfg, job, snap, &[], holds, extra, order, now)?;
    Ok((a.usable.iter().map(|c| c.machine.clone()).collect(), a))
}
