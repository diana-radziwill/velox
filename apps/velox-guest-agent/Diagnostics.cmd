@echo off
setlocal
set "VELOX_SCRIPT=%~dp0diagnostics.ps1"
powershell.exe -NoProfile -Command "Start-Process powershell.exe -Verb RunAs -Wait -ArgumentList ('-NoProfile -NoExit -ExecutionPolicy Bypass -File ' + [char]34 + $env:VELOX_SCRIPT + [char]34)"
