@echo off
rem Starts the demo client agent: chat page at http://localhost:8090,
rem and optionally a Telegram bot. Close this window to stop it.
cd /d "%~dp0"

echo Building agentkit (the first time takes a few minutes)...
cargo build -q -p agentkit
if errorlevel 1 (
  echo.
  echo Build failed. Run test.bat to see what is wrong.
  pause
  exit /b 1
)

rem Client projects live in clients\ (kept out of git: they hold client data).
if not exist clients\demo (
  if not exist clients mkdir clients
  target\debug\agentkit.exe new clients\demo
)

target\debug\agentkit.exe check -p clients\demo
if errorlevel 1 (
  echo.
  echo Fix the problems above in clients\demo, then run this again.
  pause
  exit /b 1
)

set TELEGRAM=
choice /c yn /n /t 20 /d n /m "Also answer Telegram messages? [y/N, no after 20 s] "
if errorlevel 2 goto serve

reg query HKCU\Environment /v TELEGRAM_BOT_TOKEN >nul 2>&1
if not errorlevel 1 goto have_token
if defined TELEGRAM_BOT_TOKEN goto have_token
echo.
echo In Telegram, message @BotFather, send /newbot, pick a name,
echo and it gives you a token like 123456:ABC-DEF...
set /p BOT=Paste the bot token here and press Enter: 
if "%BOT%"=="" goto serve
setx TELEGRAM_BOT_TOKEN "%BOT%" >nul
set TELEGRAM_BOT_TOKEN=%BOT%
set BOT=
echo Saved. You won't be asked again.
:have_token
set TELEGRAM=--telegram desk

:serve
echo.
echo Opening http://localhost:8090 ...
start "" cmd /c "timeout /t 3 >nul & start http://localhost:8090"
target\debug\agentkit.exe serve -p clients\demo %TELEGRAM%
echo.
pause
