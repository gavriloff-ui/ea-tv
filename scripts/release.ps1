# Выпуск релиза EA-TV: сборка + публикация на GitHub Releases.
#
# Использование (из корня репозитория):
#   .\scripts\release.ps1 -Version 0.7.0
#
# Что делает: cargo build --release, проверяет, что оба exe собраны,
# создаёт тег vX.Y.Z и GitHub Release с артефактами ea-tv-server.exe /
# ea-tv-player.exe (их скачивает сервер — хаб обновлений, и плееры — с сервера).
#
# Требования: cargo, git, gh (GitHub CLI, авторизован). Версию в Cargo.toml
# и CHANGELOG скрипт НЕ меняет — это делается до запуска (см. PLAN.md).

param(
    [Parameter(Mandatory = $true)]
    [string]$Version
)

$ErrorActionPreference = "Stop"
$repo = Split-Path $PSScriptRoot -Parent
Set-Location $repo

if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Версия должна быть вида X.Y.Z (получено: $Version)"
}
$tag = "v$Version"

# --- проверка, что всё закоммичено и ветка на месте ---
$status = git status --porcelain
if ($status) {
    throw "Есть незакоммиченные изменения — сначала сделайте коммит:`n$status"
}
$existing = git tag --list $tag
if ($existing) {
    throw "Тег $tag уже существует"
}

# --- сборка ---
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build --release упал (код $LASTEXITCODE)" }
$serverExe = Join-Path $repo "target\release\ea-tv-server.exe"
$playerExe = Join-Path $repo "target\release\ea-tv-player.exe"
foreach ($exe in @($serverExe, $playerExe)) {
    if (-not (Test-Path $exe)) { throw "не найден артефакт: $exe" }
    Write-Host ("Артефакт: {0} ({1:N1} MiB)" -f $exe, ((Get-Item $exe).Length / 1MB))
}

# --- версия в сборке должна совпадать с аргументом ---
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
$cargoVer = (Get-Content (Join-Path $repo "Cargo.toml") -Raw)
if ($cargoVer -notmatch "version\s*=\s*`"$([regex]::Escape($Version))`"") {
    throw "В корневом Cargo.toml версия не $Version — сначала bump и коммит"
}

# --- тег + release ---
Write-Host "Создаю тег $tag и GitHub Release..."
git tag $tag
git push origin HEAD
git push origin $tag

$notes = "Автоматическая сборка EA-TV $tag. Артефакты: ea-tv-server.exe, ea-tv-player.exe."
gh release create $tag $serverExe $playerExe --title "EA-TV $tag" --notes $notes --latest
if ($LASTEXITCODE -ne 0) { throw "gh release create упал (код $LASTEXITCODE)" }

Write-Host "Релиз $tag опубликован: https://github.com/gavriloff-ui/ea-tv/releases/tag/$tag"