# bpic — BPIC Unified Rust Station (R1 offline slice + Rev 5 gap resolutions)

Implements the first engineering increment of `BPIC_Rust_Station_Amkor_Rev5.md` §6:
**read-only identity → parse → event journal → offline replay/diff**, plus the
code-level resolutions of review gaps G1–G10 (Rev 5 change log).
No live I/O exists in this slice beyond `uart-test` — a narrow, allow-listed
Windows engineering probe (read-only commands only; hard deny-list enforced
in code) — and the console's **MCU Links** pane, which watches the station's
fixture link — on this station the WIB on COM3; the many TIBs sit behind the
WIB and are not PC ports. `run` defaults to
`--mode sim`; `--mode online` runs the same recipe against the fixture link
declared in `mcu_devices.toml` — a serial COM link needs Windows, a LAN/IP
link (`transport = "tcp"`) works on any platform (the fixture's wire
contract is transport-agnostic; audit F6). The console itself stays SIM
until live runs are wired into its worker (the MCU poll sweep owns each port
during a sweep). Production modes beyond these are deliberately unwired (the
CLI rejects them). The console is the only front end: there is no separate
GUI.

## Layout (plan §2 boundaries)

| Crate | Owns | Must not own |
|---|---|---|
| `domain` | Event envelope (`schema_version` 1, `sdk_version`, dual-clock fields), identities, verdict vocabulary + `SortPermission`, idempotency keys, payload digests, `ClockObserver` (G6) | Device I/O |
| `flow` | Recipe YAML → typed IR compiler + lint; `deny_unknown_fields`, rejects unsupported steps | Device commands |
| `runtime` | Station lifecycle state machine with explicit transition table (`Hold`/`Abort`/`Quarantine` branches); **permission-gated `SortAck`** (G3) | UI, vendor limits |
| `hal` | Capability traits (`UartPort`, `IdentitySource`); byte-exact transport contract; **Windows raw-Win32 `WinUartPort` (`cfg(windows)`, zero dependencies: CreateFile/Read/Write + DCB/COMMTIMEOUTS, poll-style reads, one owner per handle)** and **`tcp::TcpLink` (LAN/IP socket, any platform, std-only; its own non-blocking-drain purge semantics — audit F6)** | Verdicts |
| `cyg` | CYG frame codec: LF-terminated requests (the vendor contract — `SendDetectString = "\n"`, audit F1), configurable completion markers (`_done`, `fixture_done`, `calibration_done` — P1 evidence, cross-check D5), incremental reader with overflow reset | Verdicts, MES |
| `tt` | TT frame codec: LF requests, `fixture_done`, prefix/value extraction | Verdicts |
| `sim` | Deterministic scripted fixture with fault scenarios: ok / missing-suffix / wrong-fixture / partial-frame | Live devices |
| `station_io` | Append-only JSONL journal (**durable by default: open+flush+`sync_all` per append (X1); buffered only for sim/replay/tests**), replay with schema validation, idempotency dedupe; **`StoragePolicy` free-disk fail-closed check (G2) with the real `OsProbe` (`statvfs`) recording which probe answered, `TraceSpool` per-run cap + station quota with protected-outbox eviction (G9), and `RuntimeManifest` write/read with schema version + bundle digests (G1/G7)** | Plugin code, terminal I/O |
| `handler` | Editable handler profile codec (G4): pure encode/decode, reviewed checksum set only (`none`/`sum8`/`xor8`/`crc8_ccitt`/`crc16_ccitt`), ambiguous intent tokens rejected; **status tokens (ACK/NACK) are matched as whole first tokens — never as a substring of a field value — a profile that demands a checksum is refused when that token is missing or empty, and a status token colliding with an intent token is refused at load**; **`ContractStatus` + `encode_live()` refuse to transmit an illustrative contract (X3)** | Ports, sockets, sort authority |
| `plugin_host` | SDK↔engine version negotiation and envelope schema gating (G1): reject out-of-range workers before any production event | Process management (X2) |
| `ui_profile` | Layout-safe profile resolution (G5): deterministic column layout — mandatory fields always visible, priority-desc then declaration-order tie-break; presentation-only | Rendering, widgets, Abort rebind |
| `ui` | **X4:** Ratatui rendering of the resolver's output — read-only view model, snapshot-tested at fixed sizes, minimal safety screen, DUT-ID masking, every condition also carries text (colour is never the only signal) | Terminal I/O, event loop, keybindings, business rules |
| `app` | `bpic` CLI: `doctor`, `lint`, `run --mode sim`, `replay`, `diff`, `ui-layout`, `ui-preview`, `handler-check`, `uart-log`, `result`, `mcp`, `users` (station accounts for the console's engineer gate), `uart-test` (Windows-only live probe: read-only allow-list + hard deny-list, reuses the `cyg` codec, no recipe/journal/verdict); and `durable` — the preflight → manifest → journaled-append path shared by the CLI, the tests and the MCP tools. Also owns `step` (the recipe step executor), `uart_log` (per-step human-readable log), `result` (what a run amounted to), the interactive station console (`tui`), and `mcu` — the MCU liveness probe and its `mcu_devices.toml` config (the former standalone `bpic-gui` window was removed; its probe and config live here) | Second sequence engine |
| `mcp` | **Model Context Protocol over stdio** (JSON-RPC 2.0 framing, the serve loop, the shape of a tool description): hands every call to the `ToolProvider` the application supplies | Station logic, journals, verdicts, any domain type |

Also: `schemas/event.schema.json` (SDK contract: `sdk_version`, dual-clock fields,
`trace_evicted`, `storage_refused`, and the step-identity kinds `step_begin` /
`step_end` / `step_skipped`), `examples/recipes/fixture_identity.yaml`,
`examples/recipes/fixture_with_calibration.yaml`,
`examples/recipes/mcu_info_selftest.yaml` (MCU info + SELF_TEST — the CYG
`measure` item family, mirroring the vendor's `Fixture_info` plan rows),
`examples/ui.toml`, `examples/handler.toml` (`contract_status = "illustrative"` —
X3 sign-off required before live encode), and `crates/app/tests/golden_replay.rs`
(offline goldens, including the durable run path).

## Build / test

**The console is the front door.** Running `bpic` with no arguments opens the
interactive station console (crossterm + ratatui): eight sim sites, live
streamed events, per-site UART/result panes. The subcommands (`run`, `replay`,
`mcp`, …) are the backend surface — the same session and event rules, headless.

```sh
cargo run -p bpic                                   # opens the console
cargo run -p bpic -- tui --scenario wrong-fixture  # console, fault scenario
cargo run -p bpic -- tui --replay /tmp/j.jsonl     # console, read-only journal
cargo run -p bpic -- tui --recipe my.yaml          # console, explicit recipe
```

In the console — **vim keymap**: `r` run the recipe on all sites (SIM,
streamed live) · `s` cycle scenario · `x` reset the board · `A` abort an
in-flight run (cooperative, observed at step boundaries so the journal never
records a half step — and its journal is still written) · `/` filter sites
(display only, never machine state; `Esc` clears) · `1`–`6` jump to a pane
(Dashboard, Events, UART, Result, Recipe, **MCU Links**) · `m` MCU links ·
`h`/`l` pane left/right · `j`/`k` down/up · `d`/`u` half-page · `gg`/`G`
top/bottom · `f` follow · `Enter` site detail (when the detail pane is folded
away on a narrow terminal, < 100 cols) · `M` station-mode picker · `L`
sign in/out · `F2` station health · `F3`
engineering trace (the raw event journal — the audit view; needs an
engineer sign-in, see below) · `F4` station
settings (edit `mcu_devices.toml` in place — engineer only, see below) ·
`v` visual mode
(`j`/`k` extend the selection, `y` yanks the selected lines to the system
clipboard) · `?`/`F1` help · `Esc` closes help / overlay / leaves visual mode
— never quits; only `q` (or Ctrl+C) quits, and while a run is in flight the
first press only arms the quit (the journal is written when the run finishes).
Arrow keys work side by side with everything: `↑`/`↓` = `j`/`k`, `←`/`→` =
`h`/`l`.

**Sign-in and modes**: the header badge always shows the station mode
(`SIM` in this build) and `M` opens the mode picker — every mode, with what
it would need; modes this build cannot serve are refused with the reason,
never silently switched to. (Live runs exist through the CLI — `run --mode
online`, Windows; the console keeps serving SIM until live runs are wired
into its worker.) `L` signs in against `<data-dir>/users.toml`.
Accounts are made deliberately, from the CLI:

```sh
cargo run -p bpic -- users add --name eng1 --role engineer   # hidden prompt
cargo run -p bpic -- users add --name eng2 --role operator --password-stdin
cargo run -p bpic -- users list        # names + roles, never secrets
cargo run -p bpic -- users remove --name eng1
```

The engineering trace (`F3`) and the station settings (`F4`) need a verified
engineer; everything an
operator needs day to day (run, reset, scenario, filter, panes, MCU monitor,
health) stays open — the operator console is minimal by being sufficient, not
by being locked. The signed-in identity shows in the header
(`user:eng1(ENG)`, or `user:—` when nobody is). Passwords are stored only as
salted SHA-256 hashes (file chmod 600 on unix), and a sign-in deliberately
never survives a restart — a privileged session that outlived a reboot would
be an unattended engineer seat. The settings screen (`F4`) is the console's
config surface: every `[device]` and `[[mcu]]` field editable in place,
links added (`a`) and removed (`x`), and `s` writes the file only after the
whole draft validates — a refused save writes nothing and says why inside
the overlay. Closing a dirty draft needs two `Esc` presses (the first
announces the discard), the same contract as the two-press quit.

**MCU Links pane**: one row per link the PC owns — on this station
that is the WIB on COM3 (the many TIBs sit behind the WIB and are not PC
ports) — `ONLINE` / `OFFLINE` / `LINK ERROR`, last-online age, and the
evidence line — probed with the same
`_done` contract the firmware and the Trantest/CYG drivers use (the probe
lives in `app::mcu`; the former standalone `bpic-gui` window was removed, so
there is exactly one definition of what ONLINE means). The device list comes
from `mcu_devices.toml` (next to the exe, else cwd; a sample is written on
first run) and editing it hot-reloads the pane. Live probing runs on
the Windows station PC; elsewhere the rows are honestly labelled `NOT
PROBED`. The header carries a compact `mcu <online>/<total>` count at all
times.

**Mouse works too**: click the pane tabs, click a site row to select it, wheel
scrolls (moves selection on the dashboard). On Windows the exe is a
GUI-subsystem binary — double-clicking it allocates a console and opens the
station console directly, no cmd flash; fatal errors surface as a message box
plus `%TEMP%\bpic_tui.log` instead of a silent panic.
Finished runs write `bpic-tui-<run_id>.jsonl`, which `replay`/`result`/
`uart-log` read back unchanged.

```sh
cargo test --workspace          # 255 tests, no network, no I/O outside tempdir + loopback
cargo run -p bpic -- doctor --profile cyg --read-only
cargo run -p bpic -- lint examples/recipes/fixture_identity.yaml
cargo run -p bpic -- lint examples/recipes/mcu_info_selftest.yaml
cargo run -p bpic -- run --mode sim --scenario ok \
    --recipe examples/recipes/mcu_info_selftest.yaml --journal /tmp/mcu.jsonl
BPIC_EXPECTED_FIXTURE_SN=SIM-FIX-0001 \
  cargo run -p bpic -- run --mode sim --scenario ok \
    --recipe examples/recipes/fixture_identity.yaml --journal /tmp/j.jsonl
cargo run -p bpic -- run --mode online \
    --recipe examples/recipes/mcu_info_selftest.yaml  # serial: Windows; LAN/IP (transport = "tcp"): any platform; link from mcu_devices.toml
cargo run -p bpic -- replay /tmp/j.jsonl
cargo run -p bpic -- diff /tmp/j.jsonl /tmp/j2.jsonl
cargo run -p bpic -- ui-layout examples/ui.toml --width 80
cargo run -p bpic -- ui-preview examples/ui.toml --replay /tmp/j.jsonl --width 100 --height 14
cargo run -p bpic -- handler-check examples/handler.toml
cargo run -p bpic -- uart-log /tmp/j.jsonl           # per-step log, stdout only
cargo run -p bpic -- result /tmp/j.jsonl             # verdict + per-step counts
printf 'q\n' | cargo run -p bpic -- run --step ...   # single-step debug (sim)
cargo run -p bpic -- mcp               # serve MCP over stdio (see below)
cargo run -p bpic -- uart-test --port COM3          # live read-only probe (Windows)
cargo run -p bpic -- uart-test --port COM3 --json   # machine-readable probe output
```

### MCU Links (`mcu_devices.toml`)

The console's MCU Links pane (`m`, or `6`) lists every configured MCU with a
state word: **ONLINE** (the port opened and answered `_done`), **OFFLINE**
(silent within the timeout), **LINK ERROR** (the port itself could not be
used: busy, missing, I/O error), **NOT PROBED** (no serial access on this
host — the rows are labelled honestly rather than guessed). Each row also
shows the probe evidence (bytes/ms or the failure reason) and how long ago
the MCU was last online.

The device list lives in **`mcu_devices.toml`** next to the exe (a sample is
auto-created on first run; pass a different path as the first argument). One
`[[mcu]]` entry = one link the PC owns. The station wiring is
software → PC → COM3 → **one WIB → many TIBs**: the WIB is the PC's one
link, and the TIBs behind it are not PC serial ports, so they get no
entries:

```toml
[device]
name = "BPIC WIB station"
poll_interval_ms = 1000   # full sweep cadence
probe_timeout_ms = 500    # per-MCU wait for '_done'
tib_count = 4             # declared TIBs behind the WIB; 0 = not declared

[[mcu]]
label = "WIB"
port  = "COM3"
baud  = 230400            # default; probe_cmd = "tt_info" is the default
```

**Transport** — each entry declares how its link is reached:
`transport = "serial"` (default; a COM port, Windows backend) or
`transport = "tcp"` with `address = "ip:port"` (a LAN/IP endpoint — for a
fixture behind a device server, or any station without a COM cable). The
wire bytes are identical either way (the vendor runs one device API over
tcp/serial/zmq — `ZmqDevice.lua`; audit F6), and an unknown transport is
refused at load, never guessed. A `tcp` entry has no `port`/`baud`:

```toml
[[mcu]]
label = "WIB-LAN"
transport = "tcp"
address = "192.168.1.10:7000"   # only if this station actually has one
```

Saving an edit hot-reloads the pane within ~2 s — no restart. The settings
screen (`F4`, engineer) edits this same file in place, so there is one
definition of the truth and no parallel store. `tib_count` is a *declared*
station fact: the health overlay (`F2`) shows it as declared — "4 declared
behind the WIB — per-TIB state not probed" — and the console never probes
per-TIB state (reaching an individual TIB through the WIB stays unscripted
until verified frames exist). Each sweep
opens every link fresh (`CreateFile` per probe for serial, a fresh TCP
connection for `tcp` entries — either way no stale-response hazard),
sends `<probe_cmd>\n` (CYG contract: `tt_*` commands are LF-terminated) and
watches for the `_done` marker — the same detect string the firmware and the
Trantest/CYG drivers use. Presence is **not** read from `tt_brddetect`: per
firmware analysis `board_detect=0/1` answers "DUT seated?", not board
inventory. On this station the only PC-owned link is the WIB on COM3, and
the link that answers is the one that is online; the TIBs behind the WIB
cannot be probed from the PC until the WIB's fan-out protocol is verified
(the vendor bundle carries none — it wired one USB serial per slot), so no
per-TIB rows are invented. The probe is read-only by construction — it only
ever sends the configured probe command and holds no write path.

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
4. **Steps (`app::step`)** — the recipe runs *after* its own start is on disk, so
   a run that is refused, stopped at the debug gate, or dies half way through
   leaves a journal saying so. Every step is bracketed by `step_begin`/`step_end`
   carrying the step's own name and positional index; a step disabled with
   `skip: true` keeps its index and gets a `step_skipped` with a reason — a step
   is never silent. An unknown capability or rule is `refused`, never passed.
5. **Result (`app::result`)** — derived from the events actually recorded:
   `pass` / `fail` / `refused` / `incomplete`, per-outcome step counts, the first
   step that did not pass and why, and the final state. An empty or truncated
   journal is `incomplete`, never a pass, and a run that did not pass exits `1`.
6. **UART log (`app::uart_log`)** — a human-readable, one-line-per-event log
   written next to the journal (default `<journal>.uart.log`), labelled with the
   step each event belongs to. It is a *view*: rendered from the same events,
   mirrored only after the append, and flushed per line, so it cannot claim a
   step the journal does not contain and a crash still leaves the steps reached.
   Raw replies have CR/LF escaped — one line means one event.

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

Thirteen tools, and the split is the safety property:

| Tool | Writes? | What it does |
|---|---|---|
| `station_doctor`, `station_capabilities`, `event_schema` | no | Mode, capabilities, schema versions, exit-code contract |
| `lint_recipe`, `handler_check` | no | Recipe and handler-profile validation (G4, X3 status is *reported*, never inferred) |
| `ui_layout`, `ui_preview`, `replay_journal`, `diff_journals` | no | Deterministic layout, headless frame, journal read-back, first divergence |
| `uart_log`, `result_summary` | no | The per-step log derived from a journal, and what the run amounted to (verdict, counts, first failure) |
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

## Where things live

One data directory holds an install's files, so logs never scatter over
whatever folder the console happened to be launched from:

```
<data-dir>/logs/bpic-journal.jsonl          run journals (bpic run)
<data-dir>/logs/bpic-journal.jsonl.uart.log   UART evidence for the run
<data-dir>/logs/bpic-journal.jsonl.manifest.json  pinned runtime manifest
<data-dir>/logs/bpic-tui-<run_id>.jsonl     console run journals
<data-dir>/recipes/                         user test plans (searched by the
                                            console before the bundled ones)
<data-dir>/mcu_devices.toml                 MCU link config (hot-reloaded)
<data-dir>/users.toml                       station accounts (salted hashes,
                                            chmod 600 on unix)
<data-dir>/session.toml                     last console session: mode, pane,
                                            last recipe
```

The console comes back ready to test: `session.toml` restores the last mode,
pane and recipe (an explicit `--recipe` always wins). A missing or broken
session file is never fatal — the console starts on defaults and says so in
the status line. Sign-in, the site filter and run history are deliberately
not persisted: a stale filter silently hiding rows after a reboot is a trap,
and the journals under `logs/` are the record of every run.

Resolution order: `--data-dir DIR` (global flag — before or after the
subcommand) > `$BPIC_DATA_DIR` > platform default (`%LOCALAPPDATA%\bpic` on
Windows, `$XDG_DATA_HOME/bpic` or `~/.local/share/bpic` elsewhere).

An existing `mcu_devices.toml` next to the exe or in the working directory is
still honoured until it is moved into the data directory. An explicit
`--journal PATH` is never rerouted and its parent directory is never created
(S1: the operator, not the engine, mounts the journal volume — a run on an
unmounted volume fails loudly instead of writing to the root filesystem).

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

## Release builds (`build-release.sh`)

```sh
./build-release.sh                     # linux + windows-x86_64 + macos (x86_64, arm64)
./build-release.sh --targets x86_64-pc-windows-gnu   # note: informational only
SKIP_MACOS=1 ./build-release.sh        # host + windows only
```

Each run writes `dist/bpic-<version>-<platform>/` (binary + the example recipes,
profiles and `event.schema.json`), packs it, and appends a line to
`dist/SHA256SUMS.txt`. A package is only useful with its recipe next to it:
`bpic run` needs one, and an operator should not have to go looking.

Toolchains, and what each one is honest about:

| Target | Toolchain | Verified how |
|---|---|---|
| `x86_64-unknown-linux-gnu` | host `cc` | built and run here |
| `x86_64-pc-windows-gnu` | `gcc-mingw-w64-x86-64` | built, then **run end-to-end under Wine**: `doctor`, a full sim run (journal + manifest + UART log on disk), `result`, `replay`, `handler-check`, the MCP handshake, and the exit-3 preflight refusal |
| `x86_64-apple-darwin`, `aarch64-apple-darwin` | `zig` + `cargo-zigbuild` | built; **not run** — there is no macOS here |

Two caveats that belong in the release note rather than buried here:

- **The macOS binaries are not code-signed or notarized**, and they are linked
  against zig's macOS libc stubs rather than Apple's SDK (`xcrun` is absent on
  the build host; the linker says so, loudly). They run, but Gatekeeper will
  refuse them until the operator clears the quarantine attribute:
  `xattr -d com.apple.quarantine ./bpic`. Signing and notarization need an Apple
  Developer ID and belong to the release pipeline, not to this script.
- **The Windows binary is a mingw build**, so it needs no runtime beyond
  `msvcrt.dll`/`kernel32.dll` that Windows already has, but it is not an MSVC
  build; the native MSVC pipeline is separate X1 release work.

`bpic` has no runtime dependency on the build machine: it is one static-ish
binary plus the recipes. `cargo test` cannot be run for a cross target here —
the tests execute the binary, so they run on the host, and the Windows path is
covered by the Wine check above rather than by pretending a cross-test passed.

## Deliberate non-goals in R1 (do not add here)

- Live serial/GPIB/instrument access (gated on C1/HIL approval).
- Limits, bins, calibration values — they come from the signed station profile (R0 input);
  nothing is hardcoded. Socket count is **not** assumed (8 vs 16 unresolved, cross-check D3).
- Python plugin process supervision, handler I/O, factory delivery (X2/X3 gates).
- TUI *interaction* (X4): the `ui` crate is a pure renderer — it takes a view +
  profile and draws; it has no input handling and no live control. The `app`
  crate owns the terminal event loop and the console keymap, but every control
  it exposes (run, abort `A`, filter `/`) acts on the **simulated** station
  only: abort is a SIM-run disposition written to the journal, never a hardware
  interlock, and live serial/GPIB/instrument control stays gated on C1/HIL
  approval.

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
- **The free-space probe is wired for unix (`statvfs`) and Windows
  (`GetDiskFreeSpaceExW`)**, both reporting the *caller-available* figure so a
  quota is a refusal rather than a rumour. Any other platform reports `None` and
  preflight fails closed: an unknown amount of free disk is never read as "enough".
- `FactoryAck → SortAck` is permission-gated but G0-blocked for production
  (route-approval answer open): no PROD sort path is wired.
- **Calibration is recipe-driven, not station-driven.** `calibration.required`
  reads the fixture's own calibration evidence and refuses when there is no dated
  factor set (`examples/recipes/fixture_with_calibration.yaml`); the station does
  not yet *write* factors, and no calibration write path is compiled in. Whether a
  recipe must require it is decided by the recipe, and `run_started` records
  `calibration_required` so a run that needed it is distinguishable from one that
  never looked.
- **Step editing does not exist.** `skip: true` disables a step without removing
  it, and the skip is journaled; there is no in-run edit, no insert/delete, and no
  recipe editor. Adding one is gated on a signed recipe first: the manifest pins
  the recipe's `sha256`, so editing a step must break the run's evidence rather
  than quietly change what ran.
- **Step-through debug is sim-only.** `--step` pauses at each step boundary and
  accepts only an explicit continue or stop; anything else is refused rather than
  injected. It is deliberately *not* exposed over MCP — a paused run needs a human
  on a terminal, and the server has none.
- **Bin/soft-bin codes, retest flags, barcode linkage and MES upload shape** are
  not modelled. The result summary is deliberately minimal rather than a guess at
  a customer's bin scheme.