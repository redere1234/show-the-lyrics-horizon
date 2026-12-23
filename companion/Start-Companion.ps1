param([string]$ModData = (Join-Path $env:APPDATA 'horizon\horizon-mod-data\musica'))
$ErrorActionPreference = 'Stop'
$runtime = Get-Command node.exe -ErrorAction SilentlyContinue
if (!$runtime) {
    Write-Host 'Necesitas Node.js 20 o mas nuevo: https://nodejs.org/ (o: winget install OpenJS.NodeJS.LTS)'
    exit 1
}
& $runtime.Source (Join-Path $PSScriptRoot 'server.mjs') $ModData --open
