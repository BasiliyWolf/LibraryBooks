$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)
if (!(Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'Install Rust toolchain first.' }
if (!(Test-Path config.json)) { & "$PSScriptRoot\New-Config.ps1" }
$env:BOOK_LIBRARY_CONFIG = (Resolve-Path config.json).Path
cargo run -p library-service -- --config "$env:BOOK_LIBRARY_CONFIG"
