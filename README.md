# tasukeai

*tasukeai* (助け合い) is Japanese for "helping each other".

tasukeai tells **which machine should take a piece of work now**, among machines that also have other lives: a
desktop someone plays games on, a laptop that leaves the house, a mini PC that runs hot. It reads the metrics the
machines already export (Prometheus-compatible) and applies the owners' rules ("only on AC", "only after 10 minutes
without input", "not above 80 °C"). It does not run the work; it answers, with reasons, to whatever runs it.

```mermaid
flowchart LR
    subgraph fleet["Machines (no agent installed)"]
        desk["desk"]
        mini["mini PC"]
        laptop["laptop"]
    end
    prom[("Prometheus-compatible<br/>metrics store")]
    t["tasukeai<br/>rules, modes, leases"]
    caller["Workflow engine / batch script / LLM proxy"]

    fleet -- "exporters" --> prom
    prom -- "PromQL" --> t
    t -. "HTTP checks" .-> fleet
    caller -- "pick / spread / rank" --> t
    t -- "machine + lease + endpoint,<br/>or the reasons why not" --> caller
    caller -- "runs the work" --> fleet
```

- **Prometheus exporters or OpenTelemetry.** Built-in presets for node_exporter, windows_exporter and the
  OpenTelemetry Collector's host metrics, read with PromQL from the store they already go to.
- **No agent, no queue, no execution.** One binary, one TOML file. Signals come from the exporters you already run,
  plus optional HTTP checks at decision time.
- **Three modes.** `exclusive` (one heavy job per machine, with a lease), `spread` (N workers over free slots),
  `rank` (usable machines in order, for short requests such as LLM chat).
- **Jobs that do not fit together.** `not_with` keeps two jobs off the same machine, whichever leases first.
- **Reasons, not just answers.** Every machine left out says why: `idle_seconds = 120 < 600 (someone is using it)`.
- **Fail closed.** A machine that stops reporting (off, asleep, away) has unknown signals, and unknown fails its rules.
- **A page to look at.** `/ui` (off by default, read-only): machines, jobs, signals over time with the bounds of
  the rules, and a timeline of leases, holds and why a machine was not usable.
- **Small.** A static binary of about 8 MiB using a few MiB of memory; runs on edge devices (x86_64, aarch64) with
  systemd, Docker or Kubernetes.

Status: early. The decision core, signal collection, leases, holds, state and the admin page are built and tested;
v0.x may still change the configuration.

## Quick start

```sh
cp examples/tasukeai.toml tasukeai.toml    # describe your machines and jobs
docker compose -f docker/compose.yaml up -d
curl -s 'localhost:9660/assess?job=train'  # who can take it, and why not
curl -s -X POST 'localhost:9660/pick?job=train'
```

## Docs

| | |
|---|---|
| [Configuration](docs/configuration.md) | signals, machines, jobs, rules, how a decision is made, the admin page |
| [HTTP API and CLI](docs/api.md) | calls, leases, endpoints, holds, history, events, scripts |
| [Deployment](docs/deployment.md) | binary, systemd, Docker, Kubernetes (Helm), footprint |
| [Development](docs/development.md) | building, CI, releases |
| [Security](docs/security.md) | reporting a vulnerability, the trust model, hardening |
| [Design notes](docs/design.md) | why, concepts, open questions |

## The name

*tasukeai* (助け合い) means "helping each other". *Tasuke* (助け) is "help"; *ai* (合い, from *au*, "to come
together") makes it mutual, something done together. The pun is intended: the work it was made for is AI work
(LLM chat, extraction, training) on whatever machines can lend a hand right now, and read as English the name
ends in "AI".

## License

Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
