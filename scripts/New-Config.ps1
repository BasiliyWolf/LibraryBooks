param(
  [string]$ConfigPath = "$PWD\config.json",
  [string]$LibraryPath = "$PWD\library",
  [string]$DatabasePath = "$PWD\data\library.sqlite"
)
$ErrorActionPreference = 'Stop'
$ConfigPath = [IO.Path]::GetFullPath($ConfigPath)
if (Test-Path -LiteralPath $ConfigPath) { throw "Config already exists: $ConfigPath" }
$bytes = New-Object byte[] 32
$rng = [Security.Cryptography.RandomNumberGenerator]::Create()
try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
$token = [BitConverter]::ToString($bytes).Replace('-', '').ToLowerInvariant()
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $ConfigPath) | Out-Null
$config = @{listen='127.0.0.1:8765';token=$token;library=[IO.Path]::GetFullPath($LibraryPath);database=[IO.Path]::GetFullPath($DatabasePath)}
[IO.File]::WriteAllText($ConfigPath, ($config | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
Write-Host "Created configuration: $ConfigPath"
