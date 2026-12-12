# Audit đối chiếu wire contract CYG + ma trận transport (Serial / LAN-IP / ZMQ)

Phạm vi: (1) giao tiếp MCU/WIB của `bpic_sip_fct` có **đúng từng byte** so với code vendor CYG decompile không?
(2) vấn đề operator nêu: phần cứng **không chỉ tiếp cận qua Serial COM** — vendor còn đường **LAN/IP (TCP)** và **ZMQ**;
ta đã ghi nhận/thiết kế được chưa?
Phương pháp: đọc tĩnh bundle vendor (`extracted/2_CYG_SW_TestManager_BPIC_SIP_Amkor/`), đối chiếu từng contract
với code Rust; mọi kết luận kèm bằng chứng `file:line`. Không chạy binary vendor.

Audit trước: `BPIC_CYG_TestPlan_Execution_Audit.md` (ngay trong thư mục này),
`BPIC_Vendor_Audit_Calibration_Steps_UART.md`, `BPIC_UI_Vendor_Analysis_and_Optimal_Structure.md` (thư mục cha).

---

## 0. Bằng chứng — đọc gì

| Nguồn | Tệp | Vai trò trong audit |
|---|---|---|
| Driver MCU (bản chính) | `LuaDriver/Driver/instrument/MCU.lua` | wire contract: terminator, detect string, timeout, NOCHECK, parse, cache |
| Driver MCU (bản P1) | `LuaDriver/Driver/instrument/MCU_p1_delete.lua` | cross-check: cùng contract (L19/401/426–435/489/499) |
| Serial backend | `LuaDriver/Driver/console/ZmqSerialPort.lua` | trật tự trao đổi ClearBuffer→Write→WaitDetect→Read; IPC hook |
| TCP backend | `LuaDriver/Driver/console/ZmqTcpClient.lua` | transport LAN/IP: cùng API surface |
| ZMQ backend | `LuaDriver/Driver/console/ZmqClient.lua` | transport ZMQ REQ/PUB |
| Device factory | `LuaDriver/Driver/console/ZmqDevice.lua` | 3 transport trong 1 API: `tcp`/`serial`/`zmqclient` |
| Port map service | `LuaDriver/Driver/TesterConfig/zmqports.json` | UART_PORT 7000, UART2 7020, UART3 "" (spare), FIXTURE_CTRL 6490 |
| Addressing LAN | `LuaDriver/lua/utils/config_utils.lua` | `[name]_ADDRESS` + offset theo UUT (L11–33) |
| Topology station CYG | `LuaDriver/Driver/start_up.lua` L95–185 | mở serial cục bộ per-slot; `SendCmdWithAck tt_info` khi open |
| Plan chuẩn | `LuaDriver/Driver/Profile/X7987_BPIC/BPIC_P1_FCT_CYG_TP1V08__0923V1.csv` | 687 dòng; **0** lần xuất hiện `NOCHECK` |
| Vendor còn lại (Trantest) | `rea_trantest_analysis_report.md` L20/L44–50 (ngoài repo) | `PortBase` = TCP socket tới ip:port; `ISingleSerialPort` = serial |
| Code ta | `crates/cyg`, `crates/tt`, `crates/hal`, `crates/app/src/{uart_test,live,mcu}` | đối chiếu |

---

## 1. Wire contract của vendor (bằng chứng từng dòng)

### 1.1 Request: **LF** (`\n`), không phải CRLF

- `MCU.lua:20` — `local SendDetectString = "\n"` (chỉ LF).
- `MCU.lua:395–402` — `_MCU.SendReceive(cmd, …)` gửi `MCU_device.SendReceive(DeviceName, cmd .. SendDetectString, …)`
  ⇒ trên dây là **`tt_info\n`**.
- `MCU.lua:340–347` — `_MCU.WriteString` cũng nối `SendDetectString` (LF).
- `MCU.lua:411–418` — `_MCU.SendReceiveEx` gửi `cmd .. tt_cmd_EndString` (= CRLF) — **nhưng grep toàn bundle
  không có lời gọi nào** (`SendReceiveEx(` chỉ có định nghĩa). Dead code ⇒ contract sản xuất là LF.
