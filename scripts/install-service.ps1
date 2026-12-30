# Установка сервера EA-TV как службы Windows (обёртка WinSW 2.15).
#
# Запуск из PowerShell ОТ АДМИНИСТРАТОРА (из корня репозитория или из любого каталога):
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\install-service.ps1
#   powershell -ExecutionPolicy Bypass -File .\scripts\install-service.ps1 -ExePath C:\build\ea-tv-server.exe
#   powershell -ExecutionPolicy Bypass -File .\scripts\install-service.ps1 -InstallDir D:\ea-tv -Port 8080
#   powershell -ExecutionPolicy Bypass -File .\scripts\install-service.ps1 -Uninstall
#   powershell -ExecutionPolicy Bypass -File .\scripts\install-service.ps1 -PrintConfig   # отладка: только XML
#
# Что делает:
#   1. копирует ea-tv-server.exe и обёртку WinSW (скачивается один раз) в каталог установки;
#   2. пишет ea-tv-service.xml: автозапуск (Automatic), перезапуск при отказе процесса
#      (~10 c, <onfailure action="restart">), переменные EA_TV_SERVICE=1,
#      EA_TV_DATA=<InstallDir>\data, EA_TV_ADDR=0.0.0.0:<Port>, ротация логов обёртки;
#   3. регистрирует службу (WinSW install) и правило брандмауэра на порт;
#   4. запускает службу и ждёт ответа /api/version (до 15 c).
#
# Имя обёртки — ea-tv-service.exe, конфиг — ea-tv-service.xml (WinSW ищет XML по
# имени своего exe). Обслуживание: Get-Service ea-tv-server / Restart-Service /
# Stop-Service. Логи: <InstallDir>\logs (обёртка) и <InstallDir>\data\logs (сервер,
# суточная ротация). Обновление сервера: сервер сам подменяет exe и выходит с кодом
# 1001 — служба поднимает новый exe (служебный режим EA_TV_SERVICE=1; см.
# crates/server/src/update.rs).
#
# Удаление: -Uninstall останавливает и удаляет службу, снимает правило
# брандмауэра; каталог установки (включая data\) НЕ трогает.

