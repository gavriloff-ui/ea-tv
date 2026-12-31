//! GET /api/installer — launcher установки клиентского плеера (этап 12).
//!
//! Сервер генерирует `.ps1`-файл (чистый PowerShell, UTF-8 с BOM — так
//! PowerShell 5.1 читает кириллицу в скрипте). Запуск на чистом ТВ-ПК:
//! ПКМ по файлу → «Запустить с помощью PowerShell» (встроенное меню
//! ставит ExecutionPolicy Bypass в области процесса; права администратора
//! не нужны):
//!   1. проверяет наличие и версию Microsoft Edge WebView2 Runtime (реестр
//!      HKLM/HKCU); если нет или версия меньше поставляемой — скачивает
//!      инсталлятор с сервера (`/api/updates/webview2`; сервер хостит
//!      официальный оффлайн-инсталлятор Microsoft — на ТВ-ПК интернета нет)
//!      и ставит его (без elevation — per-user), и только потом идёт к плееру;
//!   2. спрашивает имя устройства (по умолчанию — hostname, можно изменить);
//!   3. качает последний плеерный exe с сервера (`/api/updates/player`;
//!      сервер — хаб обновлений в ЛВС, на GitHub плееры не ходят);
//!   4. пишет `config.json` (`server`, `name`, сохраняет `device_id`);
//!   5. регистрирует автозапуск (`--autostart` плеера: задачи планировщика
//!      Windows `EA-TV-Watchdog` и `EA-TV-Daily-Restart`, этап 14) и запускает
//!      плеер — тот отправляет `name` в heartbeat, устройство появляется
//!      на дашборде с этим именем.
//!
//! Вывод — через Write-Host (Unicode напрямую в консоль, без слоя кодовых
//! страниц cmd): кириллица отображается корректно любой кодировкой консоли.
//!
//! Адрес сервера вшивается при генерации: IP интерфейса с маршрутом по
//! умолчанию + порт сервера.

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::body::Body;

use crate::api::AppState;

/// GET /api/installer — скачать launcher установки плеера.
pub async fn handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let ip = detect_ip()
        .or_else(|| host_fallback(&headers))
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let server = format!("http://{ip}:{}", state.port);
    tracing::info!("installer: launcher для сервера {server}");
    let body = launcher(&server);
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"ea-tv-installer.ps1\"",
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// IP интерфейса с маршрутом по умолчанию: UDP-«подключение» к внешнему
/// адресу (пакеты НЕ отправляются — ОС лишь выбирает исходящий интерфейс
/// по таблице маршрутизации). Запасные цели — публичные DNS.
/// Петлевые адреса отбрасываем: для плеера нужен адрес в ЛВС.
fn detect_ip() -> Option<String> {
    ["8.8.8.8:80", "1.1.1.1:80"].iter().find_map(|target| {
        let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        sock.connect(target).ok()?;
        match sock.local_addr() {
            Ok(addr) if !addr.ip().is_loopback() => Some(addr.ip().to_string()),
            _ => None,
        }
    })
}

/// Запасной вариант — Host из запроса (пользователь открыл дашборд по адресу
/// сервера): берём только хост, без порта; localhost не годится.
fn host_fallback(headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?.trim();
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next()?.to_string(), // [::1]:8080 → ::1
        None => host.split(':').next()?.to_string(),       // хост[:порт] → хост
    };
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        None
    } else {
        Some(host)
    }
}

