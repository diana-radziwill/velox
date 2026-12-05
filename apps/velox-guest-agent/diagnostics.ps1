#Requires -RunAsAdministrator
$ErrorActionPreference = 'Continue'
Write-Host '=== VELOX GUEST DIAGNOSTICS ==='
Get-CimInstance Win32_Service -Filter "Name='VeloxGuestAgent'" |
    Format-List Name, State, StartName, ProcessId, ExitCode
Get-CimInstance Win32_Process -Filter "Name='velox-guest-agent.exe' OR Name='velox-session-agent.exe'" |
    Format-Table ProcessId, ParentProcessId, SessionId, CommandLine -AutoSize -Wrap
$path = Join-Path $env:ProgramFiles 'Velox Guest Tools\worker-status.txt'
Write-Host '=== LAST VGP WORKER STATUS ==='
if (Test-Path -LiteralPath $path) {
    Get-Content -LiteralPath $path -Encoding UTF8
    Write-Host ('Updated: ' + (Get-Item -LiteralPath $path).LastWriteTime)
} else {
    Write-Host 'No status file. Install/update Guest Tools first, then check worker processes.'
}
Write-Host '=== SESSION AGENT AUTOSTART ==='
$runProperties = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run'
$runEntry = $runProperties.PSObject.Properties['VeloxSessionAgent']
if ($null -eq $runEntry) {
    Write-Host 'Not registered'
} else {
    Write-Host $runEntry.Value
}
Write-Host '=== NAMED PIPE SERVER ==='
$pipeStatus = Join-Path $env:ProgramFiles 'Velox Guest Tools\pipe-status.txt'
if (Test-Path -LiteralPath $pipeStatus) {
    Get-Content -LiteralPath $pipeStatus -Encoding UTF8
    Write-Host ('Updated: ' + (Get-Item -LiteralPath $pipeStatus).LastWriteTime)
} else {
    Write-Host 'No server status yet'
}
Write-Host '=== SESSION AGENT CLIENT ==='
$clientStatus = Join-Path $env:LOCALAPPDATA 'VeloxSessionAgent-status.txt'
if (Test-Path -LiteralPath $clientStatus) {
    Get-Content -LiteralPath $clientStatus -Encoding UTF8
    Write-Host ('Updated: ' + (Get-Item -LiteralPath $clientStatus).LastWriteTime)
} else {
    Write-Host 'No client status in this user profile'
}
Write-Host '=== DISPLAY ADAPTER ==='
Get-CimInstance Win32_VideoController |
    Format-List Name, DriverVersion, CurrentHorizontalResolution, CurrentVerticalResolution
Write-Host '=== LAST DISPLAY REQUEST ==='
$displayStatus = Join-Path $env:LOCALAPPDATA 'VeloxDisplay-status.txt'
if (Test-Path -LiteralPath $displayStatus) {
    Get-Content -LiteralPath $displayStatus -Encoding UTF8
    Write-Host ('Updated: ' + (Get-Item -LiteralPath $displayStatus).LastWriteTime)
} else {
    Write-Host 'No display request reached this user profile yet'
}
Write-Host '=== VIRTIO SERIAL DRIVER ==='
Get-CimInstance Win32_SystemDriver -Filter "Name='VirtioSerial'" |
    Format-List Name, State, Status
Write-Host 'Screenshot this window if the host still reports waiting.'