param(
    [string]$ExePath,                       # источник ea-tv-server.exe (по умолчанию: ..\target\release\)
    [string]$InstallDir = "C:\ea-tv",       # каталог установки
    [int]$Port = 8080,                      # порт сервера: правило брандмауэра + EA_TV_ADDR
    [string]$ServiceName = "ea-tv-server",  # id службы в SCM
    [string]$WinSWUrl = "https://github.com/winsw/winsw/releases/download/v2.15.0/WinSW-x64.exe",
    [switch]$Uninstall,
    [switch]$PrintConfig
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($id)
    $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function ConvertTo-XmlText([string]$s) {
    $s.Replace('&', '&amp;').Replace('<', '&lt;').Replace('>', '&gt;').Replace('"', '&quot;')
}

# Конфиг WinSW. Пути — абсолютные (env-значения WinSW не раскрывает как %BASE%).
function New-WinSWConfig {
    param([string]$Dir, [int]$Port, [string]$ServiceName)
    $exe = Join-Path $Dir 'ea-tv-server.exe'
    $data = Join-Path $Dir 'data'
    $logs = Join-Path $Dir 'logs'
    @"
<service>
  <id>$(ConvertTo-XmlText $ServiceName)</id>
  <name>EA-TV Server</name>
  <description>EA-TV — медиа-сервер: панель, API, раздача видео. Самообновление с GitHub Releases.</description>
  <executable>$(ConvertTo-XmlText $exe)</executable>
  <workingdirectory>$(ConvertTo-XmlText $Dir)</workingdirectory>
  <startmode>Automatic</startmode>
  <env name="EA_TV_SERVICE" value="1" />
  <env name="EA_TV_DATA" value="$(ConvertTo-XmlText $data)" />
  <env name="EA_TV_ADDR" value="0.0.0.0:$Port" />
  <onfailure action="restart" delay="10 sec" />
  <resetfailure>1 hour</resetfailure>
  <stoptimeout>15 sec</stoptimeout>
  <logpath>$(ConvertTo-XmlText $logs)</logpath>
  <log mode="roll-by-size">
    <sizeThreshold>10240</sizeThreshold>
    <keepFiles>8</keepFiles>
  </log>
</service>
"@
}

if ($ServiceName -notmatch '^[A-Za-z0-9_.-]+$') {
    throw "Недопустимое имя службы: $ServiceName"
}
if ($Port -lt 1 -or $Port -gt 65535) {
    throw "Некорректный порт: $Port"
}

# --- отладка: напечатать сгенерированный конфиг и выйти ---
if ($PrintConfig) {
    New-WinSWConfig -Dir $InstallDir -Port $Port -ServiceName $ServiceName
    exit 0
}

if ([System.Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    throw "Установка службы работает только на Windows"
}
if (-not (Test-Admin)) {
    throw "Нужны права администратора — запустите PowerShell от администратора"
}

$ruleName = "EA-TV Server ($Port)"

# --- удаление ---
if ($Uninstall) {
    $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if ($svc) {
        if ($svc.Status -ne 'Stopped') {
            Write-Host "Останавливаю службу $ServiceName..."
            Stop-Service -Name $ServiceName -Force
        }
        $winsw = Join-Path $InstallDir 'ea-tv-service.exe'
        if (Test-Path $winsw) {
            & $winsw uninstall
            if ($LASTEXITCODE -ne 0) { throw "WinSW uninstall упал (код $LASTEXITCODE)" }
        } else {
            sc.exe delete $ServiceName | Out-Null
            Write-Host "Обёртка не найдена — служба удалена через sc delete"
        }
    } else {
        Write-Host "Служба $ServiceName не установлена — удалять нечего"
    }
    if (Get-NetFirewallRule -DisplayName $ruleName -ErrorAction SilentlyContinue) {
        Remove-NetFirewallRule -DisplayName $ruleName
        Write-Host "Правило брандмауэра удалено: $ruleName"
    }
    Write-Host "Готово. Каталог $InstallDir (включая data\) не тронут — удалите вручную, если не нужен."
    exit 0
}

# --- установка ---
$svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($svc) {
    throw "Служба $ServiceName уже установлена. Сначала удалите: .\scripts\install-service.ps1 -Uninstall"
}

# Источник exe: аргумент или локальная сборка рядом со скриптом.
if (-not $ExePath) {
    $repoExe = Join-Path $PSScriptRoot '..\target\release\ea-tv-server.exe'
    if (Test-Path $repoExe) { $ExePath = $repoExe }
}
if (-not $ExePath) {
    throw @"
Не найден ea-tv-server.exe. Укажите путь: -ExePath C:\путь\ea-tv-server.exe
(локальная сборка: cargo build --release; готовый файл — из GitHub Releases:
https://github.com/gavriloff-ui/ea-tv/releases)
"@
}
$ExePath = (Resolve-Path $ExePath).Path

Write-Host "Каталог установки: $InstallDir"
New-Item -ItemType Directory -Force -Path $InstallDir, (Join-Path $InstallDir 'data'), (Join-Path $InstallDir 'logs') | Out-Null
$destExe = Join-Path $InstallDir 'ea-tv-server.exe'
Copy-Item $ExePath $destExe -Force

# Обёртка WinSW (скачивается один раз).
$winsw = Join-Path $InstallDir 'ea-tv-service.exe'
if (-not (Test-Path $winsw)) {
    Write-Host "Скачиваю WinSW: $WinSWUrl"
    Invoke-WebRequest -Uri $WinSWUrl -OutFile $winsw -UseBasicParsing
}

# Конфиг службы: UTF-8 без BOM (и PS 5.1, и PS 7 пишут одинаково).
$config = Join-Path $InstallDir 'ea-tv-service.xml'
$xml = New-WinSWConfig -Dir $InstallDir -Port $Port -ServiceName $ServiceName
[System.IO.File]::WriteAllText($config, $xml, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "Конфиг: $config"

Write-Host "Регистрирую службу $ServiceName..."
& $winsw install
if ($LASTEXITCODE -ne 0) { throw "WinSW install упал (код $LASTEXITCODE)" }

# Правило брандмауэра (идемпотентно).
if (-not (Get-NetFirewallRule -DisplayName $ruleName -ErrorAction SilentlyContinue)) {
    New-NetFirewallRule -DisplayName $ruleName -Direction Inbound -LocalPort $Port -Protocol TCP -Action Allow | Out-Null
    Write-Host "Правило брандмауэра: $ruleName (вход TCP $Port)"
}

# Запуск и проверка.
Write-Host "Запускаю службу..."
Start-Service -Name $ServiceName
$version = $null
for ($i = 1; $i -le 15; $i++) {
    Start-Sleep -Seconds 1
    try {
        $version = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/version" -TimeoutSec 3
        break
    } catch {
        $version = $null
    }
}
if (-not $version) {
    throw "Сервер не ответил на /api/version за 15 секунд. Логи: $(Join-Path $InstallDir 'logs') и $(Join-Path $InstallDir 'data\logs')"
}
Write-Host @"

Готово. Служба $ServiceName работает: версия $($version.version), сборка $($version.build).
Автозапуск: при загрузке Windows; при падении процесса — перезапуск через ~10 секунд (WinSW onfailure).
Панель: http://127.0.0.1:$Port  (из LAN: http://<ip-сервера>:$Port)
Данные: $(Join-Path $InstallDir 'data') — резервная копия = копия этой папки.
"@
