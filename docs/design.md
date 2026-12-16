# tasukeai — design notes

*tasukeai* (助け合い) is Japanese for "helping each other". tasukeai decides **which machine should take a piece of
work now**, among machines that also have other lives: a desktop someone plays games on, a laptop that leaves the
house, a mini PC that runs hot. It does not run the work. It answers the question, with reasons, to whatever runs
it: a workflow engine, a batch script, an LLM proxy.

Status: early. What is built is in the README; how to configure and call it is in [configuration.md](configuration.md)
and [api.md](api.md). These notes say why it is so.

## Why

Small fleets of mixed machines (workstations, laptops, a few VMs with GPUs) have spare capacity most of the day, but
using it safely needs answers that general schedulers do not give out of the box:

- Is someone using this machine right now (input in the last minutes)?
- Is it on battery, too hot, away from home, asleep?
- How much GPU memory and RAM is *actually usable* now, not installed?
- Which machine is the strongest that is free, and do not give it to two jobs at once.

Existing tools cover parts of this. HTCondor schedules work onto idle desktops, but brings its own agents, queues
and execution. Kubernetes scheduler plugins read GPU metrics from Prometheus, but only for pods. LLM load balancers
route to healthy inference servers, but know nothing about the machine's owner. tasukeai sits in between:

- **Inputs it does not own**: metrics the machines already export to a Prometheus-compatible store (node_exporter,
  windows_exporter, GPU exporters, textfile collectors), plus optional quick HTTP checks at decision time.
- **No agent on the machines**, no queue, no execution. One binary, one config file.
- **Owner policies as rules**: "only on AC", "only after 10 minutes without input", "not above 80 °C".

## Concepts

