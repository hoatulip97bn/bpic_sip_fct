# Audit đối chiếu cơ chế thực thi test plan của CYG — gap và cách sửa

Phạm vi: bản `bpic_sip_fct/` có **thực thi test plan đúng và hoàn toàn theo cách CYG chạy** không?
Phương pháp: đọc tĩnh toàn bộ sequencer thật của vendor (Python 2, đọc để lấy *hành vi*, không port),
CSV plan chuẩn, Lua driver thật; đối chiếu từng contract với code Rust; vá mọi gap tìm được.
Mọi kết luận kèm bằng chứng `file:line`. Không chạy binary vendor.

Các audit trước: `BPIC_Vendor_Audit_Calibration_Steps_UART.md`, `BPIC_UI_Vendor_Analysis_and_Optimal_Structure.md`
(cùng thư mục cha, ngoài repo).

---

## 0. Bằng chứng — đọc gì, và cạm bẫy

| Nguồn | Tệp | Ghi chú |
|---|---|---|
| Parse CSV → item | `extracted/2_CYG_SW_TestManager_BPIC_SIP_Amkor/python-sequencer/x527/sequencer/sequence.py` (475 dòng) | `TestItem.__init__` — lowercase FUNCTION, đọc LOW/HIGH/TIMEOUT/FAIL_COUNT/SKIP/VISIBLE/ERRORCODE/SBINCODE |
| Vòng thực thi | `x527/sequencer/sequencer.py` (843 dòng) | skip → `debugfunc` (L270/281, `SKIP_ITEM=2` L32), `failItemsSummary` (L413–420), `fail_count`/`fail_limit` (L498/584/611–614) |
| RPC dispatch | `x527/sequencer/pluginserver.py`, `x527/sequencer/fctplugin.py` | `debugfunc` L32; context truyền theo từng item (L278) |
| Lái thiết bị thật | `LuaDriver/Driver/instrument/MCU.lua` | `_MCU.selfcheck` L511 (gửi `tt_selfcheck_pwr-vol_1`; reply rỗng/chứa "error" → 0, ngược lại → 1), `_MCU.GetInfo` L652 |
| Plan chuẩn | `BPIC_P1_FCT_CYG_TP1V08__0923V1.csv` (687 dòng, 16 group) | nhóm `Fixture_info`: SELF_TEST, MCU_SN, MCUFW_Ver, … |

**Cạm bẫy đã né:** `x527/engine/testengine.py` là **dummy** (vỏ rỗng) — semantics thật nằm ở
`sequencer/sequence.py` + `sequencer/sequencer.py` + `pluginserver.py` + Lua driver. Audit này đọc
bốn nguồn đó, không đọc testengine.

---

## 1. Contract thực thi của CYG (cái ứng dụng phải tái hiện)

| # | Contract | Hành vi vendor | Bằng chứng |
|---|---|---|---|
| C1 | Row = item, thứ tự = thứ tự CSV | `group` chỉ là metadata; **không bao giờ sắp xếp lại** thứ tự thực thi | `sequence.py` parse tuần tự |
| C2 | Placeholder | `[[VAR]]` = biến runtime; `{{LITERAL}}` = literal; `<<VAR>>` — nếu nằm trong FUNCTION ⇒ phía plugin/Lua (`call_engine=False`) | `sequence.py::TestItem` |
| C3 | Lowercase FUNCTION | tên hàm so khớp case-insensitive trước dispatch | `sequence.py::TestItem.__init__` |
| C4 | Skip được **ghi nhận**, không âm thầm bỏ | item SKIP → chạy `function='debugfunc'`, `PARAM1='Skipped'`, `SKIP_ITEM=2` | `sequencer.py` L32, L270, L281 |
| C5 | Phán quyết limits | `LOW==HIGH` ⇒ **match chuỗi** (danh sách cho phép ngăn cách bằng `\|\|`); `LOW!=HIGH` ⇒ **between số, inclusive cả hai đầu**; `SKIP_LIMIT_CHECK` ⇒ bỏ qua phán quyết | `sequence.py` + cột CSV |
| C6 | Pass thiết bị **trước** phán quyết limits | giá trị được capture khi thiết bị pass, rồi mới xét limits | `sequencer.py` L405–420 |
| C7 | Timeout | mặc định `3000ms`; chỉ hàm có tên đúng `delay` mới auto-derive `max(2×param1, 500)` (`fixture.delay` KHÔNG — vendor so tên đầy đủ) | `sequence.py` `DEFAULT_TIMEOUT`, `AUTO_TIMEOUT_FUNCS` |
| C8 | Fail summary | `errorcode,low,high,value` mỗi item fail, join bằng `;` — **chỉ item đo fail**, không phải refusal | `sequencer.py` L413–420 |
| C9 | FAIL_COUNT | là **trọng số fail** tích luỹ so với `fail_limit` của sequence (≥ limit ⇒ dừng), không phải retry từng item | `sequencer.py` L498, L584, L611–614 |
| C10 | Context RPC theo item | `unit, timeout, total_pass, subtestname=tid, subsubtestname, low_limit, high_limit, visible, failItemsSummary` | `sequencer.py` L278 |
| C11 | `_MCU.selfcheck` | gửi `tt_selfcheck_pwr-vol_1`; reply rỗng hoặc chứa "error" ⇒ `0`, ngược lại ⇒ `1` | `MCU.lua` L511 |
| C12 | `_MCU.GetInfo` | chỉ nhận field đã định (`MCUCB_SN`, `MCU_Version`, …); field lạ ⇒ error | `MCU.lua` L652 |

