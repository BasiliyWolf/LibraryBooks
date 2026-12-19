#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'
if (Get-Service PersonalBookLibrary -ErrorAction SilentlyContinue) {
    Stop-Service PersonalBookLibrary
    & sc.exe delete PersonalBookLibrary
    if ($LASTEXITCODE -ne 0) { throw 'Service removal failed' }
}
Write-Host 'Service registration removed. Books and database preserved.'
