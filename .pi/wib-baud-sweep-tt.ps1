param(
    [string]$PortName = 'COM3',
    [int]$TimeoutMs = 2000
)

# Quet baud rate voi LENH DUNG 'tt_info' (nguon: TestManager_BPIC_SIP MCU.lua).
# Ly do: fixture co UpdateBaud/tt_baudrate_pc_sel_ -> baud co the khac 230400 mac dinh.
# Lan truot day 7 baud dung lenh sai (CHIP_ID) nen khac gi toan.
# Chi gui lenh doc - an toan.

$bauds = @(230400, 115200, 460800, 921600, 57600, 38400, 19200, 9600, 128000)
$cmd = "tt_info`n"

Write-Host "=== Baud sweep voi 'tt_info' + LF, timeout ${TimeoutMs}ms/baud ==="

foreach ($baud in $bauds) {
    try {
        $p = New-Object System.IO.Ports.SerialPort $PortName, $baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
        $p.Handshake = [System.IO.Ports.Handshake]::None
        $p.ReadTimeout = $TimeoutMs
        $p.WriteTimeout = $TimeoutMs
        $p.DtrEnable = $true
        $p.RtsEnable = $true
        $p.Open()
    }
    catch {
        Write-Host ("[{0,7}] LOI mo port: {1}" -f $baud, $_.Exception.Message)
        continue
    }

    $p.DiscardInBuffer()
    Write-Host ("[{0,7}] gui 'tt_info' + LF ..." -f $baud) -NoNewline
    try { $p.Write($cmd); $p.BaseStream.Flush() } catch { Write-Host " write loi"; $p.Close(); continue }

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
    $p.Close()

    if ($acc.Count -eq 0) {
        Write-Host " im lang"
    } else {
        $hex = ($acc | ForEach-Object { $_.ToString('x2') }) -join ' '
        $ascii = -join ($acc | ForEach-Object { if ($_ -ge 32 -and $_ -le 126) { [char]$_ } else { '.' } })
        Write-Host (" CO GI! hex[{0}]" -f $hex)
        Write-Host ("           ascii[{0}]{1}" -f $ascii, $(if ($done) { '  <== CO _done!' } else { '' }))
    }
}

Write-Host "`n=== xong ==="