| Concept | Meaning |
|---|---|
| machine | A computer that may take work. Static facts in config: accelerator (cuda, rocm, metal, cpu), total VRAM / RAM, priority (lower = stronger), labels, which jobs are installed there, slots per job. |
| signal | A value about a machine now, read by a PromQL expression or an HTTP check: `up`, `ram_usable_bytes`, `vram_free_bytes`, `gpu_busy_ratio`, `gpu_temp_celsius`, `thermal_state`, `on_ac`, `idle_seconds`, ... Expressions are config, so tasukeai hard-codes no metric names; presets ship for common exporters. |
| job kind | What a piece of work needs: accelerators, VRAM, RAM, policy overrides, the mode below. |
| policy | Rules a machine must pass to take work: per machine (owner rules, optionally only for some jobs) and per job (needs), plus rules of the caller for one decision (`min.` / `max.` query parameters, v0.4.0). Each failed rule becomes a human-readable reason. |
| lease | A short reservation tasukeai keeps after handing out a machine, so that the next decision (before metrics catch up, or while the job loads its model) does not hand it out again. Released by the caller or by timeout. Jobs named in `not_with` are kept off a machine the other has leased. |
| endpoint | A named address of a service on a machine (e.g. `llm` = its OpenAI-compatible base URL). A job names the endpoint it uses; leases and `rank` answers carry its URL, so callers keep no address table of their own (#13, v0.2.0). |
| hold | A person keeps a machine out by hand, for every job or for some jobs, with an optional end time and a note ("playing a game until 23:00"). Held machines are not offered; the reason says why (#9, v0.2.0). |

## Modes

| Mode | For | Behaviour |
|---|---|---|
| `exclusive` | One heavy job that occupies a machine (training, a long render) | Machines that pass all rules, in the job's order (priority unless set to energy); the first gets a lease. Leased machines are not offered again. |
| `spread` | N copies of the same work in parallel (extraction workers, batch inference) | Fill slots in the job's order: each machine has a number of slots for the job kind; returns up to N assignments, each with a lease. Asking again later rebalances to what is free then. |
| `rank` | Short requests, one at a time (LLM chat completions) | No lease. Returns the usable machines in order. Metrics may be up to a scrape interval old, so `rank` can add quick HTTP checks (e.g. "does the inference server answer within 2 s", "is the GPU busy right now") with a short cache. |

## Interfaces

HTTP (JSON):

- `GET /machines` — every machine's signals and what could not be collected.
- `GET /assess?job=<kind>` — usable machines in order and the reasons for the others (no lease).
- `POST /pick?job=<kind>` — `exclusive`: the chosen machine and its lease; 409 with the reasons when none is free.
- `POST /spread?job=<kind>&count=N` — `spread`: up to N leases (a machine once per slot); 409 when none.
- `GET /rank?job=<kind>` — `rank`: usable machines in order, no lease.
- `GET /leases`, `POST /leases/<id>/renew` (long jobs extend their lease; the machine is assessed again and a failed
  check ends the lease with 409), `DELETE /leases/<id>` (the job ended or did not start).
- `POST /holds` (`{"machine", "job"?, "minutes"?, "note"?}`), `GET /holds`, `DELETE /holds/<id>` — holds by hand.
  Setting a hold does not touch leases already given right away; their next renew is refused.
- `GET /history`, `GET /events`, `GET /rules` — the past of the signals, what happened, the rules (for the admin page).
- Planned: `GET /metrics` — tasukeai's own state for Prometheus (decisions, leases, reasons).

CLI (for scripts and workflow engines): `tasukeai pick <kind> --server URL` prints the machine name and the lease id
(exit code 75 when none can take it, with the reasons on stderr), `tasukeai release <lease> --server URL`;
`tasukeai signals` and `tasukeai assess <kind>` decide locally without leases; `tasukeai hold <machine> [--job J]
[--minutes M] [--note N] --server URL` and `tasukeai unhold <id> --server URL` for holds by hand.

### Admin page

- A page at `/ui`, served by the same binary, off unless `[ui] enabled = true` (v0.9.0). Static files built into the
  binary; the browser reads the public JSON API (`/jobs`, `/assess`, `/machines`, `/leases`, `/holds`), so the CLI and
  the page always agree and the page adds nothing to the server's memory between requests. A separate process would
  cost more (its own runtime and, on Kubernetes, its own Pod) for a page that only serves files.
- Pages behind a side menu, written with Preact + htm, uPlot (time series) and Observable Plot with d3 (timeline,
  heatmap) from `ui/vendor/` (no build step, no CDN): a page grows without a framework of its own; the libraries add
  about 560 KB to the binary, most of it Plot and d3.
- The past is not kept by the deciding process where another system already keeps it: signals come from the metrics
  server (`/history` sends the configured queries as range queries). Only what tasukeai alone knows is recorded:
  leases, holds and whether each job was usable on each machine, as changes, for 7 days (`/events`).
- Read-only: machines, signals, why each is not usable, leases, holds. Buttons that change things (hold, release)
  come later, and only with an API key set, because anyone who reaches the page could otherwise use them.
- Because the page uses nothing but the public API, it can move to a process of its own without being rewritten, once
  it holds state on the server: a login flow (OIDC sessions), a view over several replicas or clusters, history. Then
  the deciding process stays small and inside, and only the page faces users. Until then, one binary.
- Single sign-on later, in this order: an authenticating proxy in front (oauth2-proxy, a forward-auth middleware),
  which needs no change here; then, if needed, tasukeai checking OIDC bearer tokens next to the API key.

### Configuration and state

- **Configuration** (machines, jobs, rules, endpoints) is a file (TOML) and is not edited from the page: it belongs in
  version control (e.g. a Kubernetes ConfigMap from git), so what runs never drifts from what was reviewed.
- **State** (leases, holds): `[state] path = "/data/state.json"` keeps it in a JSON file, written whole after every
  change (to a temporary file, then renamed, so a crash never leaves half a file) and loaded on start, dropping what
  ran out meanwhile (v0.3.0, #1). Without it, memory only. A JSON file rather than SQLite: the state is small, has
  one writer (the process, under one lock) and is always read whole; a rename is safe on network file systems too,
  where SQLite's locking is not.

Integrations stay outside the core: a LiteLLM callback that filters deployments with `/rank`, a workflow-engine task
that calls `pick` and passes the machine on.

## Process or library

tasukeai comes in two forms built from one core:

| Form | What | Good for |
|---|---|---|
| **process** | The `tasukeai` binary: the HTTP API above and a CLI | Several callers sharing one view and **one set of leases** (`exclusive`, `spread`): a workflow engine, scripts on different machines, an LLM proxy |
| **library** | The `tasukeai-core` crate (Rust), later bindings for other languages (Python first, for LLM proxies and workflow engines written in it) | Deciding inside the caller, without a network hop: `rank` in an LLM proxy callback, a single program that places its own workers |

- The core holds everything that decides: configuration, signal collection (PromQL and HTTP checks), rules,
  modes and reasons. The binary only adds the HTTP and CLI faces and a lease store shared by its callers.
- Leases live where decisions are made. A library instance keeps its own leases, which is enough for one caller.
  Independent callers that must not get the same machine should share a process (or, later, a shared lease store).
- The same configuration file works for both forms.

Layout: a Cargo workspace with `crates/tasukeai-core` (library) and `crates/tasukeai` (binary). Planned: language
bindings as separate crates/packages on top of the core.

## Freshness and failure

- A signal older than a limit (default 2 minutes) counts as unknown, and unknown fails the rules that need it: a
  machine that stopped reporting (off, asleep, away) is not offered.
- If the metrics store does not answer, `exclusive` and `spread` give nothing (fail closed); `rank` may fall back to
  its HTTP checks only.
- The work itself still checks what it needs when it starts (for example free VRAM after stopping other services) and
  gives the machine back with a retry code when it does not fit; the caller asks again and gets the next machine.

## Two jobs on one machine

Slots are counted per job, so a machine with a slot for each of two jobs takes both. Often that is right (a short job
next to an idle model server), and when it is not, a rule on a signal cannot prevent it: jobs that start in the same
second are both placed before any metric moves. Seen with two `spread` jobs on a machine with 16 GB, leased one second
apart: the rule of one ("no model loaded") took its lease back three minutes later, at its next renew. `not_with` is
decided from the leases, under the same lock, so there is no gap. It is written on the job, not on the machine: whether
two pieces of work fit together depends on what they load.

The first to lease wins; there is no priority between jobs and no queue. Two jobs on the same schedule need different
hours, or the later one finds its machines taken every time.

## Rules are fixed kinds, not a language

A rule is a signal with `min` and/or `max`. A tiny expression language was considered and left out: every reason can be
written from the rule itself, the admin page can draw the bounds on the charts, and what needs arithmetic can do it in
the PromQL of the signal.

## Open questions

- Leases and holds across restarts: done, a JSON file when `[state] path` is set (see "Configuration and state").
- Whether `rank` should also learn which machine already has a model loaded (fewer reloads). A request can already ask
  for a machine that *has* the model (`model=<name>`).
- Power and energy: done as an order (`order = "energy"`, static `watts` and `seconds` measured once; see
  configuration.md "Order"). Open: watts from a live signal instead of a static value.
