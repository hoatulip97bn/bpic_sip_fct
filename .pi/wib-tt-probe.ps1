param(
    [string]$PortName = 'COM3',
    [int]$Baud = 230400,
    [int]$TimeoutMs = 3000
)

# Probe theo DUNG nguon that (LuaDriver/Driver/instrument/MCU.lua + CmdList.lua):
#  - Vocabulary that: tt_* (KHONG PHAI CHIP_ID/FIXTURE_SN/HELP - chung khong ton tai trong FW)
#  - Terminator chinh (SendCmd->SendReceive): '\n'  (SendDetectString, dong 15)
#  - Duong SendReceiveEx (get_adc_value): '\r\n'
#  - Response: '<cmd>\r\n<body label:value>\r\nfixture_done\r\n' hoac 'calibration_done\r\n'
#  - DetectString = '_done\r\n'
# CHI GUI LENH DOC - cam tuyet doi: tt_rst, tt_w*, tt_*pwr*, tt_fixture_in/out/up/down, tt_mcu_cnt_add.

$Tests = @(
    @{ Cmd = 'tt_info';                     Term = "`n"     },
    @{ Cmd = 'tt_info';                     Term = "`r`n"   },
    @{ Cmd = 'tt_brddetect';                Term = "`n"     },
    @{ Cmd = 'tt_rcalval_fixture_sn';       Term = "`n"     },
    @{ Cmd = 'tt_rfixture_station';         Term = "`n"     },
    @{ Cmd = 'tt_rcalwib_wib_top_sn';       Term = "`n"     },
    @{ Cmd = 'tt_rcalwib_wib_bot_sn';       Term = "`n"     },
    @{ Cmd = 'tt_read_calibration_values';  Term = "`n"     },
    @{ Cmd = 'get_adc_value';               Term = "`r`n"   }
)

function Show-Raw {
    param([byte[]]$Bytes)
    if (-not $Bytes -or $Bytes.Length -eq 0) { return '(empty)' }
    $hex = ($Bytes | ForEach-Object { $_.ToString('x2') }) -join ' '
    $ascii = -join ($Bytes | ForEach-Object { if ($_ -ge 32 -and $_ -le 126) { [char]$_ } else { '.' } })
    return "hex[$hex]`n           ascii[$ascii] ($($Bytes.Length) bytes)"
}

# Parse giong MCU.lua parseData: cap 'key:value' trong body
function Show-Parsed {
    param([byte[]]$Resp)
    $text = [System.Text.Encoding]::ASCII.GetString($Resp)
    $idx = $text.IndexOf('_done')
    $body = $text
    if ($idx -ge 0) { $body = $text.Substring(0, $idx) }
    # bo phan echo dau (den CRLF/LF dau tien)
    $nl = $body.IndexOf("`n")
    if ($nl -ge 0) { $body = $body.Substring($nl + 1) }
    foreach ($m in [regex]::Matches($body, '(?<k>[\w\-]+)\s*:\s*(?<v>[\w\-\.]*)')) {
        Write-Host ("    {0} = {1}" -f $m.Groups['k'].Value, $m.Groups['v'].Value)
    }
}

Write-Host "=== CYG tt-probe: $PortName @ $Baud 8N1, marker '_done', timeout ${TimeoutMs}ms ==="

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
$buf = New-Object byte[] 8192

foreach ($t in $Tests) {
    $termName = if ($t.Term -eq "`n") { 'LF' } else { 'CRLF' }
    $p.DiscardInBuffer()
    Write-Host ("`n--- GUI: '{0}' + {1} ---" -f $t.Cmd, $termName)
    try { $p.Write($t.Cmd + $t.Term); $p.BaseStream.Flush() }
    catch { Write-Host "  write loi: $($_.Exception.Message)"; break }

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
        Write-Host "  -> IM LANG sau ${TimeoutMs}ms"
    } else {
        Write-Host ("  -> " + (Show-Raw $acc.ToArray()))
        Show-Parsed $acc.ToArray()
        if ($done) {
            $anyDone = $true
            Write-Host '  ==> NHAN DUOC `_done` - WIB (MCU) DA PHAN HOI!'
        } else {
            Write-Host "  (co byte, khong thay '_done' trong ${TimeoutMs}ms)"
        }
    }
}

$p.Close()
Write-Host "`n=== ket luan ==="
if ($anyDone) {
    Write-Host 'THANH CONG: WIB phan hoi dung contract CYG (tt_* commands).'
    Write-Host 'Buoc sau: dung command nay lam mau cho bridge UART cua bpic.'
} else {
    Write-Host 'Van im lang. Neu LED WIB van nhay khi gui: chieu PC->WIB ok,'
    Write-Host 'van de o chieu tra ve (day WIB TX -> cable RX) hoac baud response.'
}