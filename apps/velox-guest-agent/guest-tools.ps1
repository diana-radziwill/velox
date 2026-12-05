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
$pipeStatusFile = Join-Path $dir 'pipe-status.txt'
$sessionExe = Join-Path $dir 'velox-session-agent.exe'
$runKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run'
$runName = 'VeloxSessionAgent'
$runValue = '"' + $sessionExe + '"'
$existing = Get-CimInstance Win32_Service -Filter "Name='$name'"
if ($existing -and $existing.PathName -ne $imagePath) {
    throw 'Existing service has an unexpected executable path; refusing to modify it.'
}
if (-not $Uninstall) {
    $source = Join-Path $PSScriptRoot 'velox-guest-agent.exe'
    $sessionSource = Join-Path $PSScriptRoot 'velox-session-agent.exe'
    if (-not (Test-Path -LiteralPath $sessionSource -PathType Leaf)) {
        throw 'Session Agent executable is missing from this ISO.'
    }
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
        throw 'velox-guest-agent.exe must be next to this script.'
    }
}
# Reject junctions/symlinks before touching any installed files.
foreach ($path in @($dir, $exe, $statusFile, $pipeStatusFile, $sessionExe)) {
    if ((Test-Path -LiteralPath $path) -and
        ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unexpected reparse point: $path"
    }
}
# A missing Run value is normal on first install. Read the key, not a
# potentially nonexistent named property (Windows PowerShell 5.1 can throw).
function Get-VeloxRunEntry($key, $name) {
    $properties = Get-ItemProperty -LiteralPath $key -ErrorAction Stop
    $entry = $properties.PSObject.Properties[$name]
    if ($null -ne $entry) { return $entry.Value }
    return $null
}
$previousRun = Get-VeloxRunEntry $runKey $runName
if ($null -ne $previousRun -and $previousRun -ne $runValue) {
    throw 'Existing Session Agent autostart has an unexpected path.'
}
# Only stop our installed Session Agent; never kill arbitrary processes by name.
Get-CimInstance Win32_Process -Filter "Name='velox-session-agent.exe'" |
    Where-Object { $_.ExecutablePath -eq $sessionExe } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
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
    if (Test-Path -LiteralPath $pipeStatusFile -PathType Leaf) {
        Remove-Item -LiteralPath $pipeStatusFile
    }
    if ($null -ne $previousRun) {
        Remove-ItemProperty -LiteralPath $runKey -Name $runName
    }
    if (Test-Path -LiteralPath $sessionExe -PathType Leaf) {
        Remove-Item -LiteralPath $sessionExe
    }
    Write-Host 'Velox Guest Tools removed.'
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
$users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetOwner($admins)
$acl.SetAccessRuleProtection($true, $false)
foreach ($sid in @($admins, $system)) {
    $rule = [Security.AccessControl.FileSystemAccessRule]::new(
        $sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
    $acl.AddAccessRule($rule)
}
$readRule = [Security.AccessControl.FileSystemAccessRule]::new(
    $users, 'ReadAndExecute', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
$acl.AddAccessRule($readRule)
Set-Acl -LiteralPath $dir -AclObject $acl
# Recreate files so they inherit the protected ACL rather than retaining
# an old explicit ACL or overwriting an existing hard-linked file.
foreach ($path in @($exe, $statusFile, $pipeStatusFile, $sessionExe)) {
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        Remove-Item -LiteralPath $path -Force
    }
}
Copy-Item -LiteralPath $source -Destination $exe
Copy-Item -LiteralPath $sessionSource -Destination $sessionExe
if (-not $existing) {
    New-Service -Name $name -BinaryPathName $imagePath -DisplayName 'Velox Guest Service' -StartupType Manual | Out-Null
}
& sc.exe config $name obj= LocalSystem start= auto
if ($LASTEXITCODE -ne 0) { throw 'Service configuration failed; service was not started.' }
Start-Service -Name $name
(Get-Service -Name $name).WaitForStatus('Running', [TimeSpan]::FromSeconds(15))
Get-Service -Name $name

# HKLM Run is executed in the user's own context at the next interactive logon.
New-ItemProperty -LiteralPath $runKey -Name $runName -Value $runValue -PropertyType String -Force | Out-Null
Write-Host 'Log off/on or restart Windows to start the Session Agent in your user session.'
