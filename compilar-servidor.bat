@echo off
rem Show the Lyrics Horizon: el .hmod para el servidor dedicado (side = "server").
cd /d "%~dp0"
powershell -NoProfile -Command "(Get-Content horizon-mod.toml) -replace '^side = .*$','side = \"server\"' | Set-Content horizon-mod.toml; (Get-Content Cargo.toml) -replace '^default = .*$','default = [\"servidor-dedicado\"]' | Set-Content Cargo.toml"
cargo horizon-mod build --wasm
set RESULTADO=%errorlevel%
if %RESULTADO%==0 cargo horizon-mod check target/horizon-mod/musica.hmod
if %errorlevel% neq 0 set RESULTADO=1
if %RESULTADO%==0 copy /y target\horizon-mod\musica.hmod musica-servidor.hmod >nul
rem Deja el proyecto otra vez en modo cliente.
powershell -NoProfile -Command "(Get-Content horizon-mod.toml) -replace '^side = .*$','side = \"client\"' | Set-Content horizon-mod.toml; (Get-Content Cargo.toml) -replace '^default = .*$','default = []' | Set-Content Cargo.toml"
echo.
if %RESULTADO%==0 (echo Listo: musica-servidor.hmod ^(solo para el servidor dedicado^)) else (echo La compilacion fallo. Copia lo de arriba y mandamelo.)
pause
exit /b %RESULTADO%
