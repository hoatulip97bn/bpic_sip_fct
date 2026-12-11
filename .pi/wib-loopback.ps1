param(
    [string]$PortName = 'COM3',
    [int]$Baud = 230400,
    [int]$Rounds = 3
)

# Loopback test: NGAN chan TX va RX tren dau cap FTDI (DB9: chan 2-3, day rot: noi TX-RX),
# roi chay script nay. Co echo = cap OK, van lang = cap loi. Chay $Rounds vong.
$passCount = 0

for ($round = 1; $round -le $Rounds; $round++) {
    Write-Host "`n=== Vong $round/$Rounds - Loopback test $PortName @$Baud ==="
    Write-Host "NGAY: dap chan TX <-> RX tren dau cap FTDI (DB9: chan 2 <-> 3) TRONG 10 GIAY TOI!"
    for ($i = 10; $i -ge 1; $i--) { Write-Host "  ... $i"; Start-Sleep -Seconds 1 }

    $p = New-Object System.IO.Ports.SerialPort $PortName, $Baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.Handshake = [System.IO.Ports.Handshake]::None
    $p.ReadTimeout = 1500
    $p.WriteTimeout = 1500
    $p.DtrEnable = $true
    $p.RtsEnable = $true
    $p.Open()
    $p.DiscardInBuffer()

    $msg = "LOOP`r`n"
    $p.Write($msg)
    $p.BaseStream.Flush()

    $buf = New-Object byte[] 1024
    $acc = New-Object System.Collections.Generic.List[byte]
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 1500) {
        try {
            $n = $p.Read($buf, 0, $buf.Length)
            if ($n -gt 0) { for ($i = 0; $i -lt $n; $i++) { $acc.Add($buf[$i]) } }
        }
        catch [System.TimeoutException] { }
        catch { break }
    }
    $p.Close()

    $sb = New-Object System.Text.StringBuilder
    foreach ($b in $acc) {
        if ($b -eq 13)     { [void]$sb.Append('\r') }
        elseif ($b -eq 10) { [void]$sb.Append('\n') }
        elseif ($b -ge 32 -and $b -le 126) { [void]$sb.Append([char]$b) }
        else { [void]$sb.AppendFormat('\x{0:x2}', $b) }
    }
    $echo = $sb.ToString()

    # So sanh BYTE-WITH-BYTE voi tin gui (khong chi dem so luong -
    # truong hop nhieu noise 00 bytes cung du 6 byte se bi nhan nhầm PASS)
    $expected = [System.Text.Encoding]::ASCII.GetBytes($msg)
    $isEcho = ($acc.Count -eq $expected.Length)
    if ($isEcho) {
        for ($i = 0; $i -lt $expected.Length; $i++) {
            if ($acc[$i] -ne $expected[$i]) { $isEcho = $false; break }
        }
    }

    if ($isEcho) {
        Write-Host "Nhan ve: $echo"
        Write-Host "==> Vong ${round}: LOOPBACK PASS - echo trung khop tung byte."
        $passCount++
    } else {
        Write-Host "Nhan ve: '$echo' ($($acc.Count) bytes, mong doi $($expected.Length))"
        Write-Host "==> Vong ${round}: LOOPBACK FAIL - khong co echo hop le."
    }
}

Write-Host "`n=== KET QUA: $passCount/$Rounds vong PASS ==="
if ($passCount -eq $Rounds) {
    Write-Host 'Cap FTDI + driver + COM3 HOAT DONG SACH 100%.'
    Write-Host '=> Moi byte 00 thay khi dau WIB VAO la artifact cusinto vao RX floating.'
    Write-Host '=> Loi nam o doan cable-WIB: GND chung / bat chao TX-RX / dung chan / nguon WIB.'
} elseif ($passCount -gt 0) {
    Write-Host 'PASS lot vit - tiep xuc khong on dinh. Kiem tra chan day/conector.'
} else {
    Write-Host 'FAIL toan bo - thu port/cong USB khac, hoac cap FTDI khac.'
}