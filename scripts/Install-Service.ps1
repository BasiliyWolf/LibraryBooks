#Requires -RunAsAdministrator
param([Parameter(Mandatory)][string]$ExePath,[string]$DataPath = "$env:ProgramData\PersonalBookLibrary")
$ErrorActionPreference = 'Stop'
$source = (Resolve-Path -LiteralPath $ExePath).Path
if (Get-Service PersonalBookLibrary -ErrorAction SilentlyContinue) { throw 'Service already installed.' }
$DataPath = [IO.Path]::GetFullPath($DataPath)
$bin = Join-Path $env:ProgramFiles 'PersonalBookLibrary'
New-Item -ItemType Directory -Force -Path $bin,$DataPath | Out-Null
$exe = Join-Path $bin 'library-service.exe'
Copy-Item -LiteralPath $source -Destination $exe
# Restrict config/data access to the installing user, administrators, SYSTEM and LocalService.
$userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
& icacls.exe $DataPath /inheritance:r /grant:r "*${userSid}:(OI)(CI)M" '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-19:(OI)(CI)M'
if ($LASTEXITCODE -ne 0) { throw 'Could not secure data directory' }
$config = Join-Path $DataPath 'config.json'
if (!(Test-Path -LiteralPath $config)) { & "$PSScriptRoot\New-Config.ps1" -ConfigPath $config -LibraryPath (Join-Path $DataPath 'library') -DatabasePath (Join-Path $DataPath 'library.sqlite') }
$command = '"'+$exe+'" --service --config "'+$config+'"'
& sc.exe create PersonalBookLibrary binPath= $command start= auto obj= 'NT AUTHORITY\LocalService' DisplayName= 'Personal Book Library'
if ($LASTEXITCODE -ne 0) { throw 'Service registration failed' }
Start-Service PersonalBookLibrary
Get-Service PersonalBookLibrary