- `MCU_p1_delete.lua:19/401` — bản P1 y hệt: `cmd .. SendDetectString` với `SendDetectString = "\n"`.
- Phân biệt: `tt_cmd_EndString = "\r\n"` (`MCU.lua:22`) là **end-string phía response** (detect string và mẫu
  parseResponse), không phải terminator của request.

### 1.2 Response: echo `cmd\r\n` + body + marker `_done\r\n`

- `MCU.lua:23` — `DetectString = "_done" .. tt_cmd_EndString` = **`_done\r\n`**; `SetDetectString(DetectString)`
  được gọi trước mỗi lần gửi (`SendCmd` L485, `SendCmdWithAck` L497).
- `MCU.lua:435–436` — `parseResponse` match `cmdEx .. "\r\n(.+)\r\nfixture_done"` hoặc `…\r\ncalibration_done`
  ⇒ firmware **echo lại cmd kèm CRLF**, rồi body, rồi marker.
- `MCU.lua:428–429` — `checkResponse` chỉ nhận `fixture_done` hoặc `calibration_done`; **`_done` trần ⇒ fail**.
  (vì `_done\r\n` là hậu tố của cả hai marker kia, WaitDetect của port vẫn fire; tầng phán quyết mới phân biệt.)
- Mẫu response `tt_info` xác minh (comment trong `MCU.lua` ~L637–648): `Fixture_Vendor:CYG`,
  `Fixture_Station:TD5-DFU`, `MCU_Version`, `PCB_VER:MCUCB-538-03-DEV`, `MCUCB_SN`, `WBTOP_SN`, `WBBOT_SN`,
  `Manufacture_Date`, `Last_Update_Debug`, `MCUCB_CNT`, `Fixture_CNT`.

### 1.3 Trật tự trao đổi: ClearBuffer → Write → WaitDetect → Read

- `ZmqSerialPort.lua:322–333` — `SendReceive`: `ClearBuffer` **trước khi write**, rồi `WriteBytes`,
  `WaitForString(timeout)`, `ReadString`. Đây chính là discipline "purge trước khi gửi" mà ta đã đưa lên trait
  (`hal::UartPort::purge_input`, commit `b96bec8`).
- `ZmqTcpClient.lua:100/152/174` và `ZmqClient.lua:65/198` — cùng API surface (ClearBuffer/WaitDetect/WriteString/
  SendReceive) trên TCP và ZMQ ⇒ semantics transport-agnostic.

### 1.4 Timeout

- `MCU.lua:490/498/500` — mặc định **5000 ms** (`(sequence and sequence.timeout) or 5000`).
- `MCU.lua` Reset dùng 2000 ms; `ReadFixtureSN` (L868+) gọi GetInfo với 1000 ms.
- Plan CSV: dòng `SELF_TEST` `TIMEOUT=5000` — khớp mặc định.

### 1.5 NOCHECK — fire-and-forget

- `MCU.lua:487–489/497–501` — `param2 == "NOCHECK"` ⇒ chỉ `WriteString`/`SendReceive` thô, **không đọc, không
  chờ detect**.
- CSV plan BPIC: **0** lần `NOCHECK` ⇒ không cần cho R1; ghi nhận để không bất ngờ khi gặp plan khác.

### 1.6 Parse + cache

- `MCU.lua:459+` — `parseData`: `key:value` → `_MCU.Info`; `key = value<unit>` → `_MCU.Data` (**kèm unit**).
- `MCU.lua:858–866` — `_MCU.ReadInfo`: gửi `tt_info` → `parseData` (đổ vào cache `_MCU.Info`).
- `MCU.lua:650+` — `_MCU.GetInfo(key)`: **đọc từ cache `_MCU.Info`**, không giao tiếp wire; sentinel
  `--FAIL--no value for key '…'`, `--ERROR--` (SOF), `--FAIL--`.

---

## 2. Đối chiếu: vendor vs `bpic_sip_fct`

