# Dopinder one-time setup: checks the PC, installs Rust, then builds and tests.
# Run it by double-clicking setup.bat in the project folder.

$root = Split-Path -Parent $PSScriptRoot
$log = Join-Path $root 'setup-log.txt'
function Log([string]$message) {
    Write-Host $message
    Add-Content -Path $log -Value $message -Encoding UTF8
}

Set-Content -Path $log -Value "Dopinder setup started $(Get-Date)" -Encoding UTF8
Write-Host ''
Write-Host 'Setting up Dopinder. This takes about 5-15 minutes. Keep this window open.' -ForegroundColor Cyan
Write-Host ''

# 1. What kind of PC is this? (decides which AI model will run well)
Write-Host '[1/3] Checking your PC...' -ForegroundColor Yellow
$system = Get-CimInstance Win32_ComputerSystem
Log ('RAM_GB=' + [math]::Round($system.TotalPhysicalMemory / 1GB, 1))
Log ('CPU=' + (Get-CimInstance Win32_Processor | Select-Object -First 1).Name)
Get-CimInstance Win32_VideoController | ForEach-Object { Log ('GPU=' + $_.Name) }
if (Get-Command nvidia-smi -ErrorAction SilentlyContinue) {
    nvidia-smi --query-gpu=name,memory.total --format=csv,noheader 2>$null | ForEach-Object { Log ('NVIDIA=' + $_) }
}
Log ('FREE_DISK_C_GB=' + [math]::Round((Get-PSDrive C).Free / 1GB, 1))

# 2. Install Rust (skipped if it's already there)
$cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
if (Test-Path $cargo) {
    Log 'Rust is already installed.'
} else {
    Write-Host '[2/3] Installing Rust (a few minutes, no output until it finishes)...' -ForegroundColor Yellow
    # Use Microsoft's C++ build tools if they're installed; otherwise use the
    # GNU toolchain, which is self-contained and needs no extra download.
    $hostTriple = 'x86_64-pc-windows-gnu'
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path $vswhere) {
        $vc = & $vswhere -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($vc) { $hostTriple = 'x86_64-pc-windows-msvc' }
    }
    Log "RUST_HOST=$hostTriple"

    $installer = Join-Path $env:TEMP 'rustup-init.exe'
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -Uri 'https://win.rustup.rs/x86_64' -OutFile $installer -UseBasicParsing
    } catch {
        Log "ERROR: could not download the Rust installer: $_"
        exit 1
    }
    $process = Start-Process -FilePath $installer `
        -ArgumentList '-y', '--default-host', $hostTriple, '--default-toolchain', 'stable', '--profile', 'default' `
        -NoNewWindow -Wait -PassThru `
        -RedirectStandardOutput (Join-Path $root 'rustup-out.txt') `
        -RedirectStandardError (Join-Path $root 'rustup-err.txt')
    if ($process.ExitCode -ne 0) {
        Log "ERROR: the Rust installer failed (exit code $($process.ExitCode)). See rustup-err.txt."
        exit 1
    }
    Log 'Rust installed.'
}
Log ('CARGO_VERSION=' + (& $cargo --version))

# 3. Build and test
Write-Host '[3/3] Building and testing Dopinder (the first build downloads packages)...' -ForegroundColor Yellow
& (Join-Path $PSScriptRoot 'test.ps1')
