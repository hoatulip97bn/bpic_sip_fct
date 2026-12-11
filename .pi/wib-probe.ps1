param(
    [string]$PortName = 'COM3',
    [int[]]$BaudRates = @(115200, 9600, 230400, 250000, 57600, 38400, 19200),
    [int]$TimeoutMs = 2000,
    [switch]$NoLines
)

function Format-Raw {
    param([byte[]]$Bytes)
    if ($null -eq $Bytes -or $Bytes.Length -eq 0) { return '(empty)' }
    $sb = New-Object System.Text.StringBuilder
    foreach ($b in $Bytes) {
        if ($b -eq 13)      { [void]$sb.Append('\r') }
        elseif ($b -eq 10)  { [void]$sb.Append('\n') }
        elseif ($b -ge 32 -and $b -le 126) { [void]$sb.Append([char]$b) }
        else { [void]$sb.AppendFormat('\x{0:x2}', $b) }
    }
    return $sb.ToString()
}

function Open-Port {
    param([int]$Baud)
    $p = New-Object System.IO.Ports.SerialPort $PortName, $Baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.Handshake = [System.IO.Ports.Handshake]::None
    $p.ReadTimeout = $TimeoutMs
    $p.WriteTimeout = $TimeoutMs
    $p.DtrEnable = $true
    $p.RtsEnable = $true
    $p.Open()
    $p.DiscardInBuffer()
    return $p
}

function Read-Until {
    param($Port, [string]$Marker = '_done', [int]$MaxMs = 3000)
    $buf = New-Object byte[] 4096
    $acc = New-Object System.Collections.Generic.List[byte]
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $MaxMs) {
        try {
            $n = $Port.Read($buf, 0, $buf.Length)
            if ($n -gt 0) {
                for ($i = 0; $i -lt $n; $i++) { $acc.Add($buf[$i]) }
                $text = [System.Text.Encoding]::ASCII.GetString($acc.ToArray())
                if ($text.Contains($Marker)) { break }
            }
        }
        catch [System.TimeoutException] { }
        catch [System.InvalidOperationException] { break }
        catch [System.IO.IOException] { break }
    }
    return $acc.ToArray()
}

Write-Host "=== WIB probe v2 tren $PortName (DTR+RTS bat, 8N1) ==="

# 0) Passive: board co the in boot message khi DTR/RTS duoc cap.
foreach ($baud in @(115200, 9600)) {
    try {
        $p = Open-Port $baud
        Write-Host "`n[passive @$baud] 2s..."
        $resp = Read-Until $p '_done' 2000
        $p.Close()
        if ($resp.Length -gt 0) { Write-Host "  nhan duoc: $(Format-Raw $resp)" }
        else { Write-Host '  (im lang)' }
    }
    catch { Write-Host "  loi: $($_.Exception.Message)" }
}

# 1) Active: CRLF (CYG) va LF (TT), them probe rong.
$commands = @(
    @{ Text = '*IDN?';     End = "`r`n" },
    @{ Text = 'FIXTURE_SN'; End = "`r`n" },
    @{ Text = 'CHIP_ID';   End = "`r`n" },
    @{ Text = 'HELP';      End = "`r`n" },
    @{ Text = '';          End = "`r`n" },
    @{ Text = 'FIXTURE_SN'; End = "`n" },
    @{ Text = '*IDN?';     End = "`n" }
)

foreach ($baud in $BaudRates) {
    Write-Host "`n=== baud $baud ==="
    try { $p = Open-Port $baud }
    catch { Write-Host "  khong mo duoc: $($_.Exception.Message)"; continue }
    $alive = $false
    foreach ($c in $commands) {
        $p.DiscardInBuffer()
        $label = ("'{0}'{1}" -f $c.Text, $(if ($c.End -eq "`r`n") { '+CRLF' } else { '+LF' }))
        try { $p.Write($c.Text + $c.End); $p.BaseStream.Flush() }
        catch { Write-Host "  write loi: $($_.Exception.Message)"; break }
        $resp = Read-Until $p '_done' $TimeoutMs
        if ($resp.Length -gt 0) {
            $alive = $true
            Write-Host "  CMD $label -> $(Format-Raw $resp)"
        }
        else {
            Write-Host "  CMD $label -> (im lang ${TimeoutMs}ms)"
        }
    }
    $p.Close()
    if ($alive) { Write-Host "`n  ==> $baud CO PHAN HOI."; break }
}

Write-Host "`n=== xong ==="