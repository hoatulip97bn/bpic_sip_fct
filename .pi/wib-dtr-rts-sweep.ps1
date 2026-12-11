param(
    [string]$PortName = 'COM3',
    [int]$Baud = 230400,
    [int]$TimeoutMs = 2000
)

# Quet toan bo to hop DTR/RTS voi lenh 'tt_info' (duong SendCmd chinh, terminator LF).
# Muc dich loai kha nang fixture dam transeiver/UART bang chan handshaking.
# Chi gui lenh doc tt_info - an toan tuyet doi.

$combos = @(
    @{ Dtr = $false; Rts = $false; Name = 'DTR=0 RTS=0' },
    @{ Dtr = $false; Rts = $true;  Name = 'DTR=0 RTS=1' },
    @{ Dtr = $true;  Rts = $false; Name = 'DTR=1 RTS=0' },
    @{ Dtr = $true;  Rts = $true;  Name = 'DTR=1 RTS=1' }
)

try {
    $p = New-Object System.IO.Ports.SerialPort $PortName, $Baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.Handshake = [System.IO.Ports.Handshake]::None
    $p.ReadTimeout = $TimeoutMs
    $p.WriteTimeout = $TimeoutMs
    $p.Open()
    Write-Host ("[open] {0} @ {1} baud thuc te = {2}" -f $PortName, $Baud, $p.BaudRate)
}
catch {
    Write-Host "LOI mo port: $($_.Exception.Message)"
    exit 1
}

$buf = New-Object byte[] 4096
$any = $false

foreach ($c in $combos) {
    $p.DtrEnable = $c.Dtr
    $p.RtsEnable = $c.Rts
    Start-Sleep -Milliseconds 100
    $p.DiscardInBuffer()
    Write-Host ("`n--- {0}: gui 'tt_info' + LF ---" -f $c.Name)
    try { $p.Write("tt_info`n"); $p.BaseStream.Flush() } catch { Write-Host "  write loi"; break }

    $acc = New-Object System.Collections.Generic.List[byte]
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $TimeoutMs) {
        try {
            $n = $p.Read($buf, 0, $buf.Length)
            if ($n -gt 0) { for ($i = 0; $i -lt $n; $i++) { $acc.Add($buf[$i]) } }
        }
        catch [System.TimeoutException] { }
        catch { break }
    }
    if ($acc.Count -eq 0) {
        Write-Host '  -> IM LANG'
    } else {
        $any = $true
        $hex = ($acc | ForEach-Object { $_.ToString('x2') }) -join ' '
        $ascii = -join ($acc | ForEach-Object { if ($_ -ge 32 -and $_ -le 126) { [char]$_ } else { '.' } })
        Write-Host ("  -> CO PHAN HOI: hex[{0}] ascii[{1}]" -f $hex, $ascii)
    }
}

$p.Close()
Write-Host "`n=== ket luan ==="
if ($any) { Write-Host 'Co phan hoi o mot to hop DTR/RTS - dung to hop do cho cac buoc sau!' }
else { Write-Host 'Tat to hop DTR/RTS deu im lang -> handshaking khong phai nguyen nhan.' }