# Builds Dopinder and runs all tests. Output goes to test-output.txt so
# Claude can read it.

$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'test-output.txt'
$env:Path = (Join-Path $env:USERPROFILE '.cargo\bin') + ';' + $env:Path
Set-Location $root

Write-Host 'Running cargo test (can take a few minutes the first time)...'
cmd /c "cargo test --workspace --color never > test-output.txt 2>&1"
$code = $LASTEXITCODE
Add-Content -Path $out -Value "`nEXIT_CODE=$code  FINISHED=$(Get-Date)" -Encoding UTF8

Write-Host ''
if ($code -eq 0) {
    Write-Host 'All tests passed!' -ForegroundColor Green
} else {
    Write-Host 'There were errors. That is normal for a first build.' -ForegroundColor Red
}
Write-Host 'Tell Claude "done" and it will read test-output.txt.' -ForegroundColor Cyan
