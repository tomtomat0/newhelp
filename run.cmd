@echo off
rem Double-click to build NewHelp for use in the local network.
rem Extra arguments are passed on, e.g.:  run.cmd -SkipBuild
cd /d "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\start-local.ps1" %*
pause
