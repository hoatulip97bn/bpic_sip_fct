$files = @('wib-loopback.ps1', 'wib-probe.ps1', 'wib-diag2.ps1')
foreach ($f in $files) {
    $path = Join-Path $PSScriptRoot $f
    $tokens = $null; $errors = $null
    [void][System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$errors)
    if ($errors.Count -gt 0) {
        Write-Host "$f : LOI"
        $errors | ForEach-Object { Write-Host ("  " + $_.Message) }
    } else {
        Write-Host "$f : OK"
    }
}