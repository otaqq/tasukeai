//! Leases: short reservations of machines handed out by `exclusive` and `spread`, so that the next decision (before
//! the metrics show the new load) does not hand the same machine out again; and holds: machines a person keeps out
//! by hand. A lease is assessed again when it is renewed, so a machine that stops passing its checks is taken back
//! from a holder that renews. In memory; the process keeps one book for all its callers, a library caller keeps its own. The book can
//! be saved to and loaded from a JSON file ([state] path), so a restart keeps both.
//!
//! The book also keeps what happened, for the last `EVENT_SECONDS`: leases taken, released, revoked and run out,
//! holds set, ended and run out, and each change of a job on a machine between usable and not. With a state file
//! they are appended to a JSON Lines file next to it (`events_path`), so a save does not rewrite them.

use crate::config::Config;
use crate::config::Order;
use crate::config::Rule;
use crate::decide::{assess, pick_by, spread_by, Assessment, DecideError, Hold, Lease, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// How long events are kept: 7 days.
pub const EVENT_SECONDS: u64 = 7 * 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    LeaseTaken,
    LeaseReleased,
    /// A renew found the machine no longer passing; `reasons` say why.
    LeaseRevoked,
    /// Not renewed in time; `until` is when it ran out.
    LeaseExpired,
    HoldSet,
    HoldEnded,
    /// `until` is when it ran out.
    HoldExpired,
    /// The job became usable on the machine (or was at the first look after a start).
    Usable,
    /// The job stopped being usable on the machine (or was not at the first look); `reasons` say why.
    Unusable,
}

/// Something that happened to a machine, for the timeline. Times in Unix seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub at: u64,
    pub kind: EventKind,
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// The lease's or hold's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// When a lease or hold given was to end (None for a hold until ended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl Event {
    fn new(at: u64, kind: EventKind, machine: &str) -> Self {
        Event {
            at,
            kind,
            machine: machine.into(),
            job: None,
            id: None,
            until: None,
            reasons: Vec::new(),
            note: String::new(),
        }
    }
}