/// Шаблон launcher'а. Чистый PowerShell (.ps1), UTF-8 с BOM (см. `launcher`):
/// PowerShell 5.1 читает кириллицу в скрипте только при BOM, а вывод через
/// Write-Host идёт в консоль как Unicode (WriteConsoleW) — без слоя кодовых
/// страниц cmd, который на ТВ-ПК давал «?» вместо русских букв.
///
/// Регистрация автозапуска — `Start-Process -Wait -PassThru` с перенаправлением
/// вывода в файлы: плеер с v0.9.0 — GUI-приложение, а вызов GUI-процесса через
/// `&` НЕ ждёт его завершения (регрессия v0.9.0: `$LASTEXITCODE` оставался
/// незаданным, и установка всегда «падала» на регистрации автозапуска).
///
/// Диагностика (v0.9.2): проверка наличия WebView2 Runtime по реестру и
/// подсказка для кода выхода 0xC0000135 (STATUS_DLL_NOT_FOUND: на ПК нет
/// VC++ Redistributable; плеер v0.9.2+ собран с встроенным CRT). С v0.10.0
/// проверка дополнена установкой Runtime с сервера (см. ниже).
///
/// v0.9.3: файлы вывода плеера читаются явно как UTF-8 (Get-Content по
/// умолчанию трактует файл как ANSI — кириллица в ошибке превращалась в
/// mojibake); вывод autostart показывается и при успехе — если плеер
/// включил запасной автозапуск (Run-ключ вместо задач), предупреждение
/// видно пользователю.
///
/// v0.10.0: проверка наличия и версии WebView2 Runtime ПЕРЕД установкой
/// плеера. Поставляемая версия берётся с сервера (`/api/updates/webview2/info`);
/// если Runtime нет или он старше поставляемого — скачивание инсталлятора с
/// сервера (`/api/updates/webview2`; ТВ-ПК без интернета — сервер хостит
/// официальный оффлайн-инсталлятор Microsoft) и установка `/silent /install`
/// без elevation (per-user), перепроверка по реестру, и только потом плеер.
/// Инсталлятор не поставить и Runtime нет вовсе — остановка с ошибкой; есть
/// старый Runtime — предупреждение и продолжение. Версии Runtime сравниваются
/// покомпонентно (Compare-VersionStrings); учитываются HKLM (per-machine, на
/// 64-битных системах под WOW6432Node) и HKCU (per-user).
const PS1_TEMPLATE: &str = r#"# ============================================================
#  EA-TV - клиентский установщик плеера (сгенерирован сервером).
#  Сервер: __SERVER__
#  Запуск: ПКМ по файлу -> «Запустить с помощью PowerShell».
#  Права администратора не нужны.
# ============================================================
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

# Версия установленного WebView2 Runtime: максимум pv из реестра.
# per-machine Runtime - HKLM (на 64-битных системах ключ лежит под
# WOW6432Node), per-user - HKCU (установка без прав администратора ставит
# именно его). pv = 0.0.0.0 или пустое значение = Runtime не установлен.
# Проверка реестра не требует прав администратора.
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