| Khía cạnh | Vendor (bằng chứng) | Ta | Phán quyết |
|---|---|---|---|
| Terminator request | **LF** — `SendDetectString="\n"` @20, nối @402; `SendReceiveEx` (CRLF) @418 **0 lời gọi** | `DEFAULT_REQUEST_END = b"\r\n"` (`cyg/src/lib.rs:11`); doc cite nhầm `MCU_p1_delete.lua` | ❌ **F1 — MISMATCH** (đã sửa, xem §3) |
| — cùng stack | `poll.rs probe_link` gửi `format!("{cmd}\n")` (LF) — **internal inconsistency** với chính ta | `uart_test::exchange` + `LiveBackend` đi qua `encode_request` (CRLF) | ❌ F1 (sửa một chỗ, cả ba đường đều khớp) |
| — crate anh em | `tt/src/lib.rs:8` `DEFAULT_REQUEST_END = b"\n"` (LF) | cyg dùng CRLF | ❌ F1 — tt đã đúng, cyg sai |
| Detect/completion | `_done\r\n` @23; phán quyết chỉ nhận `fixture_done`/`calibration_done` @428–436 | `CompletionProfile = [_done, fixture_done, calibration_done]`; earliest-end + longest-wins tiebreak (`cyg/src/lib.rs` `find_completion`) | ✅ tương đương ở tầng framing; ⚠️ F2 nới lỏng ở tầng marker |
| Body extraction | `cmd\r\n(.+)\r\n<marker>` @435 | `Response::body()` = giữa CRLF đầu tiên và marker (strip CRLF trước marker) | ✅ khớp (giả định firmware echo cmd+CRLF — chính pattern vendor chứng minh) |
| Trật tự exchange | ClearBuffer→Write→WaitDetect→Read @322–333 | purge_input→write→read loop | ✅ khớp (commit `b96bec8`) |
| Timeout | mặc định 5000 ms @490 | probe 500 ms (`probe_timeout_ms`); live = `timeout_ms` trong recipe (SELF_TEST=5000 ✓), enforce trong backend (D10) | ✅ khớp |
| Baud/serial | `UART_SETTING="230400,n,8,1"` @25 | `WinUartPort` default 230400 8N1 DTR/RTS; config `baud` | ✅ khớp |
| NOCHECK | có @487/497 | không có | ⚠️ F3 — plan BPIC không dùng (0 lần) → defer |
| Parse body | `key:value` + `key = value<unit>` (kèm unit) @459+ | `parse_body`: line-based, `:`/`=` đầu tiên, drop echo, không có unit | ⚠️ F4 — unit defer (D-note cũ, R2) |
| GetInfo | đọc từ **cache** `_MCU.Info` @650+ | live path **exchange `tt_info` mỗi lần** GetInfo (house rule: no cache) | ⚠️ F5 — divergence có chủ ý |
| Identity fields | `MCUCB_SN`, `MCU_Version`, `FIXTURE_SN` (qua `tt_rcalval_fixture_sn` @868+) | `parse_fixture_identity` match `sn\|serial\|fixture_sn` + `fw\|firmware` — chỉ dùng cho **sim** (`sim/src/lib.rs:260`); live path lấy field theo key exact trong recipe | ✅ không phải live path; ghi nhận mapping |
| Transport | **serial + TCP + ZMQ, cùng API** (`ZmqDevice.lua:31–35`) | chỉ serial (WinUartPort, Windows-only); trait shape đã transport-agnostic | ❌ **F6 — GAP** (đã thiết kế + triển khai nền tảng, xem §4) |

---

## 3. Findings và cách xử lý

### F1 — Request terminator: CRLF (ta) vs LF (vendor) — **MISMATCH, đã sửa**

Bằng chứng (§1.1): mọi lời gọi sản xuất của vendor gửi `cmd\n`; biến thể CRLF (`SendReceiveEx`) không có lời
gọi nào. Doc-comment cũ của `crates/cyg` ghi "request terminated by CRLF" và cite `MCU_p1_delete.lua` — **cite
sai**: tệp đó @401 cũng gửi LF (`SendDetectString = "\n"` @19). CRLF trong bundle chỉ xuất hiện ở
`tt_cmd_EndString` (phía response) và dead code.

