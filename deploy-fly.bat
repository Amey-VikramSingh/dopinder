@echo off
rem One-click deploy to Fly.io: installs flyctl if needed, signs in (browser),
rem pushes the code to GitHub, creates the app and its volume, sets the
rem secrets and deploys. Safe to run again: steps already done are skipped.
rem Secrets are read from your saved Windows variables (setx) or typed here,
rem in your own terminal. They are never written to any file.
setlocal
cd /d "%~dp0"
set APP=dopinder-amey
set REGION=bom

rem --- 1. flyctl
set FLY=fly
where fly >nul 2>&1 || (
  if exist "%USERPROFILE%\.fly\bin\flyctl.exe" (
    set "FLY=%USERPROFILE%\.fly\bin\flyctl.exe"
  ) else (
    echo Installing flyctl...
    powershell -NoProfile -ExecutionPolicy Bypass -Command "iwr https://fly.io/install.ps1 -useb | iex"
    set "FLY=%USERPROFILE%\.fly\bin\flyctl.exe"
  )
)

rem --- 2. Sign in to Fly (a browser window opens the first time)
"%FLY%" auth whoami >nul 2>&1 || "%FLY%" auth login
"%FLY%" auth whoami >nul 2>&1 || (echo Not signed in to Fly. & goto fail)

rem --- 3. Code to GitHub (your GitHub login may pop up)
echo.
echo Pushing the code to GitHub...
git push -u origin master || (echo Push failed. & goto fail)

rem --- 4. The app and its volume (skipped if they exist)
"%FLY%" status -a %APP% >nul 2>&1 && goto have_app
echo.
echo Creating the app %APP%...
"%FLY%" launch --copy-config --no-deploy --name %APP% --region %REGION% || (
  echo.
  echo Could not create %APP%. If the name is taken, change "app" in fly.toml
  echo and APP at the top of this file to another name, then run this again.
  goto fail
)
:have_app
"%FLY%" volumes list -a %APP% 2>nul | findstr /c:"dopinder_data" >nul || (
  echo Creating the 1 GB volume...
  "%FLY%" volumes create dopinder_data --size 1 --region %REGION% -a %APP% --yes || goto fail
)

rem --- 5. Secrets: from saved variables, or typed here
if "%GEMINI_API_KEY%"=="" set /p GEMINI_API_KEY=Paste your Gemini API key: 
if "%CODING_COACH_BOT_TOKEN%"=="" set /p CODING_COACH_BOT_TOKEN=Paste the coach bot token from BotFather: 
if "%GITHUB_PUSH_TOKEN%"=="" (
  echo.
  echo The server needs a GitHub token to update the user count on GitHub.
  echo A page opens: Repository access = Only select repositories = dopinder,
  echo Permissions = Contents: Read and write. Generate it and copy it.
  start "" "https://github.com/settings/personal-access-tokens/new"
  set /p GITHUB_PUSH_TOKEN=Paste the GitHub token here (or press Enter to skip the count): 
)
set SECRETS=GEMINI_API_KEY=%GEMINI_API_KEY% CODING_COACH_BOT_TOKEN=%CODING_COACH_BOT_TOKEN%
if not "%GITHUB_PUSH_TOKEN%"=="" set SECRETS=%SECRETS% GITHUB_PUSH_TOKEN=%GITHUB_PUSH_TOKEN%
"%FLY%" secrets set %SECRETS% -a %APP% --stage >nul || (echo Could not save the secrets. & goto fail)
set SECRETS=
echo Secrets saved on Fly.

rem --- 6. Deploy (the build runs on Fly's servers; takes a few minutes)
echo.
echo Deploying...
"%FLY%" deploy -a %APP% --ha=false || goto fail

echo.
echo ============================================================
echo  Live: https://%APP%.fly.dev
echo  The coach now runs on Fly: do NOT also run start-coach.bat,
echo  or the bot will fight with itself.
echo ============================================================
pause
exit /b 0

:fail
echo.
echo Stopped. Copy the lines above and send them to me.
pause
exit /b 1
