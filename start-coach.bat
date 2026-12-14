@echo off
rem Starts the coding coach on Telegram. Keep this window open: the LeetCode
rem Daily Challenge (08:00), the daily open-source issue (18:00) and the
rem weekly review (Sun 20:00) are sent to every user while it runs. Every
rem 6 hours the user count (numbers only) is pushed to the 'usage' branch on
rem GitHub, which the README badges show. If the PC was off at
rem 08:00, today's problem is sent as soon as you start this.
rem Every step is also written to personal\coach-log.txt (never the token
rem itself, only whether one is saved). Close the window to stop.
cd /d "%~dp0"
if not exist personal mkdir personal
set LOG=%~dp0personal\coach-log.txt
echo ==== %DATE% %TIME% ==== > "%LOG%"
echo folder: %CD%>> "%LOG%"
if exist personal\coding-coach (echo coach folder at start: yes>> "%LOG%") else (echo coach folder at start: NO>> "%LOG%")

echo Building agentkit...
echo step: build>> "%LOG%"
cargo build -q -p agentkit 2>> "%LOG%"
if errorlevel 1 (
  echo build: FAILED>> "%LOG%"
  echo.
  echo Build failed. See personal\coach-log.txt
  pause
  exit /b 1
)
echo build: ok>> "%LOG%"

rem Your coach and its practice log live in personal\ (kept out of git).
if not exist personal\coding-coach (
  echo step: new>> "%LOG%"
  target\debug\agentkit.exe new personal\coding-coach --template coding-coach >> "%LOG%" 2>&1
  echo.
  echo Created personal\coding-coach. Edit knowledge\profile.md there any time.
)

echo step: check>> "%LOG%"
target\debug\agentkit.exe check -p personal\coding-coach >> "%LOG%" 2>&1
if errorlevel 1 (
  echo check: FAILED>> "%LOG%"
  type "%LOG%"
  echo.
  echo Fix the problems above in personal\coding-coach, then run this again.
  pause
  exit /b 1
)
echo check: ok>> "%LOG%"

rem The coach gets its own Telegram bot, separate from the demo bot.
reg query HKCU\Environment /v CODING_COACH_BOT_TOKEN >nul 2>&1
if not errorlevel 1 goto have_token
if defined CODING_COACH_BOT_TOKEN goto have_token
echo step: asking for the bot token>> "%LOG%"
echo.
echo The coach needs its own Telegram bot. In Telegram, message @BotFather,
echo send /newbot, pick a name, and copy the token it gives you.
set /p BOT=Paste the bot token here and press Enter: 
if "%BOT%"=="" goto no_token
setx CODING_COACH_BOT_TOKEN "%BOT%" >nul
set CODING_COACH_BOT_TOKEN=%BOT%
set BOT=
:have_token
echo bot token: saved>> "%LOG%"

rem The coach is open to anyone who finds the bot; each person gets their own
rem logs. To make it private again, save the allowed chat ids (comma-separated):
rem   setx CODING_COACH_ALLOWED "123456789"
:serve
if defined CODING_COACH_ALLOWED (echo private to: %CODING_COACH_ALLOWED%>> "%LOG%") else (echo open to everyone>> "%LOG%")
reg query HKCU\Environment /v GEMINI_API_KEY >nul 2>&1 && (echo gemini key saved: yes>> "%LOG%") || (echo gemini key saved: NO>> "%LOG%")
echo step: serve>> "%LOG%"
echo.
echo Starting the coach. Messages and errors also go to personal\coach-log.txt
target\debug\agentkit.exe serve -p personal\coding-coach --port 8091 --telegram coach --telegram-token-var CODING_COACH_BOT_TOKEN --telegram-allowed-var CODING_COACH_ALLOWED --publish-usage https://github.com/Amey-VikramSingh/dopinder.git 2>> "%LOG%"
echo serve stopped, exit code: %ERRORLEVEL%>> "%LOG%"
echo.
echo The coach stopped. What happened:
type "%LOG%"
echo.
pause
exit /b 0

:no_token
echo bot token: NOT GIVEN>> "%LOG%"
echo No token given; stopping.
pause
exit /b 1
