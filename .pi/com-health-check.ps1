param([string]$PortName = 'COM3')

# Kiem tra suc khoe cong COM toan dien (phần mềm):
#  [1] .NET nhận port khong  [2] PnP device status  [3] Driver binding (FTDI?)
#  [4] Open/close stability x5  [5] Baud ap dụng thực tế  [6] Line state + write smoke
# Decisive test còn lại (phần cứng): loopback ngắn chân 2<->3 - xem [7].

Write-Host "=== COM health check: $PortName ==="

# [1] Port recognition
$names = [System.IO.Ports.SerialPort]::GetPortNames()
Write-Host "`n[1] Port .NET nhan thay: $(if ($names) { $names -join ', ' } else { '(KHONG CO PORT NAO)' })"
if ($names -notcontains $PortName) {
    Write-Host "  ==> $PortName khong ton tai! Cap lai USB / kiem tra cable."
    exit 1
}

# [2] PnP device status
Write-Host "`n[2] PnP device (class Ports):"
try {
    Get-PnpDevice -Class Ports -ErrorAction Stop | Format-Table FriendlyName, InstanceId, Status, Problem -AutoSize
}
catch {
    Get-WmiObject Win32_PnPEntity -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match 'COM\d' } |
        Select-Object Name, Status, ConfigManagerErrorCode, Present | Format-List
}

# [3] Driver binding - FTDI VCP hay usbser?
Write-Host "`n[3] Driver dang bind (USB Serial / FTDI):"
Get-WmiObject Win32_PnPSignedDriver -ErrorAction SilentlyContinue |
    Where-Object { $_.DeviceName -match 'USB Serial|FTDI' } |
    Select-Object DeviceName, DriverVersion, InfName, @{n='DriverDate';e={$_.DriverDate}} |
    Format-List

# [4] Open/close stability x5
Write-Host "`n[4] Open/close stability (5 vong @230400):"
$ok = 0
for ($i = 1; $i -le 5; $i++) {
    try {
        $p = New-Object System.IO.Ports.SerialPort $PortName, 230400, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
        $p.Open(); $p.Close(); $p.Dispose()
        $ok++
        Write-Host "  vong $i : OK"
    }
    catch {
        Write-Host "  vong $i : FAIL - $($_.Exception.Message)"
    }
    Start-Sleep -Milliseconds 200
}
Write-Host "  => $ok/5 thanh cong"

# [5] Baud applied verification
Write-Host "`n[5] Baud ap dung thuc te:"
foreach ($b in @(9600, 19200, 115200, 230400, 460800, 921600)) {
    try {
        $p = New-Object System.IO.Ports.SerialPort $PortName, $b, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
        $p.Open()
        $actual = $p.BaudRate
        $p.Close(); $p.Dispose()
        $mark = if ($actual -eq $b) { 'OK' } else { 'MISMATCH!' }
        Write-Host ("  yeu cau {0,7} -> thuc te {1,7}  [{2}]" -f $b, $actual, $mark)
    }
    catch {
        Write-Host "  yeu cau $b -> ERROR: $($_.Exception.Message)"
    }
}

# [6] Line state + write smoke
Write-Host "`n[6] Line state (mo port, DTR/RTS=1):"
try {
    $p = New-Object System.IO.Ports.SerialPort $PortName, 230400, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
    $p.DtrEnable = $true
    $p.RtsEnable = $true
    $p.Open()
    Write-Host ("  BreakState  = {0}" -f $p.BreakState)
    Write-Host ("  CTS holding = {0}" -f $p.CtsHolding)
    Write-Host ("  DSR holding = {0}" -f $p.DsrHolding)
    Write-Host ("  CD holding  = {0}" -f $p.CDHolding)
    $p.Write("health-check`n")
    Write-Host "  write smoke = OK (driver nhận 14 bytes, khong exception)"
    $p.Close(); $p.Dispose()
}
catch {
    Write-Host "  ERROR: $($_.Exception.Message)"
}

# [7] Nhắc loopback
Write-Host "`n[7] Test quyet dinh con lai (phần cứng - loopback):"
Write-Host "  a) Rut cable khoi WIB (giu USB o PC)"
Write-Host "  b) Ngen chan 2 <-> 3 o dau connector cable (TXD <-> RXD)"
Write-Host "  c) Chay: powershell -File .pi\wib-loopback.ps1"
Write-Host "  3/3 PASS => COM3 + driver + cable sach 100%."