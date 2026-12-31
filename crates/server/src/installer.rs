//! GET /api/installer — launcher установки клиентского плеера (этап 12).
//!
//! Сервер генерирует `.ps1`-файл (чистый PowerShell, UTF-8 с BOM — так
//! PowerShell 5.1 читает кириллицу в скрипте). Запуск на чистом ТВ-ПК:
//! ПКМ по файлу → «Запустить с помощью PowerShell» (встроенное меню
//! ставит ExecutionPolicy Bypass в области процесса; права администратора
//! не нужны):
//!   1. спрашивает имя устройства (по умолчанию — hostname, можно изменить);
//!   2. качает последний плеерный exe с сервера (`/api/updates/player`;
//!      сервер — хаб обновлений в ЛВС, на GitHub плееры не ходят);
//!   3. пишет `config.json` (`server`, `name`, сохраняет `device_id`);
//!   4. регистрирует автозапуск (`--autostart` плеера: задачи планировщика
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
/// Диагностика (v0.9.2): проверка наличия WebView2 Runtime по реестру
/// (предупреждение — установка продолжается, плеер поднимет watchdog) и
/// подсказка для кода выхода 0xC0000135 (STATUS_DLL_NOT_FOUND: на ПК нет
/// VC++ Redistributable; плеер v0.9.2+ собран с встроенным CRT).
///
/// v0.9.3: файлы вывода плеера читаются явно как UTF-8 (Get-Content по
/// умолчанию трактует файл как ANSI — кириллица в ошибке превращалась в
/// mojibake); вывод autostart показывается и при успехе — если плеер
/// включил запасной автозапуск (Run-ключ вместо задач), предупреждение
/// видно пользователю.
const PS1_TEMPLATE: &str = r#"# ============================================================
#  EA-TV - клиентский установщик плеера (сгенерирован сервером).
#  Сервер: __SERVER__
#  Запуск: ПКМ по файлу -> «Запустить с помощью PowerShell».
#  Права администратора не нужны.
# ============================================================
$ErrorActionPreference = 'Stop'
try {
    $Server = '__SERVER__'

    Write-Host ''
    Write-Host '=== EA-TV: установка клиентского плеера ==='
    Write-Host "Сервер: $Server"
    Write-Host ''

    # WebView2 Runtime нужен плееру для отрисовки интерфейса; на чистом
    # Windows (особенно Server) его может не быть. Проверка по реестру -
    # права администратора не нужны. Если нет - предупреждаем, но установку
    # продолжаем: задача watchdog поднимет плеер сама, как только Runtime
    # появится (раз в минуту).
    $wv2Guid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    $wv2 = @('HKLM:\SOFTWARE\WOW6432Node', 'HKLM:\SOFTWARE') |
        ForEach-Object { "$_\Microsoft\EdgeUpdate\Clients\$wv2Guid" } |
        Where-Object { Test-Path $_ } |
        Get-ItemProperty -ErrorAction SilentlyContinue |
        Where-Object { $_.pv } |
        Select-Object -First 1
    if (-not $wv2) {
        Write-Host ''
        Write-Host 'ВНИМАНИЕ: не найден Microsoft Edge WebView2 Runtime - он нужен' -ForegroundColor Yellow
        Write-Host 'плееру для отображения интерфейса. Установите его (нужны интернет' -ForegroundColor Yellow
        Write-Host 'и права администратора):' -ForegroundColor Yellow
        Write-Host 'https://developer.microsoft.com/ru-ru/microsoft-edge/webview2/' -ForegroundColor Yellow
        Write-Host '(кнопка Evergreen Bootstrapper). Установка продолжается: после' -ForegroundColor Yellow
        Write-Host 'установки Runtime плеер запустится сам в течение минуты - если' -ForegroundColor Yellow
        Write-Host 'регистрация автозапуска пройдёт без ошибок (см. вывод ниже).' -ForegroundColor Yellow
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