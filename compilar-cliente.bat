@echo off
rem Show the Lyrics Horizon: el .hmod para los jugadores (side = "client").
cd /d "%~dp0"
powershell -NoProfile -Command "(Get-Content horizon-mod.toml) -replace '^side = .*$','side = \"client\"' | Set-Content horizon-mod.toml; (Get-Content Cargo.toml) -replace '^default = .*$','default = []' | Set-Content Cargo.toml"
cargo horizon-mod build --wasm || goto :fallo
cargo horizon-mod check target/horizon-mod/musica.hmod || goto :fallo
copy /y target\horizon-mod\musica.hmod musica-cliente.hmod >nul
echo.
echo Listo: musica-cliente.hmod (para tu Minecraft y el de los jugadores)
pause
exit /b 0
:fallo
echo.
echo La compilacion fallo. Copia lo de arriba y mandamelo.
pause
exit /b 1
