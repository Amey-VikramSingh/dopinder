@echo off
rem Uploads this folder's commits to GitHub. A GitHub sign-in window may open.
cd /d "%~dp0"
git push -u origin master && echo. && echo Done: https://github.com/Amey-VikramSingh/dopinder
pause
