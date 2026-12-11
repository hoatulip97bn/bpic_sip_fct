param(
    [string]$PortName = 'COM3',
    [int]$Baud = 230400,
    [int]$Rounds = 3
)

function Show-Raw {
    param([byte[]]$Bytes)
    if (-not $Bytes -or $Bytes.Length -eq 0) { return '(empty)' }
    $hex = ($Bytes | ForEach-Object { $_.ToString('x2') }) -join ' '
    $ascii = -join ($Bytes | ForEach-Object { if ($_ -ge 32 -and $_ -le 126) { [char]$_ } else { '.' } })
    return "hex[$hex] ascii[$ascii] ($($Bytes.Length) bytes)"
}

function Open-Port {
    param([int]$B)
    $p = New-Object System.IO.Ports.SerialPort $PortName, $B, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.Handshake = [System.IO.Ports.Handshake]::None
    $p.ReadTimeout = 1000
    $p.WriteTimeout = 1000
    $p.DtrEnable = $true
    $p.RtsEnable = $true
    $p.Open()
    Write-Host ("  [open] BaudRate yeu cau={0} -> thuc te={1}" -f $B, $p.BaudRate)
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

function Show-Parsed {
    param([byte[]]$Resp)
    $text = [System.Text.Encoding]::ASCII.GetString($Resp)
    $p = $text.IndexOf("`n")
    if ($p -lt 0) { return }
    $body = $text.Substring($p + 1)
    foreach ($line in ($body -split "`r`n|`n")) {
        if ($line -match '^([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.+)$') {
            Write-Host ("    parsed {0} = {1}" -f $Matches[1], $Matches[2].Trim())
        }
    }
}

function Probe-Baud {
    param([int]$B, [switch]$Passive)
    Write-Host "`n=== baud $B ==="
    try { $p = Open-Port $B } catch { Write-Host "  khong mo duoc: $($_.Exception.Message)"; return $false }
    $alive = $false

    if ($Passive) {
        Write-Host '  [passive] 5s...'
        $r = Read-Window $p 5000
        if ($r.Length -gt 0) { Write-Host ("  passive -> " + (Show-Raw $r)); $alive = $true }
        else { Write-Host '  passive -> (im lang)' }
    }

    foreach ($cmd in @('FIXTURE_SN', 'CHIP_ID', '*IDN?', 'HELP')) {
        for ($i = 1; $i -le $Rounds; $i++) {
            $p.DiscardInBuffer()
            try { $p.Write($cmd + "`r`n"); $p.BaseStream.Flush() }
            catch { Write-Host "  write loi: $($_.Exception.Message)"; $p.Close(); return $false }
            Start-Sleep -Milliseconds 50
            $resp = Read-Window $p 2000
            if ($resp.Length -gt 0) {
                $alive = $true
                Write-Host ("  [{0} lan{1}] {2} -> {3}" -f $cmd, $i, '', (Show-Raw $resp))
                Show-Parsed $resp
                if ([System.Text.Encoding]::ASCII.GetString($resp).Contains('_done')) {
                    Write-Host '  ==> NOI DUNG `_done` - DAY LA PHAN HOI CYG THAT!'
                }
            } else {
                Write-Host ("  [{0} lan{1}] -> (im lang)" -f $cmd, $i)
            }
        }
    }
    $p.Close()
    return $alive
}

$hit = Probe-Baud -B $Baud -Passive
if (-not $hit) {
    Write-Host "`n(baud $Baud im lang - kiem tra lai 115200 de so sanh)"
    $null = Probe-Baud -B 115200
}
Write-Host "`n=== xong ==="