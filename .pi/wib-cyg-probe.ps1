param(
    [string]$PortName = 'COM3',
    [int]$Baud = 230400,
    [int]$TimeoutMs = 3000
)

# Probe theo dung contract CYG (MCU.lua / ZmqSerialPort.lua):
#   230400 8N1, lenh ket thuc \r\n, response ket thuc marker '_done'
#   ( '_done' la substring cua 'fixture_done'/'calibration_done' nen chi can check 1 marker )
#   timeout 3s. CHI GUI LENH DOC - khong gui lenh ghi/nguồn (VBAT_RESET_PMU_*, ...).

# Chi lenh DOC/truy van an toàn - tuyet doi khong gui lenh ghi/nguồn
# (VBAT_RESET_PMU_ON/OFF, AMUX wr, relay set, ...). Bo sung theo user request:
# thu nhieu command candidate khac nhau.
$ReadCommands = @(
    'CHIP_ID', 'FIXTURE_SN', 'MCUCB_CNT',
    'AMUX_RD_GPIO20_H', 'AMUX_RD_GPIO20_L',
    'VERSION', 'FW_VERSION', 'MCU_ID', 'SN',
    'STATUS', 'PING', '*IDN?', 'HELP', 'ID', 'VER'
)

function Show-Raw {
    param([byte[]]$Bytes)
    if (-not $Bytes -or $Bytes.Length -eq 0) { return '(empty)' }
    $hex = ($Bytes | ForEach-Object { $_.ToString('x2') }) -join ' '
    $ascii = -join ($Bytes | ForEach-Object { if ($_ -ge 32 -and $_ -le 126) { [char]$_ } else { '.' } })
    return "hex[$hex]`n           ascii[$ascii] ($($Bytes.Length) bytes)"
}

# Parse body giong cyg::parse_fixture_identity: body = giua CRLF dau tien va marker,
# cac dong 'label: value' duoc trich xuat.
function Show-Parsed {
    param([byte[]]$Resp)
    $text = [System.Text.Encoding]::ASCII.GetString($Resp)
    $p = $text.IndexOf("`n")
    if ($p -lt 0) { return }
    $body = $text.Substring($p + 1)
    $idx = $body.IndexOf('_done')
    if ($idx -ge 0) { $body = $body.Substring(0, $idx) }
    $body = $body.TrimEnd("`r", "`n")
    if ($body.Length -gt 0) { Write-Host "    body: [$body]" }
    foreach ($line in ($body -split "`r`n|`n")) {
        if ($line -match '^([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.+)$') {
            Write-Host ("    parsed {0} = {1}" -f $Matches[1], $Matches[2].Trim())
        }
    }
}

Write-Host "=== CYG probe: $PortName @ $Baud 8N1, marker '_done', timeout ${TimeoutMs}ms ==="
Write-Host "=== Chi lenh DOC: $($ReadCommands -join ', ') ==="

try {
    $p = New-Object System.IO.Ports.SerialPort $PortName, $Baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.Handshake = [System.IO.Ports.Handshake]::None
    $p.ReadTimeout = $TimeoutMs
    $p.WriteTimeout = $TimeoutMs
    $p.DtrEnable = $true
    $p.RtsEnable = $true
    $p.Open()
    Write-Host ("  [open] baud thuc te = {0}" -f $p.BaudRate)
}
catch {
    Write-Host "  LOI mo port: $($_.Exception.Message)"
    exit 1
}

$p.DiscardInBuffer()
$anyDone = $false

# Passive 5s truoc: bat output dinh ky/cham cua WIB (boot log, heartbeat...)
Write-Host "`n--- Passive 5s (bat output dinh ky) ---"
$pbuf = New-Object byte[] 4096
$pacc = New-Object System.Collections.Generic.List[byte]
$psw = [System.Diagnostics.Stopwatch]::StartNew()
while ($psw.ElapsedMilliseconds -lt 5000) {
    try {
        $n = $p.Read($pbuf, 0, $pbuf.Length)
        if ($n -gt 0) { for ($i = 0; $i -lt $n; $i++) { $pacc.Add($pbuf[$i]) } }
    }
    catch [System.TimeoutException] { }
    catch { break }
}
if ($pacc.Count -gt 0) {
    Write-Host ("  passive -> " + (Show-Raw $pacc.ToArray()))
    Show-Parsed $pacc.ToArray()
} else {
    Write-Host '  passive -> (im lang)'
}

foreach ($cmd in $ReadCommands) {
    $p.DiscardInBuffer()
    Write-Host "`n--- GUI: $cmd + CRLF ---"
    try { $p.Write($cmd + "`r`n"); $p.BaseStream.Flush() }
    catch { Write-Host "  write loi: $($_.Exception.Message)"; break }

    $buf = New-Object byte[] 4096
    $acc = New-Object System.Collections.Generic.List[byte]
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $done = $false
    while (-not $done -and $sw.ElapsedMilliseconds -lt $TimeoutMs) {
        try {
            $n = $p.Read($buf, 0, $buf.Length)
            if ($n -gt 0) {
                for ($i = 0; $i -lt $n; $i++) { $acc.Add($buf[$i]) }
                $text = [System.Text.Encoding]::ASCII.GetString($acc.ToArray())
                if ($text.Contains('_done')) { $done = $true }
            }
        }
        catch [System.TimeoutException] { }
        catch { break }
    }

    if ($acc.Count -eq 0) {
        Write-Host "  -> IM LANG sau ${TimeoutMs}ms (khong co byte)"
    } else {
        Write-Host ("  -> " + (Show-Raw $acc.ToArray()))
        Show-Parsed $acc.ToArray()
        if ($done) {
            $anyDone = $true
            Write-Host "  ==> NHAN DUOC marker '_done' - DAY LA PHAN HOI CYG THAT!"
        } else {
            Write-Host "  (co byte nhung khong co marker '_done' trong ${TimeoutMs}ms)"
        }
    }
}

$p.Close()
Write-Host "`n=== ket luan ==="
if ($anyDone) {
    Write-Host 'WIB/TIB (MCU) DA PHAN HOI DUNG CONTRACT CYG.'
} else {
    Write-Host 'Chua co phan hoi hop le. Kiem tra cap do dien: RS-232 (+/-12V, dao cuc)'
    Write-Host 'vs TTL UART (0-3.3V) cua cable FTDI - xem huong dan diem kin.'
}