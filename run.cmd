@echo off
rem Double-click to build and run RemoteHelp locally (relay + supporter setup).
rem Extra arguments are passed on, e.g.:  run.cmd -Port 9000 -Name Tom
cd /d "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\start-local.ps1" %*
pause
