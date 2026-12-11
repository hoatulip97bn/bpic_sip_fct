$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path 'target\x86_64-pc-windows-gnullvm\release\bpic-gui.exe').Path
$r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
    CommandLine      = ('"{0}"' -f $exe)
    CurrentDirectory = (Split-Path $exe)
}
Write-Output ("WMI create rc={0} pid={1}" -f $r.ReturnValue, $r.ProcessId)
Start-Sleep -Seconds 5
$p = Get-Process -Id $r.ProcessId -ErrorAction SilentlyContinue
if ($p) {
    Write-Output ("ALIVE pid={0} title='{1}'" -f $p.Id, $p.MainWindowTitle)
} else {
    Write-Output 'detached process gone'
}