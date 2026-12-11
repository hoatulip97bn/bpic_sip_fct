param(
    [string]$PortName = 'COM3',
    [int]$Baud = 230400
)

Write-Host "=== Chan doan trang thai duong day: $PortName @ $Baud 8N1 ==="

$ports = [System.IO.Ports.SerialPort]::GetPortNames()
Write-Host ("  Cong ma he dieu hanh nhan thay: " + ($ports -join ', '))
if ($ports -notcontains $PortName) {
    Write-Host "  LOI: $PortName khong ton tai. Cap FTDI dang bi rut - cam lai vao may."
    exit 1
}

try {
    $p = New-Object System.IO.Ports.SerialPort $PortName, $Baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.Handshake = [System.IO.Ports.Handshake]::None
    $p.ReadTimeout = 500
    $p.DtrEnable = $true
    $p.RtsEnable = $true
    $p.Open()
    Write-Host ("  [open] OK - baud thuc te = {0}" -f $p.BaudRate)
}
catch {
    Write-Host "  LOI mo port: $($_.Exception.Message)"
    exit 1
}

Start-Sleep -Milliseconds 500
$p.DiscardInBuffer()
Start-Sleep -Milliseconds 200

# BreakState: true = duong RX bi giu muc thap qua chuan fram (break condition)
$brk = $p.BreakState
$cts = $p.CtsHolding
$dsr = $p.DsrHolding
Write-Host ("  BreakState = {0}  (true = RX dang bi giu LOW)" -f $brk)
Write-Host ("  CtsHolding = {0}   DsrHolding = {1}" -f $cts, $dsr)

# Doc 3s, dem byte 0x00 khac 0x00
$buf = New-Object byte[] 4096
$zero = 0
$nonzero = 0
$hexList = New-Object System.Collections.Generic.List[string]
$sw = [System.Diagnostics.Stopwatch]::StartNew()
while ($sw.ElapsedMilliseconds -lt 3000) {
    try {
        $n = $p.Read($buf, 0, $buf.Length)
        if ($n -gt 0) {
            for ($i = 0; $i -lt $n; $i++) {
                if ($buf[$i] -eq 0) { $zero++ } else { $nonzero++ }
                if ($hexList.Count -lt 32) { $hexList.Add($buf[$i].ToString('x2')) }
            }
        }
    }
    catch [System.TimeoutException] { }
    catch { break }
}
$p.Close()

$total = $zero + $nonzero
Write-Host ("  Doc 3s: tong = {0} byte | so 0x00 = {1} | khac 0x00 = {2}" -f $total, $zero, $nonzero)
if ($total -gt 0) { Write-Host ("  32 byte dau (hex): " + ($hexList -join ' ')) }

Write-Host "`n=== CHAN DOAN ==="
if ($brk) {
    Write-Host 'BreakState=TRUE: duong RX dang bi GIU MUC THAP lien tuc.'
    Write-Host '  Nguyen nhan nang nhat: cap do dien khong le nhau - WIB phia RS-232'
    Write-Host '  (idle -12V, logic dao nguoc) duoc doc boi receiver TTL -> bao break.'
    Write-Host '  HOAC: TX/RX bi ngan, day bi chui, hoac sai chan.'
    Write-Host '  => Dung dau cap TTL vao ben RS-232 (rui hi hong hang). Can MAX3232/USB-RS232.'
}
elseif ($total -gt 0 -and $zero -gt ($total / 2)) {
    Write-Host 'Co nhieu byte 0x00 nhung khong bi break: nghi ngoa SAI BAUD (WIB phat cham hon'
    Write-Host '  baud dang dung) hoac tiep xuc kem / nhieu tren day floating.'
}
elseif ($total -gt 0) {
    Write-Host 'Nhan duoc byte khac 0x00: duong day song - kiem tra tiep baud/protocol.'
}
else {
    Write-Host 'IM LANG + BreakState=FALSE: RX idle HIGH (dung chuan TTL).'
    Write-Host '  Dieu nay LOAI truong hop RS-232 dao cuc. Van de co the la:'
    Write-Host '   - Day TX tu WIB cham den RX cable (sai chan / day hong / mach mo)'
    Write-Host '   - WIB chua duoi nguon, hoac firmware UART chua bat'
    Write-Host '   - WIB chi phan hoi khi nhan duh lenh (Kiem tra lai dau day + nguon WIB)'
}
Write-Host '=== xong ==='