# bpic — BPIC Unified Rust Station (R1 offline slice + Rev 5 gap resolutions)

Implements the first engineering increment of `BPIC_Rust_Station_Amkor_Rev5.md` §6:
**read-only identity → parse → event journal → offline replay/diff**, plus the
code-level resolutions of review gaps G1–G10 (Rev 5 change log).
No live I/O exists in this slice; `--mode sim` only. Production modes are
deliberately unwired (the CLI rejects them).

## Layout (plan §2 boundaries)

| Crate | Owns | Must not own |
|---|---|---|
| `domain` | Event envelope (`schema_version` 1, `sdk_version`, dual-clock fields), identities, verdict vocabulary + `SortPermission`, idempotency keys, payload digests, `ClockObserver` (G6) | Device I/O |
| `flow` | Recipe YAML → typed IR compiler + lint; `deny_unknown_fields`, rejects unsupported steps | Device commands |
| `runtime` | Station lifecycle state machine with explicit transition table (`Hold`/`Abort`/`Quarantine` branches); **permission-gated `SortAck`** (G3) | UI, vendor limits |
| `hal` | Capability traits (`UartPort`, `IdentitySource`); byte-exact transport contract | Verdicts |
| `cyg` | CYG frame codec: CRLF requests, configurable completion markers (`_done`, `fixture_done`, `calibration_done` — P1 evidence, cross-check D5), incremental reader with overflow reset | Verdicts, MES |
| `tt` | TT frame codec: LF requests, `fixture_done`, prefix/value extraction | Verdicts |
| `sim` | Deterministic scripted fixture with fault scenarios: ok / missing-suffix / wrong-fixture / partial-frame | Live devices |
| `station_io` | Append-only JSONL journal (**durable by default: open+flush+`sync_all` per append (X1); buffered only for sim/replay/tests**), replay with schema validation, idempotency dedupe; **`StoragePolicy` free-disk fail-closed check (G2) with the real `OsProbe` (`statvfs`) recording which probe answered, `TraceSpool` per-run cap + station quota with protected-outbox eviction (G9), and `RuntimeManifest` write/read with schema version + bundle digests (G1/G7)** | Plugin code, terminal I/O |
| `handler` | Editable handler profile codec (G4): pure encode/decode, reviewed checksum set only (`none`/`sum8`/`xor8`/`crc8_ccitt`/`crc16_ccitt`), ambiguous intent tokens rejected; **status tokens (ACK/NACK) are matched as whole first tokens — never as a substring of a field value — a profile that demands a checksum is refused when that token is missing or empty, and a status token colliding with an intent token is refused at load**; **`ContractStatus` + `encode_live()` refuse to transmit an illustrative contract (X3)** | Ports, sockets, sort authority |
| `plugin_host` | SDK↔engine version negotiation and envelope schema gating (G1): reject out-of-range workers before any production event | Process management (X2) |
| `ui_profile` | Layout-safe profile resolution (G5): deterministic column layout — mandatory fields always visible, priority-desc then declaration-order tie-break; presentation-only | Rendering, widgets, Abort rebind |
| `ui` | **X4:** Ratatui rendering of the resolver's output — read-only view model, snapshot-tested at fixed sizes, minimal safety screen, DUT-ID masking, every condition also carries text (colour is never the only signal) | Terminal I/O, event loop, keybindings, business rules |
| `app` | `bpic` CLI: `doctor`, `lint`, `run --mode sim`, `replay`, `diff`, `ui-layout`, `ui-preview`, `handler-check`, `mcp`; and `durable` — the preflight → manifest → journaled-append path shared by the CLI, the tests and the MCP tools | Second sequence engine |
| `mcp` | **Model Context Protocol over stdio** (JSON-RPC 2.0 framing, the serve loop, the shape of a tool description): hands every call to the `ToolProvider` the application supplies | Station logic, journals, verdicts, any domain type |

Also: `schemas/event.schema.json` (SDK contract: `sdk_version`, dual-clock fields,
`trace_evicted`, `storage_refused`), `examples/recipes/fixture_identity.yaml`,
`examples/ui.toml`, `examples/handler.toml` (`contract_status = "illustrative"` —
X3 sign-off required before live encode), and `crates/app/tests/golden_replay.rs`
(offline goldens, including the durable run path).

## Build / test

