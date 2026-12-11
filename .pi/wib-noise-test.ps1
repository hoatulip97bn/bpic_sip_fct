param(
    [string]$PortName = 'COM3',
    [int]$Rounds = 5
)

function Show-Raw {
    param([byte[]]$Bytes)
    if (-not $Bytes -or $Bytes.Length -eq 0) { return '(empty)' }
    $hex = ($Bytes | ForEach-Object { $_.ToString('x2') }) -join ' '
    $ascii = -join ($Bytes | ForEach-Object { if ($_ -ge 32 -and $_ -le 126) { [char]$_ } else { '.' } })
    return "hex[$hex] ascii[$ascii] ($($Bytes.Length) bytes)"
}

function Open-Port {
    param([int]$Baud)
    $p = New-Object System.IO.Ports.SerialPort $PortName, $Baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.Handshake = [System.IO.Ports.Handshake]::None
    $p.ReadTimeout = 1000
    $p.WriteTimeout = 1000
    $p.DtrEnable = $true
    $p.RtsEnable = $true
    $p.Open()
    $p.DiscardInBuffer()
    return $p
}

function Read-Window {
    param($Port, [int]$MaxMs)
    $buf = New-Object byte[] 4096
    $acc = New-Object System.Collections.Generic.List[byte]
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $MaxMs) {
        try {
            $n = $Port.Read($buf, 0, $buf.Length)
            if ($n -gt 0) { for ($i = 0; $i -lt $n; $i++) { $acc.Add($buf[$i]) } }
        }
        catch [System.TimeoutException] { }
        catch { break }
    }
    return ,$acc.ToArray()
}

Write-Host "=== A. Passive listen 3s x 6 baud (bat output dinh ky / noise) ==="
foreach ($baud in @(115200, 9600, 57600, 38400, 19200, 230400)) {
    try {
        $p = Open-Port $baud
        $resp = Read-Window $p 3000
        $p.Close()
        Write-Host ("  passive @{0}: {1}" -f $baud, (Show-Raw $resp))
    }
    catch { Write-Host "  passive @{0}: loi $($_.Exception.Message)" -f $baud }
}

function Test-Repeatability {
    param([string]$Cmd, [int]$Baud = 115200)
    Write-Host "`n=== B. Gui '$Cmd' x$Rounds lan @$Baud, so sanh phan hoi ==="
    $results = @()
    try { $p = Open-Port $Baud } catch { Write-Host "  khong mo duoc: $($_.Exception.Message)"; return }
    for ($i = 1; $i -le $Rounds; $i++) {
        $p.DiscardInBuffer()
        try { $p.Write($Cmd + "`r`n"); $p.BaseStream.Flush() } catch { Write-Host "  write loi"; break }
        Start-Sleep -Milliseconds 50
        $resp = Read-Window $p 1200
        $results += ,@($resp)
        Write-Host ("  lan {0}: {1}" -f $i, (Show-Raw $resp))
    }
    $p.Close()
    # Classify: identical non-empty responses => baud mismatch garbage; different => noise
    $nonEmpty = @($results | Where-Object { $_.Count -gt 0 })
    if ($nonEmpty.Count -eq 0) {
        Write-Host '  => TAT CA IM LANG (khong co gi de danh gia)'
        return
    }
    $same = $true
    $first = $nonEmpty[0]
    foreach ($r in $nonEmpty) {
        if ($r.Count -ne $first.Count) { $same = $false; break }
        for ($j = 0; $j -lt $first.Count; $j++) { if ($first[$j] -ne $r[$j]) { $same = $false; break } }
        if (-not $same) { break }
    }
    if ($same) {
        Write-Host "  => PHAN HOI LAP LAI GIAO NHAU 100% -> nghi ngoa SAI BAUD (garbage on dinh). Can tim dung baud."
    } else {
        Write-Host '  => PHAN HOI NGAU NHIEN KHAC NHAU -> nghi ngoa NOISE / DAY TX-RX FLOATING / CHUA CHUNG GND.'
    }
    # ASCII check on any response
    foreach ($r in $nonEmpty) {
        $printable = 0
        foreach ($b in $r) { if ($b -ge 32 -and $b -le 126) { $printable++ } }
        if ($printable -gt ($r.Count * 0.8)) {
            Write-Host '  => CO PHAN HOI GIONG ASCII - co the la phan hoi that!'
        }
    }
}

Test-Repeatability -Cmd 'FIXTURE_SN'
Test-Repeatability -Cmd '*IDN?'

Write-Host "`n=== xong ==="