Xử lý: `DEFAULT_REQUEST_END` → `b"\n"`; sửa doc-comment; cập nhật 4 assertion test
(`cyg/src/lib.rs` `request_encoding_preserves_bytes`, `live.rs` ×2, `uart_test.rs` ×1). Sau sửa, cả ba đường
(codec, probe, poll) gửi LF — hết internal inconsistency.

**Lưu ý tái xác minh**: ghi chú "frame verified 2026-12-11" trong sample config không kèm capture artifacts
trong repo. Vendor production = LF ⇒ firmware chắc chắn nhận LF. Nếu probe CRLF từng thành công trên WIB thật
(không có artifact), firmware tolerance cả hai — LF vẫn an toàn. Việc xác minh lại trên bench nằm ở §5.

### F2 — Nới lỏng `_done` trần: **ghi nhận, không sửa**

Vendor: WaitDetect fire trên `_done\r\n` (hậu tố của `fixture_done\r\n`/`calibration_done\r\n`), nhưng
`checkResponse` **fail** nếu response chỉ có `_done` trần. Ta: `_done` trần là completion hợp lệ — nhưng
phán quyết pass/fail của ta nằm ở **body** (recipe LOW/HIGH), không nằm ở marker, nên về mặt semantics của recipe
tương đương vendor `selfcheck` (check nội dung reply). Nếu firmware bất thường (chỉ trả `_done` trần) ta sẽ
không fail như vendor — chủ đích nới lỏng để probe/ONLINE-detect robust hơn; siết lại được qua
`CompletionProfile` (vốn đã configurable per-profile). Ghi nhận; chưa đổi.

### F3 — NOCHECK: **defer**

Có trong vendor Lua (@487/497) nhưng **0 lần** xuất hiện trong CSV plan BPIC. Chưa cần cho R1; khi nào gặp
plan khác dùng NOCHECK thì thêm (fire-and-forget + không chờ marker). Ghi nhận.

### F4 — Unit capture (`key = value<unit>`): **defer (D-note cũ)**

`parseData` của vendor bắt cả unit vào `_MCU.Data`; `parse_body` của ta chỉ bắt key/value. Đây chính là
D-note "UNIT normalisation into measurement payload — deferred to R2" của audit test-plan. Không đổi ở đây.

### F5 — GetInfo cache: **divergence có chủ ý**

Vendor cache `_MCU.Info` sau `ReadInfo`, `GetInfo` phục vụ từ cache (không wire). Ta exchange `tt_info` mỗi
lần GetInfo (house rule: no cache across items trên live path — tránh dữ liệu stale giữa các item). Cái giá:
~85 ms/item thừa trên plan dài nhiều dòng GetInfo. Chủ đích giữ nguyên; nếu sau này cần tốc độ, cache **trong
một run** + invalidation là quyết định thiết kế riêng, không làm lén ở đây.

### F6 — Transport multiplicity (LAN/IP): **GAP — đã triển khai nền tảng**

Operator đúng: vendor không có "một cách giao tiếp duy nhất". Xem §4 đầy đủ. Nền tảng đã triển khai:
`hal::tcp::TcpLink` (cross-platform, std-only), `[[mcu]] transport = "serial" | "tcp"` + `address = "ip:port"`,
`open_fixture_port` branch theo transport. ZMQ client: **chưa** làm (không có dependency zmq; ZMQ của vendor là
service mesh nội bộ — ghi nhận, không mô phỏng).

---

## 4. Ma trận transport — vấn đề "LAN/IP" của operator

### 4.1 Bằng chứng vendor: một API, ba transport

- `ZmqDevice.lua:16–35` — `_Device:new(name, type, serverClient)` với `type ∈ {tcp, serial, zmqclient}` →
  `TcpClient:new()` / `Serial:new()` / `CZmqClient:new()`. `Open(addrOrCom)` @75 — ví dụ trong chính comment:
  `"127.0.0.1:7601"` (tcp), `"COM3"` (Windows serial), `"/dev/cu.usbserial-AQ00Q62C"` (mac serial).
  **Cùng một API design-level** (Open/Close/ClearBuffer/SetDetectString/WriteString/ReadString/WaitForString)
  cho cả ba — transport chỉ là backend.