```sh
cargo test --workspace          # 126 tests, no network, no I/O outside tempdir
cargo run -p bpic -- doctor --profile cyg --read-only
cargo run -p bpic -- lint examples/recipes/fixture_identity.yaml
BPIC_EXPECTED_FIXTURE_SN=SIM-FIX-0001 \
  cargo run -p bpic -- run --mode sim --scenario ok \
    --recipe examples/recipes/fixture_identity.yaml --journal /tmp/j.jsonl
cargo run -p bpic -- replay /tmp/j.jsonl
cargo run -p bpic -- diff /tmp/j.jsonl /tmp/j2.jsonl
cargo run -p bpic -- ui-layout examples/ui.toml --width 80
cargo run -p bpic -- ui-preview examples/ui.toml --replay /tmp/j.jsonl --width 100 --height 14
cargo run -p bpic -- handler-check examples/handler.toml
cargo run -p bpic -- mcp               # serve MCP over stdio (see below)
```

### Durable run path (`app::durable`)

`run` is one shared path (CLI and integration tests use the same code):

1. **Preflight (G2/X1)** — `check_storage_evidence(&OsProbe, journal, &StoragePolicy)`
   measures the journal's directory *before* the journal is created. A missing
   mount is refused with exit code `3` and a best-effort `storage_refused`
   journal record; it never `mkdir -p`s the mount that went missing. `Journal`
   and `RuntimeManifest` enforce the same rule themselves: an absent directory
   is a `JournalError::AbsentDirectory`, so the invariant holds for any caller,
   not only for `run`. A bare relative path (`bpic-journal.jsonl`, the CLI
   default) lives in the current directory and is accepted.
2. **Manifest (G1/G7)** — `<journal>.manifest.json` pins schema version, engine
   and negotiated SDK version, mode, adapter, `sha256` of the recipe/handler/UI
   files as shipped, and the storage evidence. `topology` is `unverified` until
   the R0 station inventory is signed.
3. **Events (G9)** — the first line of every journal is a `run_started` event
   (mode, adapter, scenario, whether an expected SN was bound — never the DUT
   identity, which the run has not read yet), so a run that died before its
   first station event still leaves the record that it began. Every event is
   charged against the per-run cap; a run
   that exceeds it is refused, not silently truncated. Evictions are journaled
   with the victim run and bytes lost; the run `ack`s when its result is durable.

```sh
BPIC_TRACE_PER_RUN_BYTES=200 cargo run -p bpic -- run --recipe ... --journal /tmp/j.jsonl
# -> error: trace budget: run 'R-2' over per-run cap of 200 bytes
# -> journal contains exactly one storage_refused record, exit 1
cargo run -p bpic -- run --recipe ... --journal /tmp/bpic-no-such-mount/j.jsonl
# -> preflight refused: ... mount lost?   exit 3
```

Exit codes are an operator contract and are tested through the real binary
(`crates/app/tests/cli_exit_codes.rs`): `3` is the storage preflight refusal
(`durable::exit_code`), `2` is a `diff` divergence, everything else is `1`.

### Agent surface (`bpic mcp`, crate `bpic-mcp`)

`bpic mcp` serves the **Model Context Protocol over stdio** so an agent can drive
the offline surface without shelling out. One JSON object per line, JSON-RPC 2.0;
stdout carries protocol frames only, so every diagnostic goes to stderr.

Eleven tools, and the split is the safety property:

| Tool | Writes? | What it does |
|---|---|---|
| `station_doctor`, `station_capabilities`, `event_schema` | no | Mode, capabilities, schema versions, exit-code contract |
| `lint_recipe`, `handler_check` | no | Recipe and handler-profile validation (G4, X3 status is *reported*, never inferred) |
| `ui_layout`, `ui_preview`, `replay_journal`, `diff_journals` | no | Deterministic layout, headless frame, journal read-back, first divergence |
| `storage_preflight` | no | Measures whether a journal could be recorded, creating nothing (G2/X1) |
| `run_sim` | **yes** | The one writing tool: preflight → manifest → journaled events. Annotated `readOnlyHint: false` so a client's permission gate can require confirmation |

There is **no transmit, hold, abort, or calibration tool**, because no such code
path exists in this build; absence is the guarantee, not a filter. A tool must
never be added to that table as a one-line change — a live tool needs a preflight
and a signed handler contract (X3) behind it. Every tool returns the *same text*
the CLI prints: `app::tools` is the single implementation, so an agent cannot see
a behaviour the operator does not, and cannot see one the CLI lacks.

Wiring it to a client (this repo ships `.pi/mcp.json` for pi; any MCP client
takes the same shape):

