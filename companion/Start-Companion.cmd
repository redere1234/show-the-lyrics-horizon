@echo off
rem Show the Lyrics Horizon: companion de YouTube. Deja esta ventana abierta mientras lo uses.
setlocal
where node >nul 2>nul
if errorlevel 1 (
  echo Necesitas Node.js 20 o mas nuevo: https://nodejs.org/
  echo O en PowerShell: winget install OpenJS.NodeJS.LTS
  pause
  exit /b 1
)
node "%~dp0server.mjs" "%APPDATA%\horizon\horizon-mod-data\musica" --open
pause