- `ZmqTcpClient.lua:37–43` — `OpenTcpClient(name, "remoteip_Port")`; ClearBuffer @100, WaitDetect @152,
  WriteString @174 — semantics y hệt serial backend.
- `ZmqClient.lua:37–54` — ZMQ REQ+PUB: `OpenZmqClient(name, ReqAddr, PubAddr)` với comment
  "ReqIP: tcp://127.0.0.1:6666, PubIP: tcp://127.0.0.1:7777"; SendReceive @198.
- `ZmqSerialPort.lua` — ngoài serial cục bộ (`libSerial`) còn **IPC hook**: `CreateIPC(reply, publisher)`,
  `SetRepOpt(needReply, timeout)`, `SetPubOpt(needPub)`, `SetKeepAliveTime(ms)`, `GetAliveStatus`
  ⇒ port serial có thể được **publish lại qua ZMQ** (mô hình device-server: máy sở hữu port vật lý phục vụ
  cho LAN).
- `Driver/TesterConfig/zmqports.json` — service map: **`UART_PORT: 7000`**, `UART_PUB: 6800`,
  **`UART2_PORT: 7020`**, **`UART3_PORT: ""`** (spare), `FIXTURE_CTRL_PORT: 6490` + PUB 6470,
  `TEST_ENGINE_PORT: 6100`, `SEQUENCER_PORT: 6200`, `SM_PORT: 6480`, `DATALOGGER_PORT: 6400`,
  `ARM_PORT: 7970`, `PUB_CHANNEL: "101"` ⇒ **UART/fixture services exposure qua TCP/ZMQ endpoints** là chuyện
  thường của vendor.
- `lua/utils/config_utils.lua:11–33` — addressing LAN: `[name]_ADDRESS` (IP) với **octet cuối + uut**,
  `[name]_BASE_PORT + uut` ⇒ mỗi UUT một endpoint trên LAN.
- `start_up.lua:95–185` — station CYG mở **serial cục bộ** per-slot (`/dev/cu.usbserial-MLB<hub><slot>`),
  `mcu.Open(MCU_UART, CONFIG.MCU_SETTING)`, open xong `SendCmdWithAck({param1="tt_info"})` để assert.
  Vậy nên trong bundle có cả hai mô hình: engine mở serial trực tiếp **và** UART service qua ZMQ/TCP.
- **Trantest** (vendor còn lại): `rea_trantest_analysis_report.md` L20/L44–50 — `PortBase` = **TCP socket tới
  ip:port** (`CoreSocket Connect:ip:port`), `ISingleSerialPort` = serial. Một vendor dùng serial, vendor kia
  dùng TCP/IP **cho cùng loại lệnh hardware** — xác nhận độc lập rằng protocol text không phụ thuộc transport.

**Kết luận §4.1**: cùng một wire contract (§1) đi trên serial, TCP hoặc ZMQ. Transport là vấn đề của tầng
`hal`, không phải tầng codec — đúng như thiết kế trait `UartPort` (write/read/purge) của ta.

### 4.2 Hiện trạng `bpic_sip_fct` (trước audit này)

- `hal::UartPort` — shape đã transport-agnostic, nhưng implementation duy nhất là `WinUartPort`
  (`#[cfg(windows)]`, CreateFileW, one-owner).
- `mcu_devices.toml` — chỉ có `port = "COM3"` (serial).
- `open_fixture_port` — Windows-only, từ chối trên OS khác với thông báo "needs the live UART transport".
- MCU poll (`mcu/poll.rs`) — `#[cfg(windows)]`, opener inject, mở serial.

### 4.3 Thiết kế transport selection (đã triển khai)

- **Config**: `[[mcu]]` thêm `transport = "serial" | "tcp"` (default `"serial"` — config cũ vẫn chạy) và
  `address = "ip:port"` (bắt buộc khi `transport = "tcp"`). Unknown transport → **load từ chối** (danh sách
  supported trong message) — house rule "refuse unknown vocabulary, never guess".
- **`hal::tcp::TcpLink`** — cross-platform, std-only (`std::net::TcpStream`): connect_timeout, nodelay
  (frame text nhỏ, tránh Nagle), read timeout = poll slice → `WouldBlock/TimedOut` ⇒ `Ok(empty)` (vòng lặp
  poll của `uart_test::exchange` giữ nguyên), EOF ⇒ error "peer closed".
- **Purge semantics riêng từng transport** (house rule): serial = `DiscardInBuffer` (kernel drop); TCP =
  **drain non-blocking** — đọc-and-drop hết byte đã về nhưng chưa đọc (socket chuyển non-blocking tới khi
  quiet, rồi restore), vì TCP không có lệnh "discard kernel buffer". Byte còn trên dây (chưa tới) không
  recall được — cùng class race với serial purge; ghi nhận trong doc của `TcpLink::purge_input`.
- **`open_fixture_port`** branch theo transport: `serial` → WinUartPort (Windows) / từ chối OS khác kèm gợi ý
  `transport = "tcp"`; `tcp` → TcpLink (**mọi OS** — online-over-LAN không còn Windows-only).
- **MCU poll**: opener inject đổi từ `Fn(&UartConfig)` → `Fn(&McuEntry)` để branch transport; row hiển thị
  `link_ref()` (`COM3` hoặc `tcp://ip:port`).
- **Probe `uart-test` CLI**: giữ serial-only trong lần này (công cụ bench); ghi nhận defer — khi cần
  probe LAN fixture thì thêm `--transport/--address` tương tự.
- **ZMQ client**: **không** triển khai — không có dependency zmq trong workspace; ZMQ của vendor là service
  mesh nội bộ (TEST_ENGINE/SEQUENCER/DATALOGGER…), không phải cách PC nói chuyện với WIB. Nếu station sau này
  cần đi qua UART-service (UART_PORT 7000), đường TCP thẳng tới service đó đã đủ (`transport = "tcp"`), vì
  ZmqSerialPort IPC hook cuối cùng vẫn mang cùng byte stream.

---

## 5. Checklist tái xác minh trên hardware (cần Windows + WIB thật)

1. `bpic uart-test --port COM3` (probe gửi **LF** sau F1) — `tt_info` phải reply ≤ 500 ms chứa `_done`;
   capture lại bytes và lưu artifact vào repo (lần trước không có).
2. `bpic run --mode online --recipe examples/recipes/mcu_info_selftest.yaml` — SELF_TEST/MCU_SN/MCUFW_Ver
   pass; journal có `fixture_link` đúng.
3. Nếu station đi LAN: đặt `transport = "tcp"`, `address = "<ip-WIB>:7000"` (hoặc port mà device-server
   expose), chạy lại 1–2; quan sát purge/drain khi timeout rồi gửi lệnh tiếp (byte trễ không lọt sang
   exchange sau).
4. Đo lại latency `tt_info` qua TCP so với serial (~85 ms trên serial) — ghi vào journal notes.

---

## 6. Tổng kết

- Wire contract: **1 mismatch thật (F1 — terminator, đã sửa về LF theo evidence)**, 2 nới lỏng/divergence có
  chủ ý (F2, F5), 2 defer (F3 NOCHECK, F4 unit), phần còn lại **khớp** (framing markers, body extraction,
  purge-first, timeout, baud).
- Transport: operator đúng — vendor có **serial + TCP + ZMQ cùng một API** (`ZmqDevice.lua:31–35`), UART
  services expose qua TCP ports (`zmqports.json:20–28`), addressing LAN per-UUT (`config_utils.lua:11–33`),
  và vendor Trantest dùng TCP socket làm transport mặc định. Nền tảng đã có: `transport`/`address` trong
  config + `hal::tcp::TcpLink` + branch trong `open_fixture_port`; ZMQ mesh để đó (không mô phỏng).