/// The events file next to a state file: state.json -> state.events.jsonl.
pub fn events_path(state: &Path) -> PathBuf {
    state.with_extension("events.jsonl")
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Leases {
    list: Vec<Lease>,
    holds: Vec<Hold>,
    counter: u64,
    /// In time order; the last `unsaved` are not in the events file yet.
    #[serde(skip)]
    events: Vec<Event>,
    #[serde(skip)]
    unsaved: usize,
    /// Lines in the events file, to rewrite it once the old ones are as many as the kept ones.
    #[serde(skip)]
    file_lines: usize,
    /// (job, machine) -> usable at the last look.
    #[serde(skip)]
    usable: BTreeMap<(String, String), bool>,
}

impl Leases {
    pub fn new() -> Self {
        Self::default()
    }

    /// The book saved by `save`, without what ran out meanwhile; a new one when the file does not exist.
    pub fn load(path: &Path, now: u64) -> std::io::Result<Self> {
        let mut book: Leases = match std::fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Leases::new(),
            Err(e) => return Err(e),
        };
        book.prune(now);
        Ok(book)
    }

    /// Write the whole book to `path` (a temporary file next to it, then renamed: a crash never leaves half a file).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }

    /// Forget leases and holds that have run out (noting them as events), and events older than EVENT_SECONDS.
    fn prune(&mut self, now: u64) {
        let (gone, kept): (Vec<Lease>, Vec<Lease>) =
            std::mem::take(&mut self.list).into_iter().partition(|l| l.until <= now);
        self.list = kept;
        for l in gone {
            let mut e = Event::new(now, EventKind::LeaseExpired, &l.machine);
            (e.job, e.id, e.until) = (Some(l.job), Some(l.id), Some(l.until));
            self.log(e);
        }
        let (gone, kept): (Vec<Hold>, Vec<Hold>) = std::mem::take(&mut self.holds)
            .into_iter()
            .partition(|h| !h.active(now));
        self.holds = kept;
        for h in gone {
            let mut e = Event::new(now, EventKind::HoldExpired, &h.machine);
            (e.job, e.id, e.until, e.note) = (h.job, Some(h.id), h.until, h.note);
            self.log(e);
        }
        let old = self.events.partition_point(|e| e.at + EVENT_SECONDS < now);
        self.events.drain(..old);
        self.unsaved = self.unsaved.min(self.events.len());
    }

    fn log(&mut self, e: Event) {
        self.events.push(e);
        self.unsaved += 1;
    }

    /// The events since `since` (Unix seconds), oldest first.
    pub fn events(&self, since: u64) -> &[Event] {
        &self.events[self.events.partition_point(|e| e.at < since)..]
    }

    /// Note whether `job` is usable on `machine` now; an event when that changed (or at the first look). The reasons
    /// alone changing (a number in them) is no event.
    pub fn note_usable(&mut self, job: &str, machine: &str, usable: bool, reasons: &[String], now: u64) {
        let key = (job.to_string(), machine.to_string());
        if self.usable.get(&key) == Some(&usable) {
            return;
        }
        self.usable.insert(key, usable);
        let mut e = Event::new(
            now,
            if usable { EventKind::Usable } else { EventKind::Unusable },
            machine,
        );
        e.job = Some(job.into());
        e.reasons = reasons.to_vec();
        self.log(e);
    }

    /// Read the events file (those within EVENT_SECONDS); none when it does not exist. A line that does not parse
    /// is skipped (a crash in the middle of an append).
    pub fn load_events(&mut self, path: &Path, now: u64) -> std::io::Result<()> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut old: Vec<Event> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        self.file_lines = text.lines().count();
        old.retain(|e| e.at + EVENT_SECONDS >= now);
        old.sort_by_key(|e| e.at);
        // events noted while loading the state (leases that ran out meanwhile) come after the file's
        old.append(&mut self.events);
        self.events = old;
        Ok(())
    }

    /// Append the events not in the file yet; rewrite the whole file instead once it holds as many old lines as kept
    /// ones (and at least 1000), so it stays within about twice the kept events.
    pub fn save_events(&mut self, path: &Path) -> std::io::Result<()> {
        if self.unsaved == 0 {
            return Ok(());
        }
        let line = |e: &Event| serde_json::to_string(e).map_err(std::io::Error::other);
        if self.file_lines + self.unsaved > 2 * self.events.len() + 1000 {
            let tmp = path.with_extension("tmp");
            let mut text = String::new();
            for e in &self.events {
                text.push_str(&line(e)?);
                text.push('\n');
            }
            std::fs::write(&tmp, text)?;
            std::fs::rename(&tmp, path)?;
            self.file_lines = self.events.len();
        } else {
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
            let mut text = String::new();
            for e in &self.events[self.events.len() - self.unsaved..] {
                text.push_str(&line(e)?);
                text.push('\n');
            }
            f.write_all(text.as_bytes())?;
            self.file_lines += self.unsaved;
        }
        self.unsaved = 0;
        Ok(())
    }

    /// The leases that have not run out (and forget the others).
    pub fn active(&mut self, now: u64) -> &[Lease] {
        self.prune(now);
        &self.list
    }

    /// The holds that have not run out (and forget the others).
    pub fn holds(&mut self, now: u64) -> &[Hold] {
        self.prune(now);
        &self.holds
    }

    /// Keep a machine out by hand: for every job, or one job; until a time (None: until unhold). Leases already given
    /// stay until they run out, are released or are renewed (a renew is refused while the hold lasts).
    pub fn hold(
        &mut self,
        cfg: &Config,
        machine: &str,
        job: Option<&str>,
        until: Option<u64>,
        note: &str,
        now: u64,
    ) -> Result<Hold, String> {
        if !cfg.machines.contains_key(machine) {
            return Err(format!("unknown machine {machine}"));
        }
        if let Some(j) = job {
            if !cfg.jobs.contains_key(j) {
                return Err(format!("unknown job {j}"));
            }
        }
        if until.is_some_and(|u| u <= now) {
            return Err("the hold would end before it starts".into());
        }
        self.counter += 1;
        let hold = Hold {
            id: format!("h{now:x}-{:x}", self.counter),
            machine: machine.into(),
            job: job.map(String::from),
            until,
            note: note.into(),
        };
        self.holds.push(hold.clone());
        let mut e = Event::new(now, EventKind::HoldSet, machine);
        (e.job, e.id, e.until, e.note) = (hold.job.clone(), Some(hold.id.clone()), until, note.into());
        self.log(e);
        Ok(hold)
    }

    /// End a hold. False when there was no such hold.
    pub fn unhold(&mut self, id: &str, now: u64) -> bool {
        let Some(i) = self.holds.iter().position(|h| h.id == id) else {
            return false;
        };
        let h = self.holds.remove(i);
        let mut e = Event::new(now, EventKind::HoldEnded, &h.machine);
        (e.job, e.id, e.note) = (h.job, Some(h.id), h.note);
        self.log(e);
        true
    }

    fn take(&mut self, cfg: &Config, job: &str, machine: &str, now: u64) -> Lease {
        self.counter += 1;
        let seconds = cfg.jobs.get(job).map(|j| j.lease_seconds).unwrap_or(600);
        let endpoint = cfg
            .jobs
            .get(job)
            .and_then(|j| j.endpoint.as_ref())
            .and_then(|e| cfg.machines.get(machine).and_then(|m| m.endpoints.get(e)))
            .cloned();
        let lease = Lease {
            id: format!("{now:x}-{:x}", self.counter),
            machine: machine.into(),
            job: job.into(),
            until: now + seconds,
            endpoint,
        };
        self.list.push(lease.clone());
        let mut e = Event::new(now, EventKind::LeaseTaken, machine);
        (e.job, e.id, e.until) = (Some(job.into()), Some(lease.id.clone()), Some(lease.until));
        self.log(e);
        lease
    }

    /// `exclusive`: decide and lease in one step (the caller holds the book while doing it, so two callers cannot
    /// get the same machine).
    pub fn pick(
        &mut self,
        cfg: &Config,
        job: &str,
        snap: &Snapshot,
        now: u64,
    ) -> Result<(Option<Lease>, Assessment), DecideError> {
        self.pick_by(cfg, job, snap, &[], None, now)
    }

    /// `pick` with rules of the caller on top (e.g. the model the job needs), in a given order (None: the job's own).
    /// A renew does not look at those rules again.
    pub fn pick_by(
        &mut self,
        cfg: &Config,
        job: &str,
        snap: &Snapshot,
        extra: &[Rule],
        order: Option<Order>,
        now: u64,
    ) -> Result<(Option<Lease>, Assessment), DecideError> {
        self.prune(now);
        let (m, a) = pick_by(cfg, job, snap, &self.list, &self.holds, extra, order, now)?;
        Ok((m.map(|m| self.take(cfg, job, &m, now)), a))
    }

    /// `spread`: up to `count` leases, one per slot given.
    pub fn spread(
        &mut self,
        cfg: &Config,
        job: &str,
        count: u32,
        snap: &Snapshot,
        now: u64,
    ) -> Result<(Vec<Lease>, Assessment), DecideError> {
        self.spread_by(cfg, job, count, snap, &[], None, now)
    }

    /// `spread` with rules of the caller on top, in a given order (None: the job's own).
    #[allow(clippy::too_many_arguments)]
    pub fn spread_by(
        &mut self,
        cfg: &Config,
        job: &str,
        count: u32,
        snap: &Snapshot,
        extra: &[Rule],
        order: Option<Order>,
        now: u64,
    ) -> Result<(Vec<Lease>, Assessment), DecideError> {
        self.prune(now);
        let (ms, a) = spread_by(cfg, job, count, snap, &self.list, &self.holds, extra, order, now)?;
        Ok((ms.iter().map(|m| self.take(cfg, job, m, now)).collect(), a))
    }

    /// Give a machine back (the job ended or did not start). False when there was no such lease.
    pub fn release(&mut self, id: &str, now: u64) -> bool {
        let Some(l) = self.remove(id) else { return false };
        let mut e = Event::new(now, EventKind::LeaseReleased, &l.machine);
        (e.job, e.id) = (Some(l.job), Some(l.id));
        self.log(e);
        true
    }

    fn remove(&mut self, id: &str) -> Option<Lease> {
        let i = self.list.iter().position(|l| l.id == id)?;
        Some(self.list.remove(i))
    }

    /// Extend a lease by its job's lease time from now (long jobs call this while they run), after assessing its
    /// machine again: when the machine no longer passes (its owner came back, it got hot, a hold by hand), the lease
    /// is dropped and the reasons are returned. The holder's own lease and the other leases of the same job on the
    /// same machine do not count against it (a machine with two slots of the job is not "all slots leased").
    pub fn renew(&mut self, cfg: &Config, id: &str, snap: &Snapshot, now: u64) -> Result<Lease, RenewError> {
        self.prune(now);
        let l = self
            .list
            .iter()
            .find(|l| l.id == id)
            .cloned()
            .ok_or(RenewError::NotFound)?;
        let others: Vec<Lease> = self
            .list
            .iter()
            .filter(|o| !(o.machine == l.machine && o.job == l.job))
            .cloned()
            .collect();
        let reasons = match assess(cfg, &l.job, snap, &others, &self.holds, now) {
            Ok(a) => a
                .rejected
                .into_iter()
                .find(|r| r.machine == l.machine)
                .map(|r| r.reasons),
            Err(e) => Some(vec![e.to_string()]), // the job left the configuration
        };
        if let Some(reasons) = reasons {
            self.remove(id);
            let mut e = Event::new(now, EventKind::LeaseRevoked, &l.machine);
            (e.job, e.id, e.reasons) = (Some(l.job.clone()), Some(l.id.clone()), reasons.clone());
            self.log(e);
            return Err(RenewError::Revoked {
                lease: Box::new(l),
                reasons,
            });
        }
        let seconds = cfg.jobs.get(&l.job).map(|j| j.lease_seconds).unwrap_or(600);
        let l = self.list.iter_mut().find(|x| x.id == id).expect("found above");
        l.until = now + seconds;
        Ok(l.clone())
    }
}