---

## 2. Audit — gap tìm được và trạng thái

Ký hiệu: ✅ đã vá (kèm commit) · ⏳ hoãn có chủ đích (§3).

| Gap | Mức | Trạng thái | Vá ở đâu |
|---|---|---|---|
| G1 — IR không có `op: measure`; không thực thi được họ `Fixture_info` của CYG (chỉ capture/validate) | HIGH | ✅ | `054716b` — `RawStep::Measure`/`IrStep::Measure` trong `flow`, `PlanStep::measure` + `StepBackend::measure` trong `step.rs` |
| G2 — recipe không mang limits/timeout/sbin/errorcode/visible/description/group của plan row | HIGH | ✅ | `054716b` — đủ 13 cột plan row, giữ nguyên **string** như authored (journal trích plan, không trích bản reformat) |
| G3 — không resolve `[[VAR]]`, không track biến đã init | HIGH | ✅ | `054716b` — `CYG_DEFAULT_VARS` (9 biến vendor seed); dùng `[[x]]` trước khi init ⇒ **refuse lúc compile** (gương KeyError lúc load của vendor); `resolve_param()` trong executor, không resolve ⇒ Refused, không đoán |
| G4 — limits một chiều (chỉ LOW hoặc chỉ HIGH) lọt qua | MED | ✅ | `054716b` — compile-time refuse: "limits need both LOW and HIGH, or neither" |
| G5 — cận range không phải số | MED | ✅ | `054716b` — refuse lúc compile |
| G6 — không có `run_if` (KEY/VAL filter của plan) | MED | ✅ | `054716b` — filter không đạt ⇒ `StepSkipped` ("filter not met: …") + ghi Pass, **không dispatch** |
| G7 — skip không được journal (vendor ghi skip, C4) | MED | ✅ | `054716b` — `StepSkipped` cho run_if; `skipped:` trong recipe ⇒ `StepOutcome::Skip` |
| G8 — fail summary thiếu `errorcode,low,high,value` (C8) | MED | ✅ | `054716b` — `FlowResult::fail_items` + `summary()` join `;`; **refusal không bao giờ vào fail_items** |
| G9 — lint không kiểm tra từ vựng function của measure | MED | ✅ | `054716b` + `d83dbce` — `R1_FUNCTIONS`, so case-insensitive (C3); function lạ ⇒ lint refuse, backend refuse (`StepOutcome::Refused`, journaled) |
| G10 — `R1_RULES` tồn tại nhưng **không gì kiểm tra** (comment nói dối) | MED | ✅ | `2d6363d` — `flow::lint` nhận `known_rules`; `rule_ref` lạ ⇒ diag; `tools::lint` + TUI truyền `R1_RULES` |
| G11 — SIM backend không nói được từ vựng measure ⇒ template không chạy nổi end-to-end | HIGH | ✅ | `d83dbce` — `SimBackend::measure` dispatch (lowercase, C3): `MCU.selfcheck` (C11), `MCU.GetInfo` (C12), `fixture.delay`; sim script `tt_selfcheck_pwr-vol_1`, `MCUCB_SN`, `MCU_Version`; unscripted ⇒ Refused |
| G12 — run **chỉ có measure** luôn ra verdict `incomplete` dù mọi step pass | HIGH | ✅ | `d83dbce` — `result::summarise`: run không có event `verdict` (chỉ validate phát sinh) suy verdict **từ các step**: finished + mọi step chạy đã pass ⇒ Pass (đúng C8/C9 của vendor); có `not_run` (operator stop) ⇒ không bao giờ Pass |
| G13 — `capabilities()` MCP thiếu scenario `uncalibrated` (bất đồng với `scenario_from`) | LOW | ✅ | `d83dbce` |
| G14 — chưa có template tối giản chỉ kiểm tra MCU info + SELF_TEST | — | ✅ | `d83dbce` — `examples/recipes/mcu_info_selftest.yaml` (§4) |

---

## 3. Gap còn lại — hoãn có chủ đích, đã ghi

