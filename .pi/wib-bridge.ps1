param(
    [string]$Port = 'COM3',
    [int]$Baud = 230400,
    [string[]]$Cmds = @('tt_info'),
    [int]$TimeoutMs = 3000,
    [switch]$Crlf,          # force CRLF terminator for ALL commands (default: LF, auto-CRLF for get_adc_value)
    [switch]$Raw,           # print raw hex/ascii per command instead of parsed table
    [switch]$Json,          # print single JSON document (for piping into other tools)
    [switch]$AllowWrite     # required to send commands outside the read-only whitelist
)

# =============================================================================
# wib-bridge.ps1 - Interim UART bridge for the CYG WIB/TIB fixture.
# Drives the tt_* text-command contract end-to-end (frame VERIFIED on COM3).
#
#   TX : <cmd>\n     (SendCmd path - default)
#        <cmd>\r\n   (get_adc_value / SendReceiveEx path - automatic)
#   RX : \r\n<cmd>\r\n <label>:<value>\r\n ... \r\n <something>_done\r\n
#
# Safety:
#   * Default whitelist is READ-ONLY: tt_info, tt_brddetect,
#     tt_rfixture_station, tt_read_calibration_values, get_adc_value.
#   * Any other command is SKIPPED unless -AllowWrite (warning printed).
#   * Still NEVER send tt_rst / tt_w* / tt_*pwr* / tt_fixture_in|out|up|down
#     / tt_mcu_cnt_add / tt_baudrate_pc_sel_* unless you fully accept the
#     consequences - a wrong write can brick calibration data or the link.
# =============================================================================

$ReadOnly = @('tt_info', 'tt_brddetect', 'tt_rfixture_station', 'tt_read_calibration_values', 'get_adc_value')

function Get-CmdBase([string]$c) { return ($c.Split(' ')[0]).Trim() }
function Test-Whitelisted([string]$c) { return ($ReadOnly -contains (Get-CmdBase $c)) }

$sp = New-Object System.IO.Ports.SerialPort $Port, $Baud, ([System.IO.Ports.Parity]::None), 8, ([System.IO.Ports.StopBits]::One)
$sp.Handshake = [System.IO.Ports.Handshake]::None
$sp.ReadTimeout = 200
$sp.WriteTimeout = 2000
$sp.DtrEnable = $true
$sp.RtsEnable = $true

$results = New-Object System.Collections.Generic.List[object]