/// Why a lease was not renewed.
#[derive(Debug, Clone, PartialEq)]
pub enum RenewError {
    /// No such lease (released, run out, or never given).
    NotFound,
    /// The machine no longer passes the job's checks; the lease is gone.
    Revoked { lease: Box<Lease>, reasons: Vec<String> },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::Signals;

    const CFG: &str = r#"
[machines.a]
priority = 1
accel = "cuda"
jobs = { big = 1, many = 2 }
[machines.b]
priority = 2
accel = "cuda"
jobs = { big = 1, many = 1 }
[jobs.big]
mode = "exclusive"
lease_seconds = 100
[jobs.many]
mode = "spread"
lease_seconds = 50
"#;

    #[test]
    fn pick_leases_until_released_or_expired() {
        let cfg = Config::from_toml(CFG).unwrap();
        let mut book = Leases::new();
        let snap = Snapshot::new();
        let (l1, _) = book.pick(&cfg, "big", &snap, 1000).unwrap();
        let l1 = l1.unwrap();
        assert_eq!((l1.machine.as_str(), l1.until), ("a", 1100));
        let (l2, _) = book.pick(&cfg, "big", &snap, 1000).unwrap();
        assert_eq!(l2.unwrap().machine, "b");
        let (none, a) = book.pick(&cfg, "big", &snap, 1000).unwrap();
        assert!(none.is_none() && a.usable.is_empty());
        assert!(book.release(&l1.id, 1000));
        assert!(!book.release(&l1.id, 1000));
        assert_eq!(book.pick(&cfg, "big", &snap, 1000).unwrap().0.unwrap().machine, "a");
        // all leases run out at 1100
        assert_eq!(book.active(1100).len(), 0);
    }

    #[test]
    fn spread_and_renew() {
        let cfg = Config::from_toml(CFG).unwrap();
        let mut book = Leases::new();
        let snap = Snapshot::new();
        let (ls, _) = book.spread(&cfg, "many", 5, &snap, 0).unwrap();
        assert_eq!(
            ls.iter().map(|l| l.machine.as_str()).collect::<Vec<_>>(),
            vec!["a", "a", "b"]
        );
        assert!(
            book.spread(&cfg, "many", 1, &snap, 10).unwrap().0.is_empty(),
            "all slots leased"
        );
        let renewed = book.renew(&cfg, &ls[0].id, &snap, 40).unwrap();
        assert_eq!(
            renewed.until, 90,
            "the other leases of machine a do not count against it"
        );
        assert_eq!(book.active(60).len(), 1, "the renewed one is still there");
        assert_eq!(book.renew(&cfg, "nope", &snap, 60), Err(RenewError::NotFound));
        // the exclusive job cannot take a while a spread lease... it can: spread leases hold their own slots only
        assert_eq!(book.pick(&cfg, "big", &snap, 60).unwrap().0.unwrap().machine, "a");
    }

    #[test]
    fn renew_assesses_the_machine_again() {
        let cfg = Config::from_toml(&format!(
            "{CFG}\n[[machines.a.rules]]\nsignal = \"idle_seconds\"\nmin = 300\nbecause = \"someone is using it\"\n"
        ))
        .unwrap();
        let mut book = Leases::new();
        let mut snap = Snapshot::new();
        snap.insert("a".into(), Signals::from([("idle_seconds".to_string(), (900.0, 0))]));
        let (ls, _) = book.spread(&cfg, "many", 2, &snap, 0).unwrap();
        assert_eq!(
            ls.iter().map(|l| l.machine.as_str()).collect::<Vec<_>>(),
            vec!["a", "a"]
        );
        assert!(book.renew(&cfg, &ls[1].id, &snap, 10).is_ok());
        // the owner comes back
        snap.insert("a".into(), Signals::from([("idle_seconds".to_string(), (5.0, 20))]));
        match book.renew(&cfg, &ls[0].id, &snap, 20) {
            Err(RenewError::Revoked { lease, reasons }) => {
                assert_eq!(lease.id, ls[0].id);
                assert!(reasons.iter().any(|r| r.contains("someone is using it")), "{reasons:?}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(book.active(20).len(), 1, "only the refused lease is gone");
        assert_eq!(book.renew(&cfg, &ls[0].id, &snap, 20), Err(RenewError::NotFound));
        // a hold by hand refuses the next renew too
        let mut book = Leases::new();
        let (ls, _) = book.spread(&cfg, "many", 3, &Snapshot::new(), 0).unwrap();
        let b = ls.iter().find(|l| l.machine == "b").unwrap();
        book.hold(&cfg, "b", None, None, "game", 0).unwrap();
        assert!(matches!(
            book.renew(&cfg, &b.id, &Snapshot::new(), 10),
            Err(RenewError::Revoked { .. })
        ));
    }

    #[test]
    fn holds_by_hand() {
        let cfg = Config::from_toml(CFG).unwrap();
        let mut book = Leases::new();
        let snap = Snapshot::new();
        // a held for every job until 100: pick goes to b, with the reason
        let h = book.hold(&cfg, "a", None, Some(100), "playing", 0).unwrap();
        let (l, a) = book.pick(&cfg, "big", &snap, 10).unwrap();
        assert_eq!(l.unwrap().machine, "b");
        assert!(a
            .rejected
            .iter()
            .any(|r| r.machine == "a" && r.reasons == vec!["held by hand until 100: playing".to_string()]));
        assert!(book.unhold(&h.id, 10));
        // a hold for one job leaves the others (a new book: the exclusive lease above holds b for every job)
        let mut book = Leases::new();
        book.hold(&cfg, "a", Some("many"), None, "", 10).unwrap();
        assert_eq!(
            book.pick(&cfg, "big", &snap, 20).unwrap().0.unwrap().machine,
            "a",
            "big is not held"
        );
        let mut book = Leases::new();
        book.hold(&cfg, "a", Some("many"), None, "", 10).unwrap();
        let (ls, _) = book.spread(&cfg, "many", 5, &snap, 20).unwrap();
        assert_eq!(ls.iter().map(|l| l.machine.as_str()).collect::<Vec<_>>(), vec!["b"]);
        assert!(book.hold(&cfg, "nope", None, None, "", 0).is_err());
        assert!(book.hold(&cfg, "a", Some("nope"), None, "", 0).is_err());
        assert!(
            book.hold(&cfg, "a", None, Some(5), "", 10).is_err(),
            "ends before it starts"
        );
        // a timed hold runs out by itself
        let mut book = Leases::new();
        book.hold(&cfg, "a", None, Some(100), "", 0).unwrap();
        assert_eq!(book.holds(99).len(), 1);
        assert_eq!(book.holds(100).len(), 0);
        assert!(!book.unhold("nope", 100));
    }

    #[test]
    fn save_and_load_keep_leases_and_holds() {
        let cfg = Config::from_toml(CFG).unwrap();
        let path = std::env::temp_dir().join(format!("tasukeai-test-{}.json", std::process::id()));
        let mut book = Leases::new();
        let (l, _) = book.pick(&cfg, "big", &Snapshot::new(), 1000).unwrap();
        book.hold(&cfg, "b", Some("many"), None, "kept", 1000).unwrap();
        book.hold(&cfg, "b", None, Some(1050), "short", 1000).unwrap();
        book.save(&path).unwrap();
        let mut again = Leases::load(&path, 1060).unwrap();
        assert_eq!(again.active(1060).to_vec(), vec![l.unwrap()]);
        assert_eq!(
            again.holds(1060).iter().map(|h| h.note.as_str()).collect::<Vec<_>>(),
            vec!["kept"],
            "the short one ran out"
        );
        // ids go on from where they were, so a new hold does not reuse one
        let h = again.hold(&cfg, "a", None, None, "", 1060).unwrap();
        assert!(!book.holds(1000).iter().any(|o| o.id == h.id));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            Leases::load(&path, 0).unwrap().active(0).len(),
            0,
            "no file: a new book"
        );
    }

    #[test]
    fn leases_carry_the_job_endpoint() {
        let cfg = Config::from_toml(
            r#"
[machines.a]
priority = 1
accel = "cuda"
jobs = { many = 1 }
endpoints = { llm = "http://a:11434/v1", other = "http://a:1" }
[jobs.many]
mode = "spread"
endpoint = "llm"
"#,
        )
        .unwrap();
        let (ls, a) = Leases::new().spread(&cfg, "many", 1, &Snapshot::new(), 0).unwrap();
        assert_eq!(ls[0].endpoint.as_deref(), Some("http://a:11434/v1"));
        assert_eq!(a.usable[0].endpoint.as_deref(), Some("http://a:11434/v1"));
        // a job naming an endpoint a machine with a slot lacks is a configuration error
        let bad = Config::from_toml(
            r#"
[machines.a]
priority = 1
accel = "cuda"
jobs = { many = 1 }
[jobs.many]
mode = "spread"
endpoint = "llm"
"#,
        );
        assert!(bad.unwrap_err().to_string().contains("does not have"));
    }

    #[test]
    fn events_of_leases_holds_and_usable() {
        let cfg = Config::from_toml(CFG).unwrap();
        let snap = Snapshot::new();
        let mut book = Leases::new();
        let (l, _) = book.pick(&cfg, "big", &snap, 1000).unwrap();
        let l = l.unwrap();
        assert!(book.release(&l.id, 1010));
        book.pick(&cfg, "big", &snap, 1020).unwrap();
        let h = book.hold(&cfg, "b", None, Some(1500), "fan", 1030).unwrap();
        assert!(book.unhold(&h.id, 1040));
        book.hold(&cfg, "b", Some("many"), Some(1100), "", 1050).unwrap();
        book.active(1200); // the second lease (until 1120) and the hold (until 1100) ran out
        let kinds: Vec<_> = book
            .events(0)
            .iter()
            .map(|e| (e.at, e.kind, e.machine.as_str()))
            .collect();
        use EventKind::*;
        assert_eq!(
            kinds,
            vec![
                (1000, LeaseTaken, "a"),
                (1010, LeaseReleased, "a"),
                (1020, LeaseTaken, "a"),
                (1030, HoldSet, "b"),
                (1040, HoldEnded, "b"),
                (1050, HoldSet, "b"),
                (1200, LeaseExpired, "a"),
                (1200, HoldExpired, "b")
            ]
        );
        assert_eq!(book.events(0)[6].until, Some(1120));
        assert_eq!(book.events(1040).len(), 4, "since a time");
        // usable: an event at the first look and on each change, not when only the reasons change
        book.note_usable("big", "a", false, &["hot".into()], 1300);
        book.note_usable("big", "a", false, &["hotter".into()], 1315);
        book.note_usable("big", "a", true, &[], 1330);
        let u: Vec<_> = book
            .events(1300)
            .iter()
            .map(|e| (e.at, e.kind, e.reasons.clone()))
            .collect();
        assert_eq!(
            u,
            vec![(1300, Unusable, vec!["hot".to_string()]), (1330, Usable, vec![])]
        );
        // older than 7 days: forgotten
        book.active(1200 + EVENT_SECONDS + 1);
        assert_eq!(book.events(0).len(), 2);
    }

    #[test]
    fn events_file_appends_and_rewrites() {
        let path = std::env::temp_dir().join(format!("tasukeai-test-{}.events.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let cfg = Config::from_toml(CFG).unwrap();
        let mut book = Leases::new();
        book.hold(&cfg, "a", None, None, "x", 100).unwrap();
        book.save_events(&path).unwrap();
        book.hold(&cfg, "b", None, None, "", 200).unwrap();
        book.save_events(&path).unwrap();
        book.save_events(&path).unwrap(); // nothing new: nothing written
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
        let mut again = Leases::new();
        again.load_events(&path, 300).unwrap();
        assert_eq!(again.events(0).iter().map(|e| e.at).collect::<Vec<_>>(), vec![100, 200]);
        // a torn last line is skipped
        std::fs::write(&path, std::fs::read_to_string(&path).unwrap() + "{\"at\": 3").unwrap();
        let mut torn = Leases::new();
        torn.load_events(&path, 300).unwrap();
        assert_eq!(torn.events(0).len(), 2);
        // once old lines are many, the file is rewritten with the kept ones only
        std::fs::remove_file(&path).unwrap();
        let mut big = Leases::new();
        for i in 0..2000 {
            big.note_usable("big", "a", i % 2 == 0, &[], i);
        }
        big.save_events(&path).unwrap();
        big.active(1999 + EVENT_SECONDS - 100); // all but the last ~100 are now too old
        big.note_usable("big", "a", true, &[], 1999 + EVENT_SECONDS - 100); // a change (the last was false)
        big.save_events(&path).unwrap();
        let n = std::fs::read_to_string(&path).unwrap().lines().count();
        assert_eq!(n, big.events(0).len(), "rewritten: {n} lines");
        assert!(n < 200);
        std::fs::remove_file(&path).unwrap();
    }
}
