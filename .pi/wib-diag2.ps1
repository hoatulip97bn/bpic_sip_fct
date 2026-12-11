param(
    [string]$PortName = 'COM3',
    [int]$TimeoutMs = 1000
)

# ---- Win32: doc trang thai duong modem (CTS/DSR/RI/CD) ----
Add-Type -Name Win32 -Namespace W -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError=true)]
public static extern IntPtr CreateFile(string lpFileName, uint dwDesiredAccess, uint dwShareMode,
    IntPtr lpSecurityAttributes, uint dwCreationDisposition, uint dwFlagsAndAttributes, IntPtr hTemplateFile);
[DllImport("kernel32.dll", SetLastError=true)]
public static extern bool GetCommModemStatus(IntPtr hComm, ref uint lpModemStat);
[DllImport("kernel32.dll")]
public static extern bool CloseHandle(IntPtr hObject);
'@

Write-Host "=== 1. Duong modem tren $PortName ==="
$h = [W.Win32]::CreateFile($PortName, [uint32]3221225472, [uint32]0, [IntPtr]::Zero, [uint32]3, [uint32]0, [IntPtr]::Zero)
if ($h -eq [IntPtr](-1) -or $h -eq [IntPtr]::Zero) {
    Write-Host "  (khong mo duoc handle - port dang bi chiem?)"
} else {
    $st = [uint32]0
    if ([W.Win32]::GetCommModemStatus($h, [ref]$st)) {
        Write-Host ("  raw mask: 0x{0:X2}" -f $st)
        Write-Host ("  CTS : {0}" -f $(if ($st -band 0x10) { 'ON' } else { 'off' }))
        Write-Host ("  DSR : {0}" -f $(if ($st -band 0x20) { 'ON' } else { 'off' }))
        Write-Host ("  RI  : {0}" -f $(if ($st -band 0x40) { 'ON' } else { 'off' }))
        Write-Host ("  CD  : {0}" -f $(if ($st -band 0x80) { 'ON' } else { 'off' }))
    } else { Write-Host "  GetCommModemStatus that bai" }
    [void][W.Win32]::CloseHandle($h)
}

# ---- 2. Quet cuc tinh DTR/RTS voi FIXTURE_SN ----
function Format-Raw {
    param([byte[]]$Bytes)
    if (-not $Bytes -or $Bytes.Length -eq 0) { return '(empty)' }
    $sb = New-Object System.Text.StringBuilder
    foreach ($b in $Bytes) {
        if ($b -eq 13)     { [void]$sb.Append('\r') }
        elseif ($b -eq 10) { [void]$sb.Append('\n') }
        elseif ($b -ge 32 -and $b -le 126) { [void]$sb.Append([char]$b) }
        else { [void]$sb.AppendFormat('\x{0:x2}', $b) }
    }
    return $sb.ToString()
}

function Read-Once {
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
    return $acc.ToArray()
}

Write-Host "`n=== 2. Quet DTR/RTS polarity (lenh FIXTURE_SN) ==="
$found = $false
foreach ($baud in @(115200, 9600)) {
    foreach ($dtr in @($true, $false)) {
        foreach ($rts in @($true, $false)) {
            try {
                $p = New-Object System.IO.Ports.SerialPort $PortName, $baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
                $p.Handshake = [System.IO.Ports.Handshake]::None
                $p.ReadTimeout = $TimeoutMs
                $p.WriteTimeout = $TimeoutMs
                $p.DtrEnable = $dtr
                $p.RtsEnable = $rts
                $p.Open()
                $p.DiscardInBuffer()
                $p.Write("FIXTURE_SN`r`n")
                $p.BaseStream.Flush()
                Start-Sleep -Milliseconds 100
                $resp = Read-Once $p $TimeoutMs
                $p.Close()
                $tag = "baud=$baud DTR=$dtr RTS=$rts"
                if ($resp.Length -gt 0) {
                    Write-Host "  [$tag] -> $(Format-Raw $resp)"
                    $found = $true
                } else {
                    Write-Host "  [$tag] -> im lang"
                }
            }
            catch { Write-Host "  (baud=$baud DTR=$dtr RTS=$rts) loi: $($_.Exception.Message)" }
        }
    }
}

Write-Host "`n=== ket luan ==="
if ($found) { Write-Host "CO PHAN HOI - ghi lai thong so DTR/RTS o tren!" }
else { Write-Host "Van im lang voi moi cuc tinh DTR/RTS -> kha ca day/nguon hoac chan TX/RX." }