# Install/update or remove the Velox Guest Service from elevated PowerShell.
# vioser must already be installed from the official signed driver ISO.
# The service runs as LocalService, not LocalSystem.
#Requires -RunAsAdministrator
[CmdletBinding()]
param([switch]$Uninstall)
$ErrorActionPreference = 'Stop'
$name = 'VeloxGuestAgent'
$dir = Join-Path $env:ProgramFiles 'Velox Guest Tools'
$exe = Join-Path $dir 'velox-guest-agent.exe'
$imagePath = '"' + $exe + '" --service'
$existing = Get-CimInstance Win32_Service -Filter "Name='$name'"
if ($existing -and $existing.PathName -ne $imagePath) {
    throw 'Existing service has an unexpected executable path; refusing to modify it.'
}
if (-not $Uninstall) {
    $source = Join-Path $PSScriptRoot 'velox-guest-agent.exe'
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
        throw 'velox-guest-agent.exe must be next to this script.'
    }
}
if ($existing) {
    $service = Get-Service -Name $name
    if ($service.Status -ne 'Stopped') {
        Stop-Service -Name $name
        $service.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(15))
    }
}
if ($Uninstall) {
    if ($existing) {
        & sc.exe delete $name
        if ($LASTEXITCODE -ne 0) { throw 'Service deletion failed.' }
    }
    if (Test-Path -LiteralPath $exe -PathType Leaf) {
        Remove-Item -LiteralPath $exe
    }
    Write-Host 'Velox Guest Service removed.'
    return
}
New-Item -ItemType Directory -Force -Path $dir | Out-Null
if ((Get-Item -LiteralPath $dir).Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw 'Unexpected reparse point in installation directory.'
}
Copy-Item -LiteralPath $source -Destination $exe -Force
if (-not $existing) {
    New-Service -Name $name -BinaryPathName $imagePath -DisplayName 'Velox Guest Service' -StartupType Manual | Out-Null
}
& sc.exe config $name obj= 'NT AUTHORITY\LocalService' start= auto
if ($LASTEXITCODE -ne 0) { throw 'Service configuration failed; service was not started.' }
Start-Service -Name $name
(Get-Service -Name $name).WaitForStatus('Running', [TimeSpan]::FromSeconds(15))
Get-Service -Name $name