try {
    $sp.Open()
    $sp.DiscardInBuffer()
    Write-Host "[bridge] $Port @ $Baud 8N1 - open OK"

    foreach ($cmd in $Cmds) {
        $safe = Test-Whitelisted $cmd
        if (-not $safe -and -not $AllowWrite) {
            Write-Host "[bridge] SKIP (not in read-only whitelist, rerun with -AllowWrite to force): $cmd" -ForegroundColor Yellow
            continue
        }
        if (-not $safe) {
            Write-Host "[bridge] !! NON-WHITELIST command via -AllowWrite: $cmd" -ForegroundColor Yellow
        }

        # Terminator per Lua contract: SendReceiveEx (get_adc_value) uses CRLF, SendCmd uses LF.
        $term = "`n"
        if ($Crlf -or ((Get-CmdBase $cmd) -eq 'get_adc_value')) { $term = "`r`n" }

        $sp.DiscardInBuffer()
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $sp.Write($cmd + $term)
        $sp.BaseStream.Flush()

        $buf = New-Object byte[] 4096
        $acc = New-Object System.Collections.Generic.List[byte]
        $found = $false
        while (-not $found -and $sw.ElapsedMilliseconds -lt $TimeoutMs) {
            try {
                $n = $sp.Read($buf, 0, $buf.Length)
                if ($n -gt 0) { for ($i = 0; $i -lt $n; $i++) { $acc.Add($buf[$i]) } }
            }
            catch [System.TimeoutException] { }
            catch { break }
            $text = [System.Text.Encoding]::ASCII.GetString($acc.ToArray())
            if ($text.Contains('_done')) { $found = $true }
        }
        $sw.Stop()

        # Drain tail: a few bytes may land right after the marker.
        Start-Sleep -Milliseconds 120
        try {
            while ($sp.BytesToRead -gt 0) {
                $n = $sp.Read($buf, 0, $buf.Length)
                for ($i = 0; $i -lt $n; $i++) { $acc.Add($buf[$i]) }
            }
        }
        catch { }

        $text = [System.Text.Encoding]::ASCII.GetString($acc.ToArray())
        $base = Get-CmdBase $cmd

        $r = [ordered]@{
            command = $cmd
            ok      = [bool]$found
            bytes   = $acc.Count
            ms      = [int]$sw.ElapsedMilliseconds
            term    = $(if ($term -eq "`n") { 'LF' } else { 'CRLF' })
        }

        if (-not $found) {
            Write-Host ("[bridge] '{0}' -> SILENT after {1}ms" -f $cmd, $sw.ElapsedMilliseconds) -ForegroundColor Red
            $results.Add([pscustomobject]$r)
            continue
        }

        # Parse <label>:<value> lines. Skip: empty lines, command echo, *_done markers.
        # Lines without a colon (e.g. tt_brddetect body) go to $extra so nothing is lost.
        $pairs = [ordered]@{}
        $extra = New-Object System.Collections.Generic.List[string]
        foreach ($ln in ($text -split "`r`n|`n")) {
            $t = $ln.Trim()
            if ($t -eq '') { continue }
            if ($t -eq $cmd -or $t -eq $base) { continue }
            if ($t -like '*_done') { $r.marker = $t; continue }
            # Delimiter: ':' (most commands) or '=' (e.g. board_detect=0).
            # Split on whichever appears first in the line.
            $i1 = $t.IndexOf(':')
            $i2 = $t.IndexOf('=')
            $idx = -1
            if ($i1 -ge 0 -and $i2 -ge 0) { $idx = [Math]::Min($i1, $i2) }
            elseif ($i1 -ge 0) { $idx = $i1 }
            elseif ($i2 -ge 0) { $idx = $i2 }
            if ($idx -gt 0) {
                $pairs[$t.Substring(0, $idx).Trim()] = $t.Substring($idx + 1).Trim()
            }
            else {
                $extra.Add($t)
            }
        }
        if ($extra.Count -gt 0) { $r.extra = ($extra -join ' | ') }
        $r.data = $pairs
        $results.Add([pscustomobject]$r)

        if ($Raw) {
            Write-Host ("[bridge] '{0}' -> OK, {1} bytes in {2}ms, marker '{3}'" -f $cmd, $acc.Count, $sw.ElapsedMilliseconds, $r.marker)
            $hex = ($acc | ForEach-Object { $_.ToString('x2') }) -join ' '
            Write-Host "  hex: $hex"
            $ascii = -join ($acc | ForEach-Object {
                if ($_ -ge 32 -and $_ -le 126) { [char]$_ }
                elseif ($_ -eq 13) { '\r' }
                elseif ($_ -eq 10) { '\n' }
                else { '.' }
            })
            Write-Host "  ascii: $ascii"
        }
        elseif (-not $Json) {
            Write-Host ("[bridge] '{0}' -> OK, {1} bytes in {2}ms, marker '{3}'" -f $cmd, $acc.Count, $sw.ElapsedMilliseconds, $r.marker)
            foreach ($k in $pairs.Keys) { Write-Host ("    {0} = {1}" -f $k, $pairs[$k]) }
            if ($extra.Count -gt 0) { Write-Host ("    (raw) {0}" -f ($extra -join ' | ')) }
        }
    }
}
finally {
    if ($sp.IsOpen) { $sp.Close(); $sp.Dispose() }
}

if ($results.Count -eq 0) {
    Write-Host '[bridge] nothing executed (all commands skipped?).'
}
elseif ($Json) {
    $results | ConvertTo-Json -Depth 6
}
else {
    $nOk = @($results | Where-Object { $_.ok }).Count
    Write-Host ("`n[bridge] done: {0}/{1} command(s) received a '_done' response." -f $nOk, $results.Count)
}