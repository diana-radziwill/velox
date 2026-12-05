# Install/update or remove the Velox Guest Service from elevated PowerShell.
# vioser must already be installed from the official signed driver ISO.
# vioser requires administrative access; only the transport runs as LocalSystem.
#Requires -RunAsAdministrator
[CmdletBinding()]
param([switch]$Uninstall)
$ErrorActionPreference = 'Stop'
$name = 'VeloxGuestAgent'
$dir = Join-Path $env:ProgramFiles 'Velox Guest Tools'
$exe = Join-Path $dir 'velox-guest-agent.exe'
$imagePath = '"' + $exe + '" --service'
$statusFile = Join-Path $dir 'worker-status.txt'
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
# Reject junctions/symlinks before touching any installed files.
foreach ($path in @($dir, $exe, $statusFile)) {
    if ((Test-Path -LiteralPath $path) -and
        ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unexpected reparse point: $path"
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
    if (Test-Path -LiteralPath $statusFile -PathType Leaf) {
        Remove-Item -LiteralPath $statusFile
    }
    Write-Host 'Velox Guest Service removed.'
    return
}
New-Item -ItemType Directory -Force -Path $dir | Out-Null
if ((Get-Item -LiteralPath $dir).Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw 'Unexpected reparse point in installation directory.'
}
# The privileged executable and its status file must not be writable by
# ordinary users. Replace the directory DACL using language-independent SIDs.
$admins = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
$system = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetOwner($admins)
$acl.SetAccessRuleProtection($true, $false)
foreach ($sid in @($admins, $system)) {
    $rule = [Security.AccessControl.FileSystemAccessRule]::new(
        $sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
    $acl.AddAccessRule($rule)
}
Set-Acl -LiteralPath $dir -AclObject $acl
# Recreate files so they inherit the protected ACL rather than retaining
# an old explicit ACL or overwriting an existing hard-linked file.
foreach ($path in @($exe, $statusFile)) {
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        Remove-Item -LiteralPath $path -Force
    }
}
Copy-Item -LiteralPath $source -Destination $exe
if (-not $existing) {
    New-Service -Name $name -BinaryPathName $imagePath -DisplayName 'Velox Guest Service' -StartupType Manual | Out-Null
}
& sc.exe config $name obj= LocalSystem start= auto
if ($LASTEXITCODE -ne 0) { throw 'Service configuration failed; service was not started.' }
Start-Service -Name $name
(Get-Service -Name $name).WaitForStatus('Running', [TimeSpan]::FromSeconds(15))
Get-Service -Name $name
