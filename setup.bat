@echo off
rem One-time setup for Dopinder: installs Rust, then builds and tests.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\setup.ps1"
echo.
pause