try {
    $Server = '__SERVER__'

    Write-Host ''
    Write-Host '=== EA-TV: установка клиентского плеера ==='
    Write-Host "Сервер: $Server"
    Write-Host ''

    # WebView2 Runtime нужен плееру для отрисовки интерфейса; на чистом
    # Windows (особенно Server) его может не быть. ТВ-ПК без интернета:
    # сервер хостит официальный инсталлятор Microsoft (Evergreen Standalone
    # Installer) и сообщает поставляемую версию (/api/updates/webview2/info).
    # Нет Runtime или он старше поставляемого - сначала ставим его (без прав
    # администратора - per-user), и только потом скачиваем плеер.
    $wv2Info = $null
    try {
        $wv2Info = Invoke-RestMethod -Uri "$Server/api/updates/webview2/info" -TimeoutSec 30
    } catch {
        Write-Host 'ВНИМАНИЕ: не удалось получить сведения о WebView2 Runtime с сервера' -ForegroundColor Yellow
        Write-Host "- проверка версии пропущена: $($_.Exception.Message)" -ForegroundColor Yellow
    }

    if ($wv2Info -and $wv2Info.version) {
        $installed = Get-Wv2InstalledVersion
        $needInstall = $true
        if ($installed) {
            if ((Compare-VersionStrings $installed $wv2Info.version) -ge 0) {
                $needInstall = $false
                Write-Host "WebView2 Runtime: $installed (не ниже поставляемой $($wv2Info.version)) - OK"
            } else {
                Write-Host "WebView2 Runtime: $installed - старше поставляемой $($wv2Info.version), обновляю"
            }
        } else {
            Write-Host 'WebView2 Runtime не найден - буду ставить с сервера'
        }

        if ($needInstall) {
            if (-not $wv2Info.ready) {
                # Сервер ещё не скачал инсталлятор (качает в фоне после своего
                # обновления) - подождём до 5 минут, опрашивая сервер.
                Write-Host 'Сервер ещё не выложил инсталлятор - жду (до 5 минут)...' -ForegroundColor Yellow
                for ($i = 0; $i -lt 20 -and -not $wv2Info.ready; $i++) {
                    Start-Sleep -Seconds 15
                    try {
                        $wv2Info = Invoke-RestMethod -Uri "$Server/api/updates/webview2/info" -TimeoutSec 30
                    } catch { break }
                }
            }
            if ($wv2Info.ready) {
                try {
                    $installer = Join-Path $env:TEMP 'MicrosoftEdgeWebView2RuntimeInstallerX64.exe'
                    # Ранее скачанный инсталлятор того же размера переиспользуем
                    # (экономия ~295 МБ трафика при повторных запусках).
                    $needDownload = $true
                    if ((Test-Path $installer) -and $wv2Info.size -and (Get-Item $installer).Length -eq $wv2Info.size) {
                        Write-Host 'Использую ранее скачанный инсталлятор'
                        $needDownload = $false
                    }
                    if ($needDownload) {
                        Write-Host 'Скачиваю инсталлятор WebView2 Runtime с сервера (около 295 МБ)...'
                        $tmpWv2 = "$installer.part"
                        Remove-Item $tmpWv2 -ErrorAction SilentlyContinue
                        $prevProgress = $ProgressPreference
                        $ProgressPreference = 'SilentlyContinue'
                        try {
                            Invoke-WebRequest -Uri "$Server/api/updates/webview2" -OutFile $tmpWv2 -UseBasicParsing -TimeoutSec 1800
                        } catch {
                            $ProgressPreference = $prevProgress
                            Remove-Item $tmpWv2 -ErrorAction SilentlyContinue
                            throw "Не удалось скачать инсталлятор: $($_.Exception.Message)"
                        }
                        $ProgressPreference = $prevProgress
                        if (-not (Test-Path $tmpWv2)) { throw 'Файл инсталлятора не скачан' }
                        if ($wv2Info.size -and (Get-Item $tmpWv2).Length -ne $wv2Info.size) {
                            throw "Размер скачанного файла не совпал с серверным (ожидалось $($wv2Info.size) байт)"
                        }
                        Move-Item $tmpWv2 $installer -Force
                    }
                    # Тихая установка без elevation: per-user (HKCU), права
                    # администратора не нужны (официальный сценарий Microsoft).
                    Write-Host 'Устанавливаю WebView2 Runtime (без прав администратора)...'
                    $p = Start-Process -FilePath $installer -ArgumentList '/silent', '/install' -NoNewWindow -Wait -PassThru
                    # 3010 (ERROR_SUCCESS_REBOOT_REQUIRED) - установлено, нужна
                    # перезагрузка: это не ошибка установки.
                    if ($p.ExitCode -ne 0 -and $p.ExitCode -ne 3010) {
                        throw "Инсталлятор вернул код выхода $($p.ExitCode)"
                    }
                    # Инсталлятор может завершиться раньше записи в реестр -
                    # подождём появления Runtime (до 60 секунд).
                    $after = $null
                    for ($i = 0; $i -lt 12 -and -not $after; $i++) {
                        $after = Get-Wv2InstalledVersion
                        if (-not $after) { Start-Sleep -Seconds 5 }
                    }
                    if (-not $after) {
                        throw 'Runtime не появился в реестре после установки'
                    }
                    Write-Host "WebView2 Runtime установлен: $after"
                    if ((Compare-VersionStrings $after $wv2Info.version) -lt 0) {
                        Write-Host "Замечание: установленная версия ($after) ниже поставляемой сервером ($($wv2Info.version)) - продолжаю, плеер должен работать." -ForegroundColor Yellow
                    }
                } catch {
                    if ($installed) {
                        # Старый Runtime уже есть - плеер может работать и на нём;
                        # предупреждаем и продолжаем установку.
                        Write-Host "ВНИМАНИЕ: не удалось поставить более новый Runtime ($($_.Exception.Message))" -ForegroundColor Yellow
                        Write-Host "Продолжаю с существующей версией $installed." -ForegroundColor Yellow
                    } else {
                        throw "Не удалось установить WebView2 Runtime: $($_.Exception.Message). Плееру он нужен - устраните причину и повторите установку."
                    }
                }
            } elseif ($installed) {
                Write-Host 'ВНИМАНИЕ: сервер не выложил инсталлятор, но Runtime уже установлен - продолжаю.' -ForegroundColor Yellow
            } else {
                throw 'WebView2 Runtime не найден, а сервер не выложил инсталлятор. Дождитесь, пока сервер скачает его (до 30 минут после обновления), и повторите установку.'
            }
        }
    }

    $defaultName = [Environment]::MachineName
    $name = (Read-Host "Имя устройства [$defaultName]").Trim()
    if (-not $name) { $name = $defaultName }
    if ($name.Length -gt 64) { $name = $name.Substring(0, 64) }

    $dir = Join-Path $env:LOCALAPPDATA 'ea-tv-player'
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $exe = Join-Path $dir 'ea-tv-player.exe'

    # Последний exe берём с сервера (сервер - хаб обновлений в ЛВС).
    # Скачиваем до остановки плеера: при сбое загрузки плеер не трогаем.
    Write-Host 'Скачиваю плеер...'
    $tmp = "$exe.part"
    $prevProgress = $ProgressPreference
    $ProgressPreference = 'SilentlyContinue'
    try {
        Invoke-WebRequest -Uri "$Server/api/updates/player" -OutFile $tmp -UseBasicParsing -TimeoutSec 600
    } catch {
        $ProgressPreference = $prevProgress
        Remove-Item $tmp -ErrorAction SilentlyContinue
        throw "Не удалось скачать плеер: $($_.Exception.Message). Если сервер только что обновился, плеерный бинарник ещё не скачан сервером - повторите через минуту (проверка обновлений сервера - раз в 30 минут)."
    }
    $ProgressPreference = $prevProgress
    if (-not (Test-Path $tmp)) { throw 'Файл плеера не скачан' }

    # Останавливаем работающий плеер и сразу подменяем exe: окно между
    # остановкой и заменой минимально - watchdog (раз в минуту) не успевает
    # запустить процесс и занять файл до Move-Item.
    $old = Get-Process ea-tv-player -ErrorAction SilentlyContinue
    if ($old) {
        Write-Host 'Останавливаю работающий плеер...'
        $old | Stop-Process -Force
        $old | Wait-Process -Timeout 5 -ErrorAction SilentlyContinue
    }
    Move-Item $tmp $exe -Force
    $sizeMB = [math]::Round((Get-Item $exe).Length / 1MB, 1)
    Write-Host "Плеер: $exe ($sizeMB МБ)"

    # config.json: сервер и имя (device_id сохраняем: переустановка = то же
    # устройство). UTF-8 без BOM: serde_json не парсит JSON с BOM.
    $cfgPath = Join-Path $dir 'config.json'
    $cfg = [ordered]@{ server = $Server; video = $null; name = $name }
    if (Test-Path $cfgPath) {
        try {
            $prevCfg = Get-Content -Raw -Path $cfgPath | ConvertFrom-Json
            if ($prevCfg.device_id) { $cfg['device_id'] = [string]$prevCfg.device_id }
        } catch { }
    }
    $json = $cfg | ConvertTo-Json
    [IO.File]::WriteAllText($cfgPath, $json, (New-Object Text.UTF8Encoding($false)))

    # Автозапуск (задачи планировщика Windows - регистрирует сам плеер) и запуск.
    # Плеер - GUI-приложение: вызов через & не ждёт его завершения, поэтому
    # Start-Process -Wait -PassThru; вывод - во временные файлы, при сбое
    # покажем настоящую причину из вывода плеера. Читаем файлы явно как UTF-8:
    # плеер пишет UTF-8, а Get-Content по умолчанию трактует файл как ANSI -
    # кириллица в выводе ошибки превращалась в mojibake (инцидент 2026-12-31).
    $outF = Join-Path $env:TEMP 'ea-tv-autostart.out.txt'
    $errF = Join-Path $env:TEMP 'ea-tv-autostart.err.txt'
    Remove-Item $outF, $errF -ErrorAction SilentlyContinue
    $p = Start-Process -FilePath $exe -ArgumentList '--autostart' -NoNewWindow -Wait -PassThru -RedirectStandardOutput $outF -RedirectStandardError $errF
    $detail = ((Get-Content -Raw -Encoding UTF8 -Path $outF, $errF -ErrorAction SilentlyContinue) -join '').Trim()
    Remove-Item $outF, $errF -ErrorAction SilentlyContinue
    if ($p.ExitCode -ne 0) {
        $hint = ''
        if ($p.ExitCode -eq -1073741515) {
            # 0xC0000135 (STATUS_DLL_NOT_FOUND): плеер не смог стартовать.
            # С v0.9.2 CRT встроен в exe - на старых плеерах не хватало
            # VCRUNTIME140.dll (нет VC++ Redistributable на ПК).
            $hint = ' (0xC0000135: не найдена DLL - на ПК нет Microsoft Visual C++ Redistributable; плеер v0.9.2+ не зависит от него - повторите установку после обновления сервера)'
        }
        if ($detail) { throw "Не удалось зарегистрировать автозапуск$hint : $detail" }
        throw "Не удалось зарегистрировать автозапуск$hint (код выхода $($p.ExitCode), вывод пуст)"
    }
    # Вывод плеера показываем и при успехе: если задачи зарегистрировать не
    # удалось, плеер включает запасной автозапуск (Run-ключ) и предупреждает -
    # это должно быть видно пользователю.
    if ($detail) { Write-Host $detail }
    Start-Process -FilePath $exe

    Write-Host ''
    Write-Host "Готово. Устройство '$name' подключено к серверу $Server."
    Write-Host 'Автозапуск включён, плеер запущен. В течение минуты устройство появится на дашборде.'
} catch {
    Write-Host ''
    Write-Host "Ошибка: $($_.Exception.Message)" -ForegroundColor Red
}
Write-Host ''
Read-Host 'Нажмите Enter, чтобы закрыть окно'"#;

/// Сгенерировать текст launcher'а под адрес сервера. UTF-8 с BOM (PowerShell
/// 5.1 без BOM трактует файл как ANSI и кириллица превращается в мусор) и
/// CRLF-переводы строк (стандарт Windows для текстовых файлов).
fn launcher(server: &str) -> String {
    let text = PS1_TEMPLATE.replace("__SERVER__", server);
    let crlf = text.replace('\n', "\r\n");
    format!("\u{FEFF}{crlf}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_is_ps1_with_utf8_bom() {
        let text = launcher("http://192.168.1.10:8080");
        assert!(text.contains("http://192.168.1.10:8080"));
        // UTF-8 BOM: PowerShell 5.1 читает кириллицу в скрипте только с ним
        // (без BOM файл трактуется как ANSI).
        assert!(text.starts_with('\u{FEFF}'));
        // Чистый .ps1: слоя cmd и маркера #PS# больше нет.
        assert!(!text.contains("@echo off"));
        assert!(!text.contains("#PS#"));
        // CRLF-переводы строк.
        assert!(text.contains("\r\n"));
        // Скрипт исполняется и завершается явным ожиданием нажатия.
        assert!(text.contains("$ErrorActionPreference"));
        assert!(text.contains("Read-Host"));
        // Плеер - GUI-приложение: регистрация автозапуска ждёт его завершения
        // через Start-Process -Wait -PassThru (вызов через & GUI-процесс не
        // ждёт - регрессия v0.9.0).
        assert!(text.contains("-Wait -PassThru"));
        assert!(text.contains("--autostart"));
        // Диагностика v0.9.2: проверка WebView2 Runtime по реестру (GUID
        // Evergreen Runtime) и подсказка для 0xC0000135 (STATUS_DLL_NOT_FOUND).
        assert!(text.contains("F3017226-FE2A-4295-8BDF-00C3A9A7E4C5"));
        assert!(text.contains("-1073741515"));
        // v0.10.0: supplied version and installer come from the server (TV PC
        // has no internet connection); Runtime presence/version check (HKLM +
        // HKCU per-user) and component-wise version comparison before player
        // installation.
        assert!(text.contains("/api/updates/webview2/info"));
        assert!(text.contains("/api/updates/webview2\""));
        assert!(text.contains("HKCU"));
        assert!(text.contains("Compare-VersionStrings"));
        assert!(text.contains("Get-Wv2InstalledVersion"));
        // v0.10.0: silent Runtime installation without elevation (per-user),
        // exit code 3010 (reboot required) is not an error, post-check via
        // registry.
        assert!(text.contains("'/silent', '/install'"));
        assert!(text.contains("-ne 3010"));
        // v0.9.3: файлы вывода плеера читаются явно как UTF-8 (Get-Content по
        // умолчанию трактует файл как ANSI — кириллица превращалась в mojibake).
        assert!(text.contains("Get-Content -Raw -Encoding UTF8"));
        // v0.9.3: вывод autostart показывается и при успехе — предупреждение
        // о запасном автозапуске (Run-ключ) должно быть видно пользователю.
        assert!(text.contains("if ($detail) { Write-Host $detail }"));
        // Без принудительных кодовых страниц консоли: вывод через Write-Host
        // (Unicode) отображается корректно без chcp.
        assert!(!text.contains("chcp"));
        assert!(!text.contains("OutputEncoding"));
        // Символов, отсутствующих в CP866, в шаблоне нет (длинное тире).
        assert!(!text.contains('\u{2014}'));
    }

    #[test]
    fn host_fallback_parses_header() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "192.168.1.10:8080".parse().unwrap());
        assert_eq!(host_fallback(&headers).as_deref(), Some("192.168.1.10"));
        headers.insert(header::HOST, "myserver:80".parse().unwrap());
        assert_eq!(host_fallback(&headers).as_deref(), Some("myserver"));
        headers.insert(header::HOST, "localhost:8080".parse().unwrap());
        assert_eq!(host_fallback(&headers), None);
        assert_eq!(host_fallback(&HeaderMap::new()), None);
    }
}