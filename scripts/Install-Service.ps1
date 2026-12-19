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
# CIM passes the command line as a string instead of re-quoting native arguments.
# This works in both Windows PowerShell 5.1 and PowerShell 7.
$registration = Invoke-CimMethod -ClassName Win32_Service -MethodName Create -Arguments @{
    Name = 'PersonalBookLibrary'
    DisplayName = 'Personal Book Library'
    PathName = $command
    ServiceType = [byte]16
    ErrorControl = [byte]1
    StartMode = 'Automatic'
    DesktopInteract = $false
    StartName = 'NT AUTHORITY\LocalService'
    StartPassword = ''
}
if ($registration.ReturnValue -ne 0) {
    throw "Service registration failed (Win32_Service.Create return code: $($registration.ReturnValue))"
}
Start-Service PersonalBookLibrary
Get-Service PersonalBookLibrary
