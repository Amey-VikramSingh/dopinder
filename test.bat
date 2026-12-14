@echo off
rem Builds Dopinder and runs all tests. Results go to test-output.txt.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\test.ps1"
echo.
pause