```json
{
  "mcpServers": {
    "bpic": {
      "command": "cargo",
      "args": ["run", "-q", "-p", "bpic", "--", "mcp"],
      "description": "BPIC test station, offline slice: read-only inspection plus a simulated durable run."
    }
  }
}
```

Paths are resolved against the server's working directory — set `cwd` in the
client config. `crates/app/tests/mcp_stdio.rs` drives the real binary over a pipe
(handshake, tool list, a simulated run read back through `replay_journal`, a
preflight refusal delivered as a tool error, and stdout purity while a tool
renders a framed screen).

## Rev 5 gap → code mapping

| Gap | Resolution in code |
|---|---|
| G1 | `plugin_host::negotiate` — engine rejects out-of-range SDK before any event; the negotiated version is pinned in the runtime manifest and on every event |
| G2 | `station_io::storage::{StoragePolicy, OsProbe, check_storage_evidence}` — `statvfs` free space, unknown probe fails closed, below threshold refuses the run *before* the journal exists |
| G3 | `runtime` — `SortAck` requires `authorize_sort(SortPermission)`; file delivery/receipts/clicks cannot reach it; single-use permission |
| G4 | `handler::checksum::ChecksumAlgo` — loader rejects any algorithm outside the reviewed set; new algorithms are engineering changes |
| G5 | `ui_profile::layout_for` — (priority desc, declaration order) tie-break, mandatory columns invariant, snapshot-tested per width |
| G6 | `domain::clock::{Timestamps, ClockObserver}` — mono authoritative, wall labeled, jumps flagged; `RunEvent` carries `ts_mono_ms`/`ts_wall`/`clock_jump` |
| G7 | Idempotency key = `(run_id, attempt_id, site, kind, payload digest)`; journal `dedupe()` + replay validate |
| G8 | Process rule, not code: shadow comparison on engineering-reserved stations only until G3 sign-off (documented in plan §7) |
| G9 | `station_io::storage::TraceSpool` — per-run cap, station quota, oldest-first eviction that never touches protected (unacked) runs; `EvictedOldest { run_id, bytes }` is journaled with the victim and the bytes lost |
| G10 | Process rule: X1 native evidence decoupled from the G1 offline gate (plan §6) |

### Cross-check items (Rev 4 review, §8)

| Item | Status in code |
|---|---|
| X1 native pipelines / probe wiring | **Closed for the R1 host:** `OsProbe` uses `statvfs` (unix) and returns `None` elsewhere, which fails closed; journals are durable by default (`--buffered` is the opt-out for sim/tests). Windows `GetDiskFreeSpaceExW` and the three build pipelines remain X1 release work. |
| X3 handler wire contract | **Gated, not faked:** `ContractStatus::Illustrative` is the default; `encode_live()` refuses until a profile is `Verified`. `encode()` (offline/replay) is unaffected. |
| X4 UI rendering | **Closed for the offline slice:** the `ui` crate renders the resolver's layout with snapshot tests; it is read-only and owns no terminal I/O or keybindings. |

## Deliberate non-goals in R1 (do not add here)

- Live serial/GPIB/instrument access (gated on C1/HIL approval).
- Limits, bins, calibration values — they come from the signed station profile (R0 input);
  nothing is hardcoded. Socket count is **not** assumed (8 vs 16 unresolved, cross-check D3).
- Python plugin process supervision, handler I/O, factory delivery (X2/X3 gates).
- TUI *interaction* (X4): `ui` renders, `app` will own the terminal event loop.
  No input handling, no abort rebind, no live control from the UI.

## Known deviations / follow-ups

- Identity response format (`label: value` lines) is an R1 assumption for the sim;
  the parity register must confirm against real CYG traces before C1.
- `ts_mono_ms` is process-start-relative (not boot-referenced); journal schema
  keeps wall clock labeled and non-authoritative (G6).
- `handler`/`ui.toml` tokens are illustrative; X3 (TDE/Automation wire contracts)
  and operator layout sign-off (X4) must replace them. `examples/handler.toml`
  says so explicitly via `contract_status = "illustrative"`.
- Trace budgets are env-tunable placeholders (`BPIC_TRACE_PER_RUN_BYTES`
  8 MiB, `BPIC_TRACE_STATION_QUOTA_BYTES` 64 MiB) until the signed station
  profile supplies real numbers; refusing a run is safe, inventing a factory
  figure is not.
- `FactoryAck → SortAck` is permission-gated but G0-blocked for production
  (route-approval answer open): no PROD sort path is wired.