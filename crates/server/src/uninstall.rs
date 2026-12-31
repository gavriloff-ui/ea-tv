//! GET /api/uninstaller — скрипт полного удаления плеера с ТВ-ПК (этап 16).
//!
//! Для циклов тестовой установки: «чистая установка» невозможна, если на ПК
//! остаются задачи планировщика, Run-ключ, каталог плеера с config.json
//! (device_id) и WebView2 Runtime. Скрипт удаляет все следы:
//!
//!   1. процесс плеера и каталог `%LOCALAPPDATA%\ea-tv-player` (exe,
//!      config.json, кэш, метка жизни);
//!   2. задачи планировщика `EA-TV-Watchdog`, `EA-TV-Daily-Restart`,
//!      `EA-TV-Wake` и запасной автозапуск Run-ключом HKCU (значение EA-TV);
//!   3. WebView2 Runtime (если не задан ключ `-KeepRuntime`): тихое удаление
//!      через `SilentUninstall` из реестра EdgeUpdate (клиентский ключ
//!      `{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}`, HKLM/HKCU), запасной
//!      вариант - `Installer\setup.exe --uninstall --msedgewebview
//!      --force-uninstall` из каталога установки (per-user - LOCALAPPDATA,
//!      per-machine - Program Files c `--system-level`); контроль - по `pv`
//!      в реестре;
//!   4. кэшированный инсталлятор Runtime в `%TEMP%` (~295 МБ);
//!   5. запись устройства на сервере (`DELETE /api/devices/{device_id}`,
//!      best-effort: адрес и device_id читаются из config.json до удаления;
//!      старый сервер может эндпоинт не понимать - тогда удалите вручную).
//!
//! Формат файла тот же, что у launcher'а (installer.rs): .ps1, UTF-8 с BOM
//! (PS 5.1 читает кириллицу только с BOM), CRLF, вывод через Write-Host без
//! слоя кодовых страниц. Адрес сервера не вшивается: uninstaller берёт его из
//! config.json на месте. Запуск: ПКМ -> «Запустить с помощью PowerShell».

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

/// GET /api/uninstaller — скачать скрипт удаления плеера.
pub async fn handler() -> impl IntoResponse {
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"ea-tv-uninstaller.ps1\"",
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(uninstaller()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Сгенерировать текст скрипта удаления. UTF-8 с BOM и CRLF (см. installer.rs).
fn uninstaller() -> String {
    let crlf = PS1_TEMPLATE.replace('\n', "\r\n");
    format!("\u{FEFF}{crlf}")
}

const PS1_TEMPLATE: &str = r#"# ============================================================
#  EA-TV - удаление клиентского плеера с ТВ-ПК (сгенерирован сервером).
#  Запуск: ПКМ по файлу -> «Запустить с помощью PowerShell».
#  Ключ -KeepRuntime: оставить WebView2 Runtime (по умолчанию удаляется).
# ============================================================
param([switch]$KeepRuntime)
$ErrorActionPreference = 'Stop'

# Сравнение двух точечных версий: 1 если A > B, -1 если A < B, 0 если равны.
# Компоненты, не распознанные как целые числа, считаются нулём.
function Compare-VersionStrings {
    param([string]$A, [string]$B)
    $pa = $A.Split('.')
    $pb = $B.Split('.')
    $n = [Math]::Max($pa.Count, $pb.Count)
    for ($i = 0; $i -lt $n; $i++) {
        $x = 0; $y = 0
        if ($i -lt $pa.Count) { [void][int]::TryParse($pa[$i], [ref]$x) }
        if ($i -lt $pb.Count) { [void][int]::TryParse($pb[$i], [ref]$y) }
        if ($x -gt $y) { return 1 }
        if ($x -lt $y) { return -1 }
    }
    return 0
}

# Версия установленного WebView2 Runtime: максимум pv из реестра
# (per-machine - HKLM, на 64-битных под WOW6432Node; per-user - HKCU).
# pv = 0.0.0.0 или пусто = Runtime не установлен.
function Get-Wv2InstalledVersion {
    $guid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    $paths = @(
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$guid",
        "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$guid",
        "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$guid"
    )
    $best = $null
    foreach ($p in $paths) {
        if (-not (Test-Path $p)) { continue }
        $pv = (Get-ItemProperty -Path $p -Name pv -ErrorAction SilentlyContinue).pv
        if (-not $pv -or $pv -eq '0.0.0.0') { continue }
        if (-not $best -or (Compare-VersionStrings $pv $best) -gt 0) { $best = $pv }
    }
    $best
}

# ============================================================
#  Удаление. Адрес сервера и device_id читаем из config.json
#  ДО удаления каталога - чтобы снести запись устройства на сервере.
# ============================================================
try {
    Write-Host '=== EA-TV - удаление плеера с ТВ-ПК ==='
    Write-Host ''

    $cfgPath = Join-Path $env:LOCALAPPDATA 'ea-tv-player\config.json'
    $cfgServer = $null
    $cfgDeviceId = $null
    if (Test-Path $cfgPath) {
        try {
            $cfg = Get-Content -Raw -Path $cfgPath | ConvertFrom-Json
            $cfgServer = [string]$cfg.server
            $cfgDeviceId = [string]$cfg.device_id
        } catch {
            Write-Host "Замечание: не удалось прочитать config.json: $($_.Exception.Message)" -ForegroundColor Yellow
        }
    }

    # Задачи планировщика - удаляем первыми: watchdog (раз в минуту) не должен
    # успеть перезапустить плеер, пока мы его удаляем.
    if (Get-Command Get-ScheduledTask -ErrorAction SilentlyContinue) {
        foreach ($task in @('EA-TV-Watchdog', 'EA-TV-Daily-Restart', 'EA-TV-Wake')) {
            if (Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue) {
                Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
                Write-Host "Задача удалена: $task"
            }
        }
    }

    # Запасной автозапуск Run-ключом HKCU (старые версии плеера).
    # Имя значения содержит дефис (EA-TV) - обращение только через кавычки:
    # .EA-TV без них парсер читает как «.EA минус TV».
    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $runVal = (Get-ItemProperty -Path $runKey -Name EA-TV -ErrorAction SilentlyContinue).'EA-TV'
    if ($runVal) {
        Remove-ItemProperty -Path $runKey -Name EA-TV -ErrorAction SilentlyContinue
        Write-Host 'Run-ключ удалён: HKCU\Software\Microsoft\Windows\CurrentVersion\Run\EA-TV'
    }

    # Процесс плеера (если запущен) - ОСТАНОВКА ДО удаления записи с сервера:
    # heartbeat идёт каждые ~5 секунд и после DELETE тут же перерегистрировал
    # бы устройство (гонка: запись вернулась бы на дашборд).
    $proc = Get-Process ea-tv-player -ErrorAction SilentlyContinue
    if ($proc) {
        Write-Host 'Останавливаю работающий плеер...'
        $proc | Stop-Process -Force
        $proc | Wait-Process -Timeout 5 -ErrorAction SilentlyContinue
    }

    # Запись устройства на сервере (best-effort: старый сервер эндпоинт не
    # понимает, либо сервер недоступен - тогда удаляем на дашборде вручную).
    if ($cfgServer -and $cfgDeviceId) {
        try {
            Invoke-RestMethod -Uri "$($cfgServer.TrimEnd('/'))/api/devices/$cfgDeviceId" -Method Delete -TimeoutSec 15 | Out-Null
            Write-Host "Запись устройства удалена с сервера ($cfgDeviceId)."
        } catch {
            Write-Host 'Замечание: не удалось удалить запись устройства с сервера (старая версия сервера или сервер недоступен).' -ForegroundColor Yellow
            Write-Host "- удалите устройство на дашборде вручную: $($_.Exception.Message)" -ForegroundColor Yellow
        }
    } else {
        Write-Host 'config.json (или device_id/server в нём) не найден - удаление записи с сервера пропущено.' -ForegroundColor Yellow
        Write-Host '- если устройство видно на дашборде, удалите его вручную.' -ForegroundColor Yellow
    }

    # Каталог плеера: exe, config.json, кэш, метка жизни.
    $dir = Join-Path $env:LOCALAPPDATA 'ea-tv-player'
    if (Test-Path $dir) {
        Remove-Item -Recurse -Force -Path $dir -ErrorAction SilentlyContinue
        if (Test-Path $dir) {
            throw "Не удалось удалить $dir (плеер, возможно, всё ещё работает - закройте его и повторите)"
        }
        Write-Host "Каталог удалён: $dir"
    } else {
        Write-Host "Каталога $dir нет - удалять нечего."
    }

    # Кэшированный инсталлятор Runtime в %TEMP% (около 295 МБ).
    foreach ($f in @('MicrosoftEdgeWebView2RuntimeInstallerX64.exe', 'MicrosoftEdgeWebView2RuntimeInstallerX64.exe.part')) {
        $tmpFile = Join-Path $env:TEMP $f
        if (Test-Path $tmpFile) {
            Remove-Item -Force -Path $tmpFile -ErrorAction SilentlyContinue
            Write-Host "Кэшированный инсталлятор удалён: $tmpFile"
        }
    }

    # WebView2 Runtime (если не задан -KeepRuntime). Плеер ставился per-user
    # без elevation, но Runtime может быть и per-machine - пробуем способы
    # по очереди, контроль - по реестру (pv).
    if ($KeepRuntime) {
        Write-Host 'WebView2 Runtime оставлен (-KeepRuntime).'
    } else {
        $ver = Get-Wv2InstalledVersion
        if (-not $ver) {
            Write-Host 'WebView2 Runtime не установлен - удалять нечего.'
        } else {
            Write-Host "Удаляю WebView2 Runtime $ver..."

            # Способы удаления: сначала SilentUninstall из реестра EdgeUpdate
            # (если есть), затем setup.exe из каталога установки.
            $attempts = @()
            $guid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
            foreach ($key in @(
                "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$guid",
                "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$guid",
                "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$guid"
            )) {
                $su = (Get-ItemProperty -Path $key -Name SilentUninstall -ErrorAction SilentlyContinue).SilentUninstall
                if ($su) { $attempts += @{ Type = 'cmd'; Cmd = [string]$su } }
            }
            $userRoot = Join-Path $env:LOCALAPPDATA 'Microsoft\EdgeWebView\Application'
            $roots = @($userRoot)
            if (${env:ProgramFiles(x86)}) { $roots += (Join-Path ${env:ProgramFiles(x86)} 'Microsoft\EdgeWebView\Application') }
            if ($env:ProgramFiles) { $roots += (Join-Path $env:ProgramFiles 'Microsoft\EdgeWebView\Application') }
            foreach ($root in $roots) {
                if (-not (Test-Path $root)) { continue }
                Get-ChildItem -Path $root -Directory -ErrorAction SilentlyContinue | ForEach-Object {
                    $setup = Join-Path $_.FullName 'Installer\setup.exe'
                    if (-not (Test-Path $setup)) { return }
                    $sw = @('--uninstall', '--msedgewebview', '--force-uninstall')
                    # --system-level - только для машинной установки (Program Files).
                    if ($root -ne $userRoot) { $sw = @('--system-level') + $sw }
                    $attempts += @{ Type = 'exe'; Exe = $setup; Args = $sw }
                }
            }

            $removed = $false
            foreach ($a in $attempts) {
                if ($removed) { break }
                try {
                    if ($a.Type -eq 'cmd') {
                        Write-Host '- способ: SilentUninstall (реестр EdgeUpdate)'
                        # Полная командная строка - через cmd /c; удвоенные
                        # кавычки сохраняют кавычки внутри команды.
                        $proc = Start-Process -FilePath $env:ComSpec -ArgumentList '/c', "`"$($a.Cmd)`"" -NoNewWindow -Wait -PassThru
                    } else {
                        Write-Host "- способ: $($a.Exe) $($a.Args -join ' ')"
                        $proc = Start-Process -FilePath $a.Exe -ArgumentList $a.Args -NoNewWindow -Wait -PassThru
                    }
                    # Ждём очистки реестра (до 60 секунд).
                    for ($i = 0; $i -lt 12 -and -not $removed; $i++) {
                        if (-not (Get-Wv2InstalledVersion)) { $removed = $true; break }
                        Start-Sleep -Seconds 5
                    }
                    if (-not $removed) {
                        Write-Host "  завершился с кодом $($proc.ExitCode), Runtime всё ещё в реестре" -ForegroundColor Yellow
                    }
                } catch {
                    Write-Host "  не удалось: $($_.Exception.Message)" -ForegroundColor Yellow
                }
            }
            if ($removed) {
                Write-Host "WebView2 Runtime $ver удалён."
            } else {
                Write-Host 'ВНИМАНИЕ: не удалось удалить WebView2 Runtime.' -ForegroundColor Yellow
                Write-Host '- он может использоваться другим приложением (Edge, Office); перезагрузите ПК и повторите удаление.' -ForegroundColor Yellow
            }
        }
    }

    Write-Host ''
    Write-Host 'Готово. Плеер и его следы удалены с этого ПК.'
    Write-Host 'Для чистой установки скачайте launcher на дашборде («Скачать плеер») и запустите его.'
} catch {
    Write-Host ''
    Write-Host "Ошибка: $($_.Exception.Message)" -ForegroundColor Red
}
Write-Host ''
Read-Host 'Нажмите Enter, чтобы закрыть окно'
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstaller_is_ps1_with_utf8_bom() {
        let text = uninstaller();
        // UTF-8 BOM: PowerShell 5.1 читает кириллицу в скрипте только с ним
        // (без BOM файл трактуется как ANSI).
        assert!(text.starts_with('\u{FEFF}'));
        // CRLF-переводы строк.
        assert!(text.contains("\r\n"));
        // Чистый .ps1: без слоя кодовых страниц (см. соглашение installer.rs).
        assert!(!text.contains("chcp"));
        assert!(!text.contains("OutputEncoding"));
        // Символов, отсутствующих в CP866, в шаблоне нет (длинное тире).
        assert!(!text.contains('\u{2014}'));
        // Скрипт исполняется и завершается явным ожиданием нажатия.
        assert!(text.contains("$ErrorActionPreference"));
        assert!(text.contains("Read-Host"));
        // Ключ -KeepRuntime оставляет Runtime.
        assert!(text.contains("param([switch]$KeepRuntime)"));
        // Все следы автозапуска: задачи планировщика и Run-ключ HKCU.
        assert!(text.contains("EA-TV-Watchdog"));
        assert!(text.contains("EA-TV-Daily-Restart"));
        assert!(text.contains("EA-TV-Wake"));
        assert!(text.contains("CurrentVersion\\Run"));
        // Каталог плеера и кэшированный инсталлятор Runtime.
        assert!(text.contains("ea-tv-player"));
        assert!(text.contains("MicrosoftEdgeWebView2RuntimeInstallerX64.exe"));
        // WebView2 Runtime: GUID Evergreen, SilentUninstall из реестра,
        // setup.exe с аргументами тихого удаления (per-user и per-machine).
        assert!(text.contains("F3017226-FE2A-4295-8BDF-00C3A9A7E4C5"));
        assert!(text.contains("SilentUninstall"));
        assert!(text.contains("--force-uninstall"));
        assert!(text.contains("--system-level"));
        // Контроль удаления по реестру (pv) и best-effort удаление записи
        // устройства на сервере (адрес и device_id из config.json).
        assert!(text.contains("Get-Wv2InstalledVersion"));
        assert!(text.contains("/api/devices/"));
        assert!(text.contains("config.json"));
    }
}