# Builds LevPCTR.exe and LevPCTRSetup.exe into dist\
param([switch]$Test)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
New-Item -ItemType Directory -Force dist | Out-Null

if ($Test) {
    cargo test --workspace
    if ($LASTEXITCODE) { throw "cargo test failed" }
}
cargo build --release -p levpctr-app
if ($LASTEXITCODE) { throw "cargo build levpctr-app failed" }
Copy-Item target\release\LevPCTR.exe dist\LevPCTR.exe -Force

cargo build --release -p levpctr-setup
if ($LASTEXITCODE) { throw "cargo build levpctr-setup failed" }
Copy-Item target\release\LevPCTRSetup.exe dist\LevPCTRSetup.exe -Force

Get-ChildItem dist\*.exe | ForEach-Object { '{0,-22} {1,6:N2} MB  {2}' -f $_.Name, ($_.Length / 1MB), (Get-FileHash $_.FullName -Algorithm SHA256).Hash }
