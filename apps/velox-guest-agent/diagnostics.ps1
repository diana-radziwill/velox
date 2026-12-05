#Requires -RunAsAdministrator
$ErrorActionPreference = 'Continue'
Write-Host '=== VELOX GUEST DIAGNOSTICS ==='
Get-CimInstance Win32_Service -Filter "Name='VeloxGuestAgent'" |
    Format-List Name, State, StartName, ProcessId, ExitCode
Get-CimInstance Win32_Process -Filter "Name='velox-guest-agent.exe'" |
    Format-Table ProcessId, ParentProcessId, SessionId, CommandLine -AutoSize -Wrap
$path = Join-Path $env:SystemRoot 'ServiceProfiles\LocalService\AppData\Local\VeloxGuestAgent-status.txt'
Write-Host '=== LAST VGP WORKER STATUS ==='
if (Test-Path -LiteralPath $path) {
    Get-Content -LiteralPath $path
    Write-Host ('Updated: ' + (Get-Item -LiteralPath $path).LastWriteTime)
} else {
    Write-Host 'No status file. Install/update Guest Tools first, then check worker processes.'
}
Write-Host '=== VIRTIO SERIAL DRIVER ==='
Get-CimInstance Win32_SystemDriver -Filter "Name='VirtioSerial'" |
    Format-List Name, State, Status
Write-Host 'Screenshot this window if the host still reports waiting.'
