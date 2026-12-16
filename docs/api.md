# HTTP API and CLI

`tasukeai serve` answers on port 9660 (`--listen`, default `0.0.0.0:9660`).

## Authentication (optional)

| `TASUKEAI_API_KEY` | What happens |
|---|---|
| not set | No authentication: anyone who reaches the port can use the API. `serve` says so on start. Keep it on a network you trust |
| set | Every route except `GET /health` needs the key: `Authorization: Bearer <key>` or `X-API-Key: <key>`; without it, or with a wrong one, 401 |
| set but empty | `serve` refuses to start (most likely a secret that did not load) |

The CLI commands that talk to a server (`pick`, `release`, `hold`, `unhold`, `holds`) send the key from the same
variable. `tasukeai health` (the container health check) needs none.

```sh
TASUKEAI_API_KEY=$(cat key) tasukeai serve
curl -H "Authorization: Bearer $(cat key)" 'http://127.0.0.1:9660/rank?job=chat'
```

## HTTP

| Call | Answer |
|---|---|
| `GET /health` | `ok` |
| `GET /machines` | every machine's signals (`snapshot`: signal → `[value, collected at]`), what could not be collected (`errors`) and the server's clock (`now`) |
| `GET /jobs` | the job names and modes, and `stale_after_seconds` (no rules, URLs or other configuration; the rules are `/rules`) |
| `GET /ui` | the admin page, with `[ui] enabled` ([configuration.md](configuration.md#admin-page)); 404 otherwise |
| `GET /assess?job=<kind>` | usable machines in order, reasons for the others (no lease); takes rules of the caller like `/rank` |
| `POST /pick?job=<kind>` | `exclusive`: `{machine, lease, assessment}`; 409 with the reasons when none is free; takes rules of the caller like `/rank` |
| `POST /spread?job=<kind>&count=N` | `spread`: up to N leases, a machine once per free slot; 409 when none; takes rules of the caller like `/rank` |
| `GET /rank?job=<kind>[&model=<name>][&min.<signal>=x][&max.<signal>=x]` | `rank`: `{machines, endpoints, assessment}`, no lease |
| `GET /leases` | the leases that have not run out |
| `POST /leases/<id>/renew` | assess the machine again, then extend the lease by its job's `lease_seconds`; 409 `{error: "revoked", lease, reasons}` (and the lease dropped) when the machine no longer passes; 404 when there is no such lease |
| `DELETE /leases/<id>` | give the machine back |
| `POST /holds` | keep a machine out by hand: `{"machine", "job"?, "minutes"?, "note"?}`; 201 with the hold |
| `GET /holds` | the holds that have not run out |
| `GET /events?seconds=N&machine=<m>&job=<j>` | what happened, oldest first: `{now, since, kept_seconds, events: [{at, kind, machine, job?, id?, until?, reasons?, note?}]}`; below |
| `GET /rules` | every machine's and job's rules (`signal`, `min`, `max`, `because`, `jobs`) and the machines each job has a slot on, for drawing thresholds; no URLs, queries or other configuration |
| `GET /history?machine=<m>&signal=<s>&seconds=N[&end=T]` | the past of signals (one machine's, one signal on every machine, or one of one) from the metrics server: `{start, end, step, series: [{machine, signal, points: [[t, v], ...]}], no_history, errors}`; below |
| `DELETE /holds/<id>` | end a hold |

## Leases

A lease is a short reservation after a machine is handed out, so the next decision does not hand it out again before
its metrics catch up or while the work loads its model. A lease of an `exclusive` job holds the whole machine; a
`spread` lease holds one slot of its own job, and keeps off the jobs it is not together with (`not_with`,
[configuration.md](configuration.md#jobs-that-do-not-fit-together)). Decisions and leases are taken under one lock, so
two callers never get the same slot.

A renew assesses the machine again with the same checks as a new lease (holds, the machine's and the job's rules; the
holder's own lease and the other leases of the same job on that machine do not count against it). When a check fails
(its owner came back, it got hot, someone set a hold, a `not_with` job has a lease there) the answer is 409 with the
reasons and the lease is gone, so a caller that renews every few minutes stops sending work there soon after. There is no grace time: one failed check at
renew time ends the lease. A signal that flickers should get its margin in the rule itself (or in what reports it).

```mermaid
sequenceDiagram
    participant W as Caller (workflow, script)
    participant T as tasukeai
    participant M as Machine
    W->>T: POST /pick?job=train
    T-->>W: machine, lease (and endpoint)
    W->>M: run the work
    loop every few minutes
        W->>T: POST /leases/{id}/renew
        T-->>W: 200, or 409 + reasons: stop using the machine
    end
    W->>T: DELETE /leases/{id}
    Note over T: a lease that is not renewed<br/>runs out by itself
```

If the work finds out on start that it does not fit after all (say, free VRAM), it releases the lease and the caller
asks again; the next machine comes.

## Endpoints

A machine may name addresses of its services (`endpoints = { llm = "http://desk:11434/v1" }`) and a job the one it
uses (`endpoint = "llm"`). Each lease then carries `endpoint` (the URL), and `/rank` answers `endpoints` in the order
of `machines`, so callers need no address table of their own.

Rejected machines carry their `endpoint` too, so a caller that routes by address (an LLM proxy with a list of
servers) can tell "known but not usable now" from "not known to tasukeai".

## Rules of the caller

`/pick`, `/spread`, `/rank` and `/assess` take extra rules for one decision as query parameters:

- `min.<signal>=<number>` and `max.<signal>=<number>` (e.g. `min.vram_free_gb=10` for a model that needs 10 GB); the
  reason ends in `(asked by the caller)`.
- `model=<name>`: a machine that serves that model, by its `models` list ([configuration.md](configuration.md#signals));
  the reason reads `model:<name> unknown (the model is not on this machine)`.

Like configured rules, a missing or stale signal fails them. They count for that decision only: a renew assesses the
machine without them (a model is not expected to leave a machine while it is lent; if it does, the caller's request
fails there).

## Order

`/pick`, `/spread`, `/rank` and `/assess` take `order=priority` or `order=energy` to order the usable machines another
way than the job's `order` for one decision (e.g. urgent work on a job ordered by energy,
[configuration.md](configuration.md#order)). An unknown value is a 400. The assessment says the `order` it used, and
each usable machine carries `energy_j` (its watts × the job's seconds on it) when both are known.

## History

`GET /history` sends the configured PromQL of each signal (never a query from the caller) to `[metrics] url` as a
`query_range`, from `end` (default now) back `seconds` (default 3600, from 60 up to 7 days), with a step of
`seconds / 1000` rounded up and at least 15 s, so about 1000 points a series. Give `machine`, `signal` or both (400
with neither, 404 for an unknown machine). Signals from HTTP checks have no history and are listed in `no_history`;
a query that fails is in `errors` and the others still answer. The queries of a request run in parallel and wait up
to `[metrics] timeout_ms` or 10 s, whichever is longer. Measured against VictoriaMetrics: one machine's 9 signals over
7 days 0.9 s (205 KB), one signal on 4 machines over 7 days 0.5 s.

## Events

The process keeps what happened for 7 days: `lease_taken`, `lease_released`, `lease_revoked` (a renew found the
machine no longer passing; with the `reasons`), `lease_expired` (not renewed; `until` is when it ran out), `hold_set`,
`hold_ended`, `hold_expired`, and `usable` / `unusable` for a job on a machine when that changed (with the reasons for
`unusable`). The background collection notes usable or not for every job on every machine after each round; an
event is noted when it changes, and once at the first round after a start, not when only the reasons change (a
number in them). Renews are not noted (a caller renews every few minutes; a lease's span is from taken to released,
revoked or run out). With `[state] path`, events are appended to a JSON Lines file next to the state file
(`state.json` -> `state.events.jsonl`), so saving the state does not rewrite them; the file is rewritten with the kept
events only once it holds as many old lines as kept ones (and at least 1000). A line that does not parse (a crash in
the middle of an append) is skipped when the file is read at start. Without a state file, events are kept in memory.
An event is about 120 bytes. Measured with 4 machines and 9 jobs over an evening hour: 12 events, so 7 days at that
rate are about 2,000 events and 250 KB.

## Holds

A person keeps a machine out by hand: for every job or one job, until a time or until ended. Held machines are not
offered by `pick`, `spread` or `rank`; the reason reads `held by hand[ for <job>][ until <time>][: <note>]`. Leases
already given stay until they run out or are released.

## CLI

All commands take `--config <file>` (default `tasukeai.toml`). Commands that talk to a running server take
`--server` (default `http://127.0.0.1:9660`).

| Command | Does |
|---|---|
| `tasukeai check` | validate the configuration, print machines and jobs |
| `tasukeai serve [--listen ADDR]` | serve the HTTP API |
| `tasukeai signals` | the signals of every machine now (local, no server) |
| `tasukeai assess <job>` | who can take the job now and why not (local, no lease) |
| `tasukeai pick <job>` | ask the server for a machine; prints `machine lease-id` |
| `tasukeai release <lease>` | give a lease back |
| `tasukeai hold <machine> [--job J] [--minutes M] [--note N]` | keep a machine out by hand; prints the hold id |
| `tasukeai unhold <hold>` | end a hold |
| `tasukeai holds` | list the holds |
| `tasukeai health [--addr ADDR]` | exit 0 when the server answers `/health` (for container health checks) |

`pick` exits **75** when no machine is free, with the reasons on stderr, so a script can wait and retry:

```sh
out=$(tasukeai pick train --server http://tasukeai:9660) || exit $?   # 75: none free now
read -r machine lease <<<"$out"
ssh "$machine" ./train.sh
tasukeai release "$lease" --server http://tasukeai:9660
```