> **Đã đóng sau audit (không còn hoãn).** D1 + D10: `6c6dc7d` dựng
> `LiveBackend` — `measure` dispatch qua UART thật (`purge_input` → write →
> chờ completion marker), enforce `timeout_ms` qua `hal` (timeout là
> **bằng chứng**, không phải crash: `error_raised` + Refused kèm số byte đã
> thấy), **cùng hình journal** với SIM (parity test ghim 15 event của
> template shipped); `b282d66` nối `bpic run --mode online` vào
> `durable::write_run` (Windows; fixture link đọc từ `mcu_devices.toml` —
> entry `[[mcu]]` đầu tiên; mọi refusal — mode lạ, thiếu config, sai nền tảng,
> step-through — rơi xuống **trước khi tạo bất kỳ file nào**). D2 vẫn mở — và
> đã xác nhận lại: **không có Lua implementation** của `version.VendorId` /
> `fixture.getSlotID` trong bundle vendor, nên không có nguồn sự thật để
> script (refuse đúng chuẩn).

| # | Hole | Vì sao hoãn |
|---|---|---|
| D2 | `version.VendorId`, `fixture.getSlotID` — chỉ xuất hiện trong CSV, **không có Lua implementation** trong bundle | Nguồn sự thật chưa xác định ⇒ không script, không đoán (refuse đúng chuẩn) |
| D3 | Từ vựng đầy đủ của TP1V08 (`MCU.SendCmd`, `bpicSip.*`, `SFC.*`, `Global.calculate…`) | R2; lint refuse thẳng thắn từng function cho đến khi backend script nó |
| D4 | `FAIL_COUNT` trọng số / `fail_limit` (C9) | Executor hiện dừng ở failure đầu tiên (ngữ nghĩa `fail_limit=1`); trọng số per-item để R2 |
| D5 | Group-run mode (vòng lặp group của `sequencer.py`) | Recipe chạy top-down; `group` là metadata trong journal |
| D6 | Cột `UNIT` chưa mang vào measurement payload (`last_unit=None` ở TUI) | CSV không nhất quán (`mOhm`/`mohm`); cần chuẩn hoá trước khi mang vào payload — để R2 |
| D7 | `VISIBLE` đã journal nhưng TUI chưa lọc hiển thị theo | Presentation-only; để R2 |
| D8 | `APPLEPASS`/`COF`/`PDCA` — metadata báo cáo của vendor | Không model; non-goal đã ghi trong README |
| D9 | Cú pháp tham số `{{LITERAL}}`/`<<VAR>>` | Capture spell thành `capture:`; mapping ghi trong comment `flow` |

---

## 4. Template `mcu_info_selftest.yaml` — MCU info + SELF_TEST tối giản

Ba step, gương lại từng dòng `Fixture_info` của plan vendor mới nhất
(`BPIC_P1_FCT_CYG_TP1V08__0923V1.csv`) — limits, timeout, error code theo đúng vendor:

| TID | FUNCTION | PARAM1 | LOW/HIGH | TIMEOUT | ERRORCODE/SBIN |
|---|---|---|---|---|---|
| `SELF_TEST` | `MCU.selfcheck` | — | 1/1 | 5000 | 101/101 |
| `MCU_SN` | `MCU.GetInfo` | `MCUCB_SN` | — | default | 104/104 |
| `MCUFW_Ver` | `MCU.GetInfo` | `MCU_Version` | — | default | 106/106 |

```sh
cargo run -p bpic -- lint examples/recipes/mcu_info_selftest.yaml   # ok: 0 diagnostics
cargo run -p bpic -- run --recipe examples/recipes/mcu_info_selftest.yaml --mode sim
#   steps: 3 passed, 0 failed, 0 refused, 0 not run, 0 skipped
#   result: pass
```

UART log từng bước (rút từ journal) cho thấy đủ vòng trao đổi C11/C12:

```
step 0:SELF_TEST command_tx TX MCU.selfcheck
step 0:SELF_TEST command_rx RX SELFTEST-PASS
step 0:SELF_TEST measurement MCU.selfcheck = 1
step 1:MCU_SN     command_rx RX SN:SIM-MCU-0001
step 1:MCU_SN     measurement MCU.GetInfo = SIM-MCU-0001
```

Test `the_shipped_template_runs_end_to_end_on_the_sim_backend` (`crates/app/src/step.rs`)
**compiles và chạy chính tệp shipped** — template không thể drift khỏi những gì backend làm.

---

## 5. Kiểm chứng

- `cargo test --workspace` — **199 passed, 0 failed** (thêm: 7 flow tests cho measure semantics,
  5 step tests cho `ScriptedMeasure`, 3 sim tests cho wire commands, 2 result tests cho verdict
  measure-only, 1 flow test cho rule_ref lint, 1 step test chạy template shipped).
- `cargo clippy --workspace --all-targets` — **0 warnings**.
- CLI: cả 3 recipe `examples/` lint sạch; `run --mode sim` trên template ⇒ `result: pass`,
  journal 18 events, uart log đủ tx/rx/measurement/step_end theo thứ tự operator.
- Chuỗi commit: `054716b` (flow+step semantics) → `d83dbce` (SIM vocabulary + template + verdict)
  → `2d6363d` (rule_ref lint). Mỗi commit tự compile độc lập (bisectable).
