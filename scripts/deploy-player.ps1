# Развёртывание плеера EA-TV на ПК с ТВ.
#
# Использование (запустить на ТВ-ПК):
#   .\deploy-player.ps1 -Server http://192.168.1.10:8080
#   .\deploy-player.ps1 -Server http://192.168.1.10:8080 -InstallDir D:\EA-TV
#
# Что делает: копирует ea-tv-player.exe в каталог установки, прописывает server
# в config.json (device_id сохраняется, если плеер уже запускался), включает
# автозапуск (HKCU Run) и запускает плеер.

param(
    [Parameter(Mandatory = $true)]
    [string]$Server,

    [string]$InstallDir = "$env:LOCALAPPDATA\EA-TV",

    # Откуда брать ea-tv-player.exe (по умолчанию — сборка из этого репозитория).
    [string]$FromExe = ""
)

$ErrorActionPreference = "Stop"

if ($Server -notmatch '^https?://') {
    throw "Адрес сервера должен начинаться с http:// или https:// (получено: $Server)"
}

# Где искать ea-tv-player.exe: аргумент, затем release-, затем debug-сборка.
if (-not $FromExe) {
    $repo = Split-Path $PSScriptRoot -Parent
    $FromExe = Join-Path $repo "target\release\ea-tv-player.exe"
    if (-not (Test-Path $FromExe)) {
        $FromExe = Join-Path $repo "target\debug\ea-tv-player.exe"
    }
    if (-not (Test-Path $FromExe)) {
        throw "ea-tv-player.exe не найден: сначала выполните cargo build --release"
    }
}
if (-not (Test-Path $FromExe)) {
    throw "ea-tv-player.exe не найден: $FromExe"
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$dest = Join-Path $InstallDir "ea-tv-player.exe"
Copy-Item $FromExe $dest -Force
Write-Host "Скопировано: $FromExe -> $dest"

# config.json: обновляем server, остальное (device_id, video) сохраняем.
$cfgPath = Join-Path $InstallDir "config.json"
$cfg = $null
if (Test-Path $cfgPath) {
    try { $cfg = Get-Content $cfgPath -Raw | ConvertFrom-Json } catch { $cfg = $null }
}
if (-not $cfg) { $cfg = [pscustomobject]@{ } }
$cfg | Add-Member -Force -NotePropertyName server -NotePropertyValue $Server
# Без BOM — serde_json в плеере его не принимает.
[System.IO.File]::WriteAllText($cfgPath, ($cfg | ConvertTo-Json -Compress))
Write-Host "Конфиг: $cfgPath (server=$Server)"

# Автозапуск: --autostart читает config.json рядом с exe и пишет команду в HKCU Run.
& $dest --autostart
if ($LASTEXITCODE -ne 0) { throw "не удалось включить автозапуск (код $($LASTEXITCODE))" }

Write-Host "Запускаю плеер..."
Start-Process $dest
Write-Host "Готово. Плеер установится на дашборде в течение ~5 секунд."
