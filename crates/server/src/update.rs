//! Автоматические обновления (v0.7.0): сервер — хаб обновлений в ЛВС.
//!
//! Источник обновлений — GitHub Releases репозитория (артефакты сборки
//! `ea-tv-server.exe` / `ea-tv-player.exe`). Сервер регулярно проверяет
//! последний релиз, кэширует бинарники в `<data>/updates/` и раздаёт
//! плеерный бинарник устройствам (`GET /api/updates/player`) — плееры в GitHub
//! не ходят, качают с сервера. Себя сервер обновляет через `POST /api/update/apply`
//! (подмена exe + перезапуск, защита от цикла — метка применённой версии).
//!
//! Для тестов: `EA_TV_UPDATE_API` — полный URL к JSON релиза (локальный
//! фейковый API), `EA_TV_UPDATE_DISABLE=1` — полностью выключить проверки.
//!
//! Этап 11 (откаты):
//! - авто (неслужебный режим): после подмены exe старый процесс гасит свой
//!   слушатель и пробует новое (`/api/version` на loopback, до 30 c, жёсткий
//!   внешний таймаут); проба advisory: ребёнок жив — судьбу решает
//!   startup_guard, ребёнок мёртв — снимает новый exe, возвращает `.old.exe`
//!   на место и запускает его;
//! - авто (любой режим): счётчик запусков после метки `updates/applied` —
//!   три старта подряд менее чем за 5 минут откатывают exe назад (разрыв
//!   между попытками > 5 минут сбрасывает счётчик: это плановая перезагрузка,
//!   а не краш-цикл); живой сервер через 30 c подтверждает обновление и
//!   снимает метки;
//! - ручной откат: `POST /api/update/rollback` + кнопка «↩ Откат» на дашборде
//!   (доступен, когда есть `.old.exe`);
//! - автооткат записывает метку `updates/rejected` (версия + время, живёт
//!   24 ч) — повторное применение откатанной версии отклоняется, цикл
//!   «применить → откатить → применить» невозможен.
//!
//! Исправления 0.8.2 (после инцидента 0.8.0 → 0.8.1):
//! - кэш бинарников помечается версией (сайдкар `<name>.version`), а не только
//!   размером: два релиза могут содержать бинарники ровно одинакового размера;
//! - apply_server перепроверяет кэш по релизу перед подменой exe;
//! - rename/copy повторяются с бэкоффом (антивирус может временно блокировать
//!   свежескачанный exe), каждая неудача логируется;
//! - только один apply за процесс (защита от повторного нажатия/гонки);
//! - парковка main во время наблюдения за откатом ограничена таймаутом —
//!   зомби-родители больше невозможны;
//! - проба нового exe ходит на loopback (127.0.0.1) с жёстким таймаутом
//!   соединения и носит advisory-характер (см. выше).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shared::version_gt;

/// Репозиторий, релизы которого — источник обновлений.
const REPO: &str = "gavriloff-ui/ea-tv";
/// Имена артефактов в релизе (скрипт scripts/release.ps1).
pub const SERVER_ASSET: &str = "ea-tv-server.exe";
pub const PLAYER_ASSET: &str = "ea-tv-player.exe";
/// Интервал фоновых проверок последнего релиза.
const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Таймаут скачивания бинарников.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

// ---------- Хаб WebView2 Runtime (v0.10.0) ----------
//
// ТВ-ПК изолированы: интернета нет, только ЛВС до сервера. Плееру для
// отрисовки нужен Microsoft Edge WebView2 Runtime, на чистом Windows (тем
// более Server) его может не быть. Сервер хостит официальный оффлайн-инсталлятор
// Microsoft (Evergreen Standalone Installer, x64) и раздаёт его launcher'у
// (`GET /api/updates/webview2`, метаданные — `/api/updates/webview2/info`).
//
// Версия/размер/хэш — ЗАКРЕПЛЁННЫЕ константы: содержимое fwlink Microsoft
// может менять без уведомления, поэтому сервер не перегружает установщик
// «просто так» — перекачка только при смене констант (ключ кэша — сайдкар
// `<name>.version`) или при потере/повреждении кэша. Скачанный файл проверяется
// по размеру и SHA-256; не совпало — кэш не обновляется, ошибка в лог (оператор
// перевыпускает версию с новыми константами).
//
// Версия Runtime — из winget-манифеста microsoft/winget-pkgs
// (Microsoft.EdgeWebView2Runtime, состояние на 2026-12-31). Хэш/размер —
// эталонный файл, скачанный с fwlink 2026-12-31.

/// Имя инсталлятора WebView2 Runtime в кэше и в Content-Disposition.
pub const WEBVIEW2_ASSET: &str = "MicrosoftEdgeWebView2RuntimeInstallerX64.exe";
/// Версия Runtime, которую ставит закреплённый инсталлятор (закреплена).
pub const WEBVIEW2_VERSION: &str = "159.0.4402.72";
/// Размер инсталлятора (байт) — проверка загрузки (fwlink, 2026-12-31).
pub const WEBVIEW2_SIZE: u64 = 295_200_992;
/// SHA-256 инсталлятора — проверка скачанного файла (fwlink, 2026-12-31).
pub const WEBVIEW2_SHA256: &str =
    "3676000d661ef2532b384d985c4e508862f3f7c0426a9e7c66895c28d9f0c8ac";
/// Официальный fwlink на x64 Evergreen Standalone Installer (документация
/// Microsoft, используется репозиториями microsoft/microsoft-ui-xaml и др.).
const WEBVIEW2_URL: &str = "https://go.microsoft.com/fwlink/?linkid=2124701";
/// Таймаут скачивания инсталлятора (~295 МБ — 300 c плеерных может не хватить).
const WEBVIEW2_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(1800);

/// Код выхода при самообновлении в служебном режиме: WinSW считает ненулевой
/// выход процесса отказом и через `<onfailure action="restart">` поднимает
/// службу заново — уже с новым exe.
const EXIT_RESTART: i32 = 1001;

/// Имена служебных файлов рядом с exe (в каталоге данных их нет — только там).
const BACKUP_NAME: &str = "ea-tv-server.old.exe";
const REJECTED_NAME: &str = "ea-tv-server.rejected.exe";
/// Максимум подряд неудачных запусков обновлённого exe, пока не откатимся.
const MAX_FAILED_STARTS: u32 = 3;
/// Разрыв между попытками больше этого (сек) — не краш-цикл, а плановая
/// перезагрузка: счётчик сбрасывается.
const ATTEMPT_WINDOW_SECS: u64 = 300;
/// Сколько жить после успешной привязки порта, чтобы обновление считалось
/// подтверждённым (метки `applied`/`attempts` удаляются).
const CONFIRM_SECS: u64 = 30;
/// Сколько живёт метка откатанной версии: после истечения версию можно
/// пробовать применить снова (исправленный релиз с тем же номером).
const REJECT_TTL_SECS: u64 = 24 * 3600;
/// Окно пробы нового exe после подмены (неслужебный режим).
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// Жёсткий предел парковки main во время наблюдения за откатом: если задача
/// пробы по какой-то причине мертва, процесс не должен висеть вечно
/// (инцидент 0.8.1: зомби-родители). Обычно задача разрешается за ~40 с.
pub const WATCH_PARK_TIMEOUT: Duration = Duration::from_secs(90);

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
/// Адрес, на котором слушает сервер (нужен пробе нового exe после подмены;
/// сохраняем весь SocketAddr — сервер может быть привязан к конкретному IP).
static PORT: OnceLock<std::net::SocketAddr> = OnceLock::new();
/// Последняя ошибка проверки — для дашборда.
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);
/// Отправитель сигнала остановки слушателя (самообновление в неслужебном
/// режиме: старый процесс гасит порт, чтобы новый смог привязаться).
static SHUTDOWN_TX: Mutex<Option<tokio::sync::oneshot::Sender<()>>> = Mutex::new(None);
/// Дочерний процесс, запущенный при последней подмене exe (убиваем, если
/// проба не подтвердилась).
static SPAWNED_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);
/// Идёт наблюдение за обновлённым exe: главный поток не выходит, пока
/// задача пробы не решит судьбу процесса.
static ROLLBACK_WATCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Apply уже выполняется: повторный apply (двойное нажатие кнопки, гонка с
/// фоновой проверкой) отклоняется до перезапуска процесса (0.8.2).
static APPLY_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Что мы знаем о последнем релизе (кэш `<data>/updates/latest.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedRelease {
    /// Версия релиза без префикса "v".
    pub version: String,
    /// Время последней успешной проверки (ISO-8601).
    pub checked_at: String,
    /// Размер кэшированного серверного exe (None — не скачан/нет в релизе).
    #[serde(default)]
    pub server_size: Option<u64>,
    /// Размер кэшированного плеерного exe.
    #[serde(default)]
    pub player_size: Option<u64>,
}

/// Статус обновлений для дашборда.
#[derive(Debug, Serialize)]
pub struct Status {
    /// Текущая версия сервера.
    pub version: String,
    /// Последняя известная версия (None — проверки ещё не было).
    pub latest: Option<String>,
    /// Есть ли обновление сервера.
    pub update_available: bool,
    /// Время последней успешной проверки.
    pub checked_at: Option<String>,
    /// Кэш серверного/плеерного exe на диске.
    pub server_cached: bool,
    pub player_cached: bool,
    pub server_size: Option<u64>,
    pub player_size: Option<u64>,
    /// Последняя ошибка проверки (если есть).
    pub error: Option<String>,
    /// Есть резервная копия предыдущего exe — доступен откат (этап 11).
    pub can_rollback: bool,
    /// Версия, откатанная автоматически (None — не откатывали).
    pub rolled_back: Option<String>,
}

/// Запомнить каталог данных (вызывается один раз при старте).
pub fn init(data_dir: &Path) {
    let _ = DATA_DIR.set(data_dir.to_path_buf());
}

fn updates_dir() -> Option<PathBuf> {
    DATA_DIR.get().map(|d| d.join("updates"))
}

/// Прочитать кэш последнего релиза (None — ещё не проверяли).
pub fn read_cache() -> Option<CachedRelease> {
    let text = std::fs::read_to_string(updates_dir()?.join("latest.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// URL JSON последнего релиза (с переопределением для тестов).
fn api_url() -> String {
    std::env::var("EA_TV_UPDATE_API").unwrap_or_else(|_| {
        format!("https://api.github.com/repos/{REPO}/releases/latest")
    })
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// Путь к сайдкар-файлу с версией закешированного бинарника (`<name>.version`).
fn sidecar_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.version"))
}

/// Закешированный файл принадлежит данному релизу: совпали версия (сайдкар)
/// и размер.
///
/// Одного размера недостаточно: серверные exe релизов 0.8.0 и 0.8.1 имели
/// ровно одинаковый размер, и кэш «по размеру» пропускал старый бинарник
/// под меткой нового релиза (инцидент 0.8.1, исправлено в 0.8.2).
fn cache_file_ok(dir: &Path, name: &str, version: &str, size: u64) -> bool {
    let size_ok = dir
        .join(name)
        .metadata()
        .map(|m| m.len() == size)
        .unwrap_or(false);
    let ver_ok = std::fs::read_to_string(sidecar_path(dir, name))
        .map(|s| s.trim() == version)
        .unwrap_or(false);
    size_ok && ver_ok
}

/// Проверить последний релиз и докачать бинарники (блокирующий ureq —
/// обёрнут в spawn_blocking).
pub async fn check() -> Result<CachedRelease, String> {
    let dir = updates_dir().ok_or("каталог данных не инициализирован")?;
    let result = tokio::task::spawn_blocking(move || check_blocking(&dir))
        .await
        .map_err(|e| format!("внутренняя ошибка: {e}"))?;
    match &result {
        Ok(c) => {
            if let Ok(mut err) = LAST_ERROR.lock() {
                *err = None;
            }
            tracing::info!("обновления: последний релиз v{}", c.version);
        }
        Err(e) => {
            if let Ok(mut err) = LAST_ERROR.lock() {
                *err = Some(e.clone());
            }
        }
    }
    result
}

fn check_blocking(dir: &Path) -> Result<CachedRelease, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .build();
    let resp = agent
        .get(&api_url())
        .set("User-Agent", "ea-tv-server")
        .timeout(Duration::from_secs(30))
        .call()
        .map_err(|e| format!("источник обновлений недоступен: {e}"))?;
    let rel: GhRelease = resp
        .into_json()
        .map_err(|e| format!("не удалось разобрать ответ источника: {e}"))?;
    let version = rel.tag_name.trim_start_matches('v').to_string();

    // Кэшируем бинарники релиза: отсутствующие или несовпадающие по размеру.
    let mut server_size = None;
    let mut player_size = None;
    for a in &rel.assets {
        let name = match a.name.as_str() {
            SERVER_ASSET => SERVER_ASSET,
            PLAYER_ASSET => PLAYER_ASSET,
            _ => continue,
        };
        let path = dir.join(name);
        // Валидность — по версии (сайдкар) и размеру: одного размера
        // недостаточно (см. cache_file_ok, 0.8.2).
        if !cache_file_ok(dir, name, &version, a.size) {
            download(&a.browser_download_url, &path, a.size)
                .map_err(|e| format!("скачивание {name}: {e}"))?;
            // Сайдкар с версией — после успешной загрузки. Не удалось записать:
            // не фатально, следующая проверка просто перекачает файл.
            let _ = std::fs::write(sidecar_path(dir, name), &version);
        }
        match name {
            SERVER_ASSET => server_size = Some(a.size),
            _ => player_size = Some(a.size),
        }
    }

    let cached = CachedRelease {
        version,
        checked_at: chrono::Utc::now().to_rfc3339(),
        server_size,
        player_size,
    };
    std::fs::write(
        dir.join("latest.json"),
        serde_json::to_string_pretty(&cached).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    Ok(cached)
}

/// Счётчик уникальных имён временных файлов загрузки.
static DOWNLOAD_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Скачать файл по URL во временный .part и атомарно переименовать
/// (стандартный таймаут, без проверки хэша — бинарники релизов).
fn download(url: &str, path: &Path, size: u64) -> Result<(), String> {
    download_verified(url, path, size, DOWNLOAD_TIMEOUT, None)
}

/// Скачать файл с настраиваемым таймаутом и (опционально) проверкой SHA-256.
///
/// Имя .part уникально (pid + счётчик): параллельные проверки (фоновая при
/// старте и ручной POST /api/update/check) не должны коллизировать одним
/// временным файлом — иначе проигравший гонку не сможет сделать rename.
fn download_verified(
    url: &str,
    path: &Path,
    size: u64,
    timeout: Duration,
    sha256: Option<&str>,
) -> Result<(), String> {
    let seq = DOWNLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let part = path.with_file_name(format!(
        "{}.{}.{}.part",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        seq
    ));
    let result = (|| -> Result<(), String> {
        // Таймаут соединения — как и у пробы (0.8.2).
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .build();
        let resp = agent
            .get(url)
            .set("User-Agent", "ea-tv-server")
            .timeout(timeout)
            .call()
            .map_err(|e| e.to_string())?;
        use std::io::Write;
        let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut reader = resp.into_reader();
        let mut buf = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            let n = std::io::Read::read(&mut reader, &mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            written += n as u64;
        }
        file.flush().map_err(|e| e.to_string())?;
        drop(file);
        if written != size {
            return Err(format!("размер не совпал: {} из {size}", written));
        }
        // Хэш — до rename: закреплённый файл обязан совпасть с эталоном
        // (инсталлятор WebView2 Runtime: fwlink может уехать на новую версию).
        if let Some(expect) = sha256 {
            let actual = file_sha256(&part)?;
            if !actual.eq_ignore_ascii_case(expect) {
                return Err(format!("SHA-256 не совпал: {actual} (ожидалось {expect})"));
            }
        }
        std::fs::rename(&part, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// SHA-256 файла (hex, строчными).
fn file_sha256(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Повтор файловой операции с бэкоффом (0.8.2): антивирус может временно
/// блокировать свежескачанный exe — «Отказано в доступе» на rename во время
/// инцидента. Каждый неудачный attempt логируется: молчаливых отказов
/// диагностировать невозможно. Итого до ~6 с (200 мс × 2^0..4).
fn retry_io<F>(what: &str, mut op: F) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
{
    let mut delay = Duration::from_millis(200);
    let mut last = op();
    for attempt in 1..=5 {
        if last.is_ok() {
            return Ok(());
        }
        let e = last.as_ref().unwrap_err();
        if attempt < 5 {
            tracing::error!("{what}: попытка {attempt}/5 не удалась: {e} — повтор через {delay:?}");
        } else {
            tracing::error!("{what}: попытка {attempt}/5 не удалась: {e} — попыток больше нет");
        }
        if attempt == 5 {
            break;
        }
        std::thread::sleep(delay);
        delay *= 2;
        last = op();
    }
    last
}

/// Статус для дашборда.
pub fn status() -> Status {
    let current = env!("CARGO_PKG_VERSION");
    let cache = read_cache();
    let dir = updates_dir();
    let cached_file = |name: &str| {
        dir.as_ref()
            .map(|d| d.join(name).is_file())
            .unwrap_or(false)
    };
    Status {
        version: current.to_string(),
        latest: cache.as_ref().map(|c| c.version.clone()),
        update_available: cache
            .as_ref()
            .map(|c| version_gt(&c.version, current))
            .unwrap_or(false),
        checked_at: cache.as_ref().map(|c| c.checked_at.clone()),
        server_cached: cached_file(SERVER_ASSET),
        player_cached: cached_file(PLAYER_ASSET),
        server_size: cache.as_ref().and_then(|c| c.server_size),
        player_size: cache.as_ref().and_then(|c| c.player_size),
        error: LAST_ERROR.lock().ok().and_then(|e| e.clone()),
        can_rollback: has_backup(),
        rolled_back: read_rejected(),
    }
}

/// Информация об обновлении для ответа плееру (None — плеерного exe в кэше нет).
pub fn player_info() -> Option<shared::UpdateInfo> {
    let cache = read_cache()?;
    let dir = updates_dir()?;
    // Не рекламируем кэш, если он не от последнего релиза (версия/размер не
    // совпали): плеер скачал бы старый бинарник и зациклился бы на
    // «скачал → всё ещё старая версия» (0.8.2).
    let expect_size = cache.player_size?;
    if !cache_file_ok(&dir, PLAYER_ASSET, &cache.version, expect_size) {
        return None;
    }
    let path = player_asset()?;
    Some(shared::UpdateInfo {
        latest: cache.version.clone(),
        url: "/api/updates/player".to_string(),
        size: std::fs::metadata(&path).ok().map(|m| m.len()),
    })
}

/// Закэшированный плеерный exe (если есть).
pub fn player_asset() -> Option<PathBuf> {
    let dir = updates_dir()?;
    let path = dir.join(PLAYER_ASSET);
    path.is_file().then_some(path)
}

fn with_name(p: &Path, name: &str) -> PathBuf {
    p.parent()
        .map(|d| d.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

// ---------- Этап 11: откаты ----------

/// Идёт ли наблюдение за обновлённым exe (проба после подмены): главный
/// поток не должен завершаться, пока задача пробы не решит судьбу процесса.
pub fn rollback_watch_active() -> bool {
    ROLLBACK_WATCH.load(std::sync::atomic::Ordering::SeqCst)
}

/// Запомнить порт (вызывается после привязки слушателя).
pub fn set_port(addr: std::net::SocketAddr) {
    let _ = PORT.set(addr);
}

/// Запомнить отправитель сигнала остановки слушателя (main, до axum::serve).
pub fn set_shutdown_tx(tx: tokio::sync::oneshot::Sender<()>) {
    if let Ok(mut slot) = SHUTDOWN_TX.lock() {
        *slot = Some(tx);
    }
}

fn exe_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

fn backup_path() -> Option<PathBuf> {
    exe_path().map(|e| with_name(&e, BACKUP_NAME))
}

fn rejected_path() -> Option<PathBuf> {
    exe_path().map(|e| with_name(&e, REJECTED_NAME))
}

fn applied_marker() -> Option<PathBuf> {
    updates_dir().map(|d| d.join("applied"))
}

fn attempts_path() -> Option<PathBuf> {
    updates_dir().map(|d| d.join("attempts"))
}

fn rejected_marker() -> Option<PathBuf> {
    updates_dir().map(|d| d.join("rejected"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Есть ли резервная копия предыдущего exe (откат доступен).
pub fn has_backup() -> bool {
    backup_path().map(|p| p.is_file()).unwrap_or(false)
}

/// Счётчик неудачных запусков: {count, at} в `updates/attempts`.
#[derive(Debug, Serialize, Deserialize)]
struct Attempts {
    count: u32,
    /// Unix-время последней попытки (секунды).
    at: u64,
}

/// Метка откатанной версии: {version, at} в `updates/rejected`.
#[derive(Debug, Serialize, Deserialize)]
struct Rejected {
    version: String,
    at: u64,
}

/// Версия из метки `rejected`, если метка ещё не протухла (иначе удаляем).
fn read_rejected() -> Option<String> {
    let path = rejected_marker()?;
    let text = std::fs::read_to_string(&path).ok()?;
    let r: Rejected = serde_json::from_str(&text).ok()?;
    if now_secs().saturating_sub(r.at) >= REJECT_TTL_SECS {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(r.version)
}

/// Версия, записанная в метку `applied` (None — метки нет).
fn read_applied() -> Option<String> {
    let text = std::fs::read_to_string(applied_marker()?).ok()?;
    let v = text.trim().to_string();
    (!v.is_empty()).then_some(v)
}

/// Чем закончился guard обновления при старте.
#[derive(Debug, PartialEq)]
pub enum StartupOutcome {
    /// Обычный старт (метки обновления нет) или устаревшая метка.
    Normal,
    /// Запуск после подмены exe: обновление ещё не подтверждено —
    /// main должен запустить задачу подтверждения (spawn_confirm).
    PendingConfirm,
    /// Попытки исчерпаны: exe откатан на `.old.exe`, восстановленный процесс
    /// уже запускается — main должен парковаться до выхода процесса.
    RolledBack,
}

/// Следующее число попыток: свежая попытка (меньше ATTEMPT_WINDOW_SECS назад)
/// увеличивает счётчик, давняя — сбрасывает (плановая перезагрузка, не краш).
fn next_count(prev: Option<&Attempts>, now: u64) -> u32 {
    match prev {
        Some(a) if now.saturating_sub(a.at) < ATTEMPT_WINDOW_SECS => a.count.saturating_add(1),
        _ => 1,
    }
}

/// Guard обновления при старте: счётчик запусков после метки `applied`.
///
/// При исчерпании попыток (MAX_FAILED_STARTS подряд за ATTEMPT_WINDOW_SECS)
/// откатывает exe на `.old.exe` и организует перезапуск: в служебном режиме —
/// кодом EXIT_RESTART (WinSW поднимет восстановленный exe), в неслужебном —
/// сам запускает восстановленный exe и выходит.
pub fn startup_guard() -> StartupOutcome {
    let Some(_current) = exe_path() else {
        return StartupOutcome::Normal;
    };
    let Some(applied_ver) = read_applied() else {
        return StartupOutcome::Normal; // Обычный старт — обновление не применялось.
    };
    if applied_ver != env!("CARGO_PKG_VERSION") {
        // Метка устарела (exe заменили вручную) — чистим и живём дальше.
        if let Some(m) = applied_marker() {
            let _ = std::fs::remove_file(&m);
        }
        return StartupOutcome::Normal;
    }

    // Это первый или повторный старт обновлённого exe — считаем попытки.
    let now = now_secs();
    let prev: Option<Attempts> = attempts_path()
        .and_then(|p| std::fs::read_to_string(&p).ok())
        .and_then(|t| serde_json::from_str::<Attempts>(&t).ok());
    let count = next_count(prev.as_ref(), now);
    if let Some(p) = attempts_path() {
        if let Ok(text) = serde_json::to_string(&Attempts { count, at: now }) {
            let _ = std::fs::write(&p, text);
        }
    }

    if count < MAX_FAILED_STARTS {
        tracing::warn!(
            "старт после обновления до v{applied_ver} (попытка {count}/{MAX_FAILED_STARTS})"
        );
        return StartupOutcome::PendingConfirm;
    }

    // Попытки исчерпаны — exe обновлённой версии нежизнеспособен, откатываемся.
    tracing::error!(
        "обновлённый exe не взлетел {count} раз подряд — откат на предыдущую версию"
    );
    if let Err(e) = restore_backup() {
        tracing::error!("откат не удался ({e}) — продолжаем с текущим exe");
        return StartupOutcome::PendingConfirm;
    }
    write_rejected(&applied_ver);
    schedule_restart_after_swap("откат выполнен служебным счётчиком попыток");
    StartupOutcome::RolledBack
}

/// Подтверждение обновления: живой сервер снимает метки `applied`/`attempts`.
fn clear_markers() {
    for p in [applied_marker(), attempts_path()] {
        if let Some(p) = p {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// Задача подтверждения: если процесс прожил CONFIRM_SECS после привязки
/// порта — обновление считается успешным, метки удаляются.
pub fn spawn_confirm(pending: bool) {
    if !pending {
        return;
    }
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(CONFIRM_SECS)).await;
        clear_markers();
        tracing::info!("обновление подтверждено — метки сняты");
    });
}

/// Записать метку откатанной версии (автооткат — защита от цикла).
fn write_rejected(version: &str) {
    if let Some(p) = rejected_marker() {
        let r = Rejected {
            version: version.to_string(),
            at: now_secs(),
        };
        if let Ok(text) = serde_json::to_string(&r) {
            let _ = std::fs::write(&p, text);
        }
    }
}

/// Вернуть `.old.exe` на место exe: текущий (неудачный) — в `.rejected.exe`.
fn restore_backup() -> Result<(), String> {
    let exe = exe_path().ok_or("неизвестен путь текущий exe")?;
    let backup = backup_path().ok_or("неизвестен каталог exe")?;
    if !backup.is_file() {
        return Err("нет резервной копии .old.exe".into());
    }
    if let Some(r) = rejected_path() {
        let _ = std::fs::remove_file(&r);
    }
    // Переименовать работающий exe на Windows можно (запрещено только
    // удаление/перезапись) — тем же приёмом пользуется apply_server.
    // С повторами: антивирус может временно блокировать свежий файл
    // («Отказано в доступе» инцидента 0.8.1, исправлено в 0.8.2).
    if let Some(r) = rejected_path() {
        let _ = retry_io("укладка текущего exe в .rejected.exe", || {
            std::fs::rename(&exe, &r)
        });
    }
    retry_io("возврат .old.exe на место", || std::fs::rename(&backup, &exe))
        .map_err(|e| format!("не удалось вернуть .old.exe на место: {e}"))?;
    clear_markers();
    Ok(())
}

/// После подмены exe: запустить exe заново и отложить выход процесса
/// (отложенный выход, чтобы HTTP-ответ успел дойти до клиента).
///
/// Служебный режим — выход 1001 (WinSW поднимет восстановленный exe);
/// неслужебный — спавним exe и выходим через 700 мс (за это время HTTP-ответ
/// успевает дойти до клиента). Функция возвращает управление: хендлер может
/// отдать ответ, а main (откат до привязки порта) — сам паркуется.
fn schedule_restart_after_swap(reason: &str) {
    tracing::info!("{reason}");
    let service = std::env::var_os("EA_TV_SERVICE").is_some();
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    if !service {
        if let Some(exe) = exe_path() {
            let mut cmd = std::process::Command::new(&exe);
            #[cfg(windows)]
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            if cmd.spawn().is_err() {
                tracing::error!("не удалось запустить восстановленный exe");
            }
        }
    }
    let code = if service { EXIT_RESTART } else { 0 };
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        std::process::exit(code);
    });
}

/// Самообновление сервера: подменить exe закешированным и перезапуститься.
///
/// Порядок: текущий exe откладывается в `.old.exe`, новый копируется на его
/// место, пишется метка применённой версии, запускается новый процесс, старый
/// выходит. В служебном режиме (`EA_TV_SERVICE=1`, ставит WinSW) процесс не
/// спавним: выходим с ненулевым кодом, а служба поднимает нас заново уже с
/// новым exe (`<onfailure action="restart">`); живучесть нового exe проверяет
/// счётчик запусков при старте (`startup_guard`).
///
/// В неслужебном режиме после подмены старый процесс гасит свой слушатель и
/// пробует новое exe (`/api/version` на loopback, жёсткий таймаут). Проба
/// advisory (0.8.2): ответило — выходим; не ответило, но потомок жив —
/// выходим и судьбу решает startup_guard (не убиваем потенциально живой
/// сервер); потомок мёртв — возвращаем `.old.exe` на место и запускаем его
/// (автооткат, этап 11).
///
/// Защита от цикла: версия применяется только один раз (метка `updates/applied`);
/// автоматически откатанная версия не применяется повторно в течение суток
/// (метка `updates/rejected`).
pub async fn apply_server() -> Result<(), String> {
    // Только один apply за процесс: повторный вызов (двойное нажатие, гонка с
    // фоновой проверкой) отклоняется, пока процесс не перезапустится (0.8.2).
    if APPLY_STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err("обновление уже выполняется — дождитесь перезапуска сервера".into());
    }
    match apply_server_inner().await {
        // Флаг намеренно остаётся поднятым: процесс скоро перезапустится.
        Ok(()) => Ok(()),
        Err(e) => {
            APPLY_STARTED.store(false, std::sync::atomic::Ordering::SeqCst);
            Err(e)
        }
    }
}

async fn apply_server_inner() -> Result<(), String> {
    let dir = updates_dir().ok_or("каталог данных не инициализирован")?;
    let cache = read_cache().ok_or("нет данных о релизе — сначала проверьте обновления")?;
    let current = env!("CARGO_PKG_VERSION");
    if !version_gt(&cache.version, current) {
        return Err(format!(
            "уже установлена версия {current} — обновление не требуется"
        ));
    }
    let src = dir.join(SERVER_ASSET);
    if !src.is_file() {
        return Err("серверный exe ещё не скачан — дождитесь проверки обновлений".into());
    }
    // Кэш обязан быть от этого релиза: сайдкар-версия + размер (0.8.2).
    // Размер в одиночку не надёжен — релизы могут содержать бинарники
    // одинакового размера (именно так 0.8.0 «проехал» под меткой 0.8.1).
    let sidecar_ver = std::fs::read_to_string(sidecar_path(&dir, SERVER_ASSET))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if sidecar_ver != cache.version {
        return Err(format!(
            "кэшированный exe не от релиза v{} (в кэше: v{}) — выполните проверку обновлений заново",
            cache.version,
            if sidecar_ver.is_empty() { "?".to_string() } else { sidecar_ver }
        ));
    }
    if let Some(expect) = cache.server_size {
        let actual = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        if actual != expect {
            return Err(format!(
                "размер кэшированного exe {actual} не совпадает с размером релиза {expect} — выполните проверку обновлений заново"
            ));
        }
    }
    let marker = dir.join("applied");
    if std::fs::read_to_string(&marker)
        .map(|s| s.trim() == cache.version)
        .unwrap_or(false)
    {
        return Err(format!(
            "версия {} уже применялась — проверьте бинарник релиза на GitHub",
            cache.version
        ));
    }
    if let Some(rejected) = read_rejected() {
        if rejected == cache.version {
            return Err(format!(
                "версия {rejected} уже откатывалась автоматически — дождитесь исправленного релиза"
            ));
        }
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let backup = with_name(&exe, BACKUP_NAME);
    let _ = std::fs::remove_file(&backup);
    // Rename/copy — с повторами: антивирус может временно блокировать
    // свежескачанный exe («Отказано в доступе» во время инцидента, 0.8.2).
    retry_io("откладывание текущего exe", || std::fs::rename(&exe, &backup))
        .map_err(|e| format!("не удалось отложить текущий exe: {e}"))?;
    if let Err(e) = retry_io("установка нового exe", || std::fs::copy(&src, &exe).map(|_| ())) {
        // Не получилось — возвращаем старый exe на место.
        let _ = retry_io("возврат старого exe", || std::fs::rename(&backup, &exe));
        return Err(format!("не удалось скопировать новый exe: {e}"));
    }
    std::fs::write(&marker, &cache.version).map_err(|e| e.to_string())?;

    if std::env::var_os("EA_TV_SERVICE").is_some() {
        // Служебный режим (WinSW: <env name="EA_TV_SERVICE" value="1"/>):
        // ненулевой выход WinSW трактует как отказ процесса и через
        // <onfailure action="restart"> поднимает службу заново — уже с новым
        // exe (~10 с). Без спавна потомка: никаких двойных процессов и удержания
        // порта старым процессом. Живучесть нового exe проверяет startup_guard.
        tracing::info!(
            "служебный режим: exe версии {} подменён — выход с кодом {EXIT_RESTART} для перезапуска службой",
            cache.version
        );
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            std::process::exit(EXIT_RESTART);
        });
        return Ok(());
    }

    // Неслужебный режим: запускаем новый процесс и НА ВРЕМЯ остаёмся живы —
    // гасим свой слушатель, пробуем новое exe; не подтвердило — откатываемся.
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(&exe);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let child = cmd
        .spawn()
        .map_err(|e| format!("не удалось запустить новый процесс: {e}"))?;
    if let Ok(mut slot) = SPAWNED_CHILD.lock() {
        *slot = Some(child);
    }
    ROLLBACK_WATCH.store(true, std::sync::atomic::Ordering::SeqCst);
    let version = cache.version.clone();
    tokio::spawn(async move {
        // Даём HTTP-ответу дойти до браузера...
        tokio::time::sleep(Duration::from_millis(700)).await;
        // ...гасим свой слушатель: новый процесс иначе не привяжет порт
        // (bind-retry в main живёт ~15 секунд).
        if let Ok(mut slot) = SHUTDOWN_TX.lock() {
            if let Some(tx) = slot.take() {
                let _ = tx.send(());
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Жёсткий внешний таймаут пробы: задача обязана завершиться, даже если
        // сама проба зависнет (инцидент 0.8.1: родитель повис навсегда).
        let probe_result = match tokio::time::timeout(
            PROBE_TIMEOUT + Duration::from_secs(10),
            probe_new_exe(),
        )
        .await
        {
            Ok(inner) => inner,
            Err(_) => Err("проба не завершилась за отведённое время".to_string()),
        };
        match probe_result {
            Ok(()) => {
                tracing::info!("обновление до v{version} подтверждено пробой /api/version");
                ROLLBACK_WATCH.store(false, std::sync::atomic::Ordering::SeqCst);
                std::process::exit(0);
            }
            Err(e) => {
                // Проба не подтвердила — но вердикт зависит от потомка (0.8.2):
                // если он жив, новый сервер, возможно, просто поднимается —
                // НЕ убиваем его и не откатываем; судьбу решат startup_guard
                // (три неудачных старта подряд) и дашборд. Откатываемся только
                // когда потомок точно мёртв.
                if child_alive() {
                    tracing::warn!(
                        "новое exe не подтвердилось пробой ({e}), но процесс жив — \
                         не убиваем его; если он нежизнеспособен, startup_guard \
                         откатит его после {MAX_FAILED_STARTS} запусков"
                    );
                    ROLLBACK_WATCH.store(false, std::sync::atomic::Ordering::SeqCst);
                    std::process::exit(0);
                }
                tracing::error!(
                    "новое exe не подтвердилось ({e}) и процесс мёртв — \
                     откат на предыдущую версию"
                );
                match restore_backup() {
                    Ok(()) => write_rejected(&version),
                    Err(re) => tracing::error!("не удалось вернуть резервную копию: {re}"),
                }
                ROLLBACK_WATCH.store(false, std::sync::atomic::Ordering::SeqCst);
                schedule_restart_after_swap("автооткат: запущен предыдущий exe");
            }
        }
    });
    Ok(())
}

/// Жив ли потомок, запущенный при подмене exe (0.8.2).
///
/// Консервативно: статус неизвестен или потомка вообще не было — считаем
/// живым. Убивать и откатывать без доказательств смерти нельзя — именно
/// это породило зомби-родителей инцидента 0.8.1.
fn child_alive() -> bool {
    let Ok(mut slot) = SPAWNED_CHILD.lock() else {
        return true;
    };
    match slot.as_mut() {
        Some(child) => match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                tracing::info!("дочерний процесс (новое exe) завершился: {status}");
                false
            }
            Err(e) => {
                tracing::error!("не удалось получить статус дочернего процесса: {e}");
                true
            }
        },
        None => true,
    }
}

/// Loopback-версия адреса для пробы (0.8.2): подключение к 0.0.0.0 на
/// Windows может висеть бесконечно (инцидент: проба не разрешалась ни разу),
/// а 127.0.0.1 резолвится всегда.
fn probe_addr(addr: std::net::SocketAddr) -> std::net::SocketAddr {
    let ip = if addr.ip().is_unspecified() {
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    } else {
        addr.ip()
    };
    std::net::SocketAddr::new(ip, addr.port())
}

/// Пробы нового exe: ждём, пока он привяжет порт и ответит на /api/version.
/// Любой HTTP-ответ считается признаком жизни (код не важен).
///
/// Цикл ограничен дедлайном; вызывающий сторона дополнительно оборачивает
/// пробу жёстким внешним таймаутом. У каждой попытки свой таймаут соединения
/// (0.8.2: раньше connect оставался без таймаута и мог висеть вечно).
async fn probe_new_exe() -> Result<(), String> {
    let addr = probe_addr(*PORT.get().ok_or("адрес сервера неизвестен")?);
    let url = format!("http://{addr}/api/version");
    let deadline = tokio::time::Instant::now() + PROBE_TIMEOUT;
    loop {
        let url = url.clone();
        let resp = tokio::task::spawn_blocking(move || {
            // Отдельный агент: таймаут соединения (0.8.2: раньше connect
            // оставался без таймаута и мог висеть вечно).
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(2))
                .build();
            agent
                .get(&url)
                .set("User-Agent", "ea-tv-server")
                .timeout(Duration::from_secs(3))
                .call()
                .map(|r| r.status())
        })
        .await;
        match resp {
            Ok(Ok(_status)) => return Ok(()),
            Ok(Err(_)) => {
                // Новый exe ещё не поднялся — повторяем до дедлайна.
            }
            Err(e) => return Err(format!("проба упала: {e}")),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("новое exe не ответило за {:?}", PROBE_TIMEOUT));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Фоновая проверка последнего релиза: сразу при старте и далее раз в 30 минут.
pub fn spawn_background() {
    if std::env::var_os("EA_TV_UPDATE_DISABLE").is_some() {
        tracing::info!("обновления отключены (EA_TV_UPDATE_DISABLE)");
        return;
    }
    tokio::spawn(async move {
        loop {
            let _ = check().await;
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

// ---------- HTTP-хендлеры ----------

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

/// GET /api/update/status — статус обновлений для дашборда.
pub async fn status_handler() -> Json<Status> {
    Json(status())
}

/// POST /api/update/check — принудительная проверка последнего релиза.
pub async fn check_handler() -> Result<Json<CachedRelease>, (StatusCode, String)> {
    check()
        .await
        .map(Json)
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))
}

/// POST /api/update/apply — обновить сервер (подмена exe + перезапуск).
pub async fn apply_handler() -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    apply_server()
        .await
        .map_err(|e| (StatusCode::CONFLICT, e))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "message": "сервер обновляется и перезапускается",
    })))
}

/// Ручной откат: вернуть `.old.exe` на место exe и перезапуститься.
///
/// Метку `rejected` НЕ пишем (в отличие от автоотката): пользователь мог
/// откатиться осознанно (например, после проблемного обновления) и применить
/// эту версию снова — препятствовать этому не должны.
pub fn rollback_manual() -> Result<(), String> {
    if !has_backup() {
        return Err("откатывать нечего — нет резервной копии .old.exe".into());
    }
    restore_backup()?;
    schedule_restart_after_swap("ручной откат: запущен предыдущий exe");
    Ok(())
}

/// POST /api/update/rollback — откатить сервер на предыдущую версию.
pub async fn rollback_handler() -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    rollback_manual().map_err(|e| (StatusCode::CONFLICT, e))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "message": "сервер откатывается к предыдущей версии и перезапускается",
    })))
}

/// GET /api/updates/player — закешированный плеерный exe (скачивают плееры).
pub async fn player_file_handler() -> Response {
    match player_asset() {
        Some(path) => match std::fs::read(&path) {
            Ok(bytes) => Response::builder()
                .header("Content-Type", "application/octet-stream")
                .header("Content-Disposition", "attachment; filename=ea-tv-player.exe")
                .header("Cache-Control", "no-store")
                .body(axum::body::Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        None => (
            StatusCode::NOT_FOUND,
            "плеерный бинарник ещё не скачан — подождите проверки обновлений",
        )
            .into_response(),
    }
}

// ---------- WebView2 Runtime: хаб для launcher'а (v0.10.0) ----------

/// URL инсталлятора WebView2 Runtime (с переопределением для тестов).
fn webview2_url() -> String {
    std::env::var("EA_TV_WEBVIEW2_URL").unwrap_or_else(|_| WEBVIEW2_URL.to_string())
}

/// Закэшированный инсталлятор WebView2 Runtime, если он соответствует
/// закреплённому набору (версия в сайдкаре + размер). Иначе None: раздаём
/// только проверенный закреплённый файл, устаревший кэш не рекламируем.
pub fn webview2_asset() -> Option<PathBuf> {
    let dir = updates_dir()?;
    let path = dir.join(WEBVIEW2_ASSET);
    if !path.is_file() {
        return None;
    }
    cache_file_ok(&dir, WEBVIEW2_ASSET, WEBVIEW2_VERSION, WEBVIEW2_SIZE).then_some(path)
}

/// Метаданные набора WebView2 Runtime для launcher'а.
#[derive(Serialize)]
pub struct WebView2Info {
    /// Версия Runtime, которую ставит закреплённый инсталлятор.
    pub version: &'static str,
    /// Размер инсталлятора (байт) — launcher сверяет скачанный файл.
    pub size: u64,
    /// Инсталлятор закеширован и проверен (доступен для скачивания).
    pub ready: bool,
}

/// Информация о наборе WebView2 Runtime (GET /api/updates/webview2/info).
pub fn webview2_info() -> WebView2Info {
    WebView2Info {
        version: WEBVIEW2_VERSION,
        size: WEBVIEW2_SIZE,
        ready: webview2_asset().is_some(),
    }
}

/// Докачать инсталлятор WebView2 Runtime, если его нет в кэше (блокирующий
/// ureq — обёрнут в spawn_blocking). Проверка размера и SHA-256 — внутри
/// download_verified; при несовпадении кэш не трогаем, ошибка наверх.
async fn ensure_webview2() -> Result<(), String> {
    let dir = updates_dir().ok_or("каталог данных не инициализирован")?;
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
        if cache_file_ok(&dir, WEBVIEW2_ASSET, WEBVIEW2_VERSION, WEBVIEW2_SIZE) {
            return Ok(());
        }
        tracing::info!(
            "webview2: скачиваю инсталлятор v{WEBVIEW2_VERSION} ({WEBVIEW2_SIZE} байт) с fwlink Microsoft"
        );
        download_verified(
            &webview2_url(),
            &dir.join(WEBVIEW2_ASSET),
            WEBVIEW2_SIZE,
            WEBVIEW2_DOWNLOAD_TIMEOUT,
            Some(WEBVIEW2_SHA256),
        )
        .map_err(|e| format!("скачивание инсталлятора WebView2 Runtime: {e}"))?;
        // Сайдкар с версией — после успешной загрузки с проверкой. Не удалось
        // записать: не фатально, следующая проверка просто перекачает файл.
        let _ = std::fs::write(sidecar_path(&dir, WEBVIEW2_ASSET), WEBVIEW2_VERSION);
        tracing::info!("webview2: инсталлятор скачан и проверен");
        Ok(())
    })
    .await
    .map_err(|e| format!("внутренняя ошибка: {e}"))?
}

/// Фоновая задача: инсталлятор WebView2 Runtime в кэше — сразу при старте и
/// далее раз в 30 минут (перекачка только при смене закреплённых констант или
/// потере кэша; отдельно от проверки релизов GitHub, чтобы 295 МБ не блокировали
/// её цикл). Отключается вместе с обновлениями (EA_TV_UPDATE_DISABLE).
pub fn spawn_webview2_background() {
    if std::env::var_os("EA_TV_UPDATE_DISABLE").is_some() {
        return;
    }
    tokio::spawn(async move {
        loop {
            if let Err(e) = ensure_webview2().await {
                tracing::error!("webview2: {e}");
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

/// GET /api/updates/webview2/info — метаданные набора для launcher'а.
pub async fn webview2_info_handler() -> Json<WebView2Info> {
    Json(webview2_info())
}

/// GET /api/updates/webview2 — закешированный инсталлятор WebView2 Runtime
/// (скачивает launcher на ТВ-ПК, где интернета нет).
pub async fn webview2_file_handler() -> Response {
    match webview2_asset() {
        Some(path) => match std::fs::read(&path) {
            // Как у плеерного exe: файл читается целиком (~295 МБ в памяти на
            // время раздачи). Параллельные загрузки редки (launcher запускают
            // вручную), память сервера это позволяет.
            Ok(bytes) => Response::builder()
                .header("Content-Type", "application/octet-stream")
                .header(
                    "Content-Disposition",
                    format!("attachment; filename={WEBVIEW2_ASSET}"),
                )
                .header("Cache-Control", "no-store")
                .body(axum::body::Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        None => (
            StatusCode::NOT_FOUND,
            "инсталлятор WebView2 Runtime ещё не скачан сервером — подождите проверки обновлений (до 30 минут) или смотрите лог сервера",
        )
            .into_response(),
    }
}

// ---------- Тесты (этап 11) ----------

#[cfg(test)]
mod tests {
    use super::*;

    /// Каталог данных тестов инициализируется один раз на процесс.
    fn test_dir() -> PathBuf {
        static ONCE: OnceLock<PathBuf> = OnceLock::new();
        ONCE.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("ea-tv-update-tests-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("updates")).unwrap();
            init(&dir);
            dir
        })
        .clone()
    }

    #[test]
    fn next_count_resets_after_window() {
        let now = 1_000_000;
        // Нет предыдущей попытки — первая.
        assert_eq!(next_count(None, now), 1);
        // Свежая попытка внутри окна — счётчик растёт.
        let fresh = Attempts { count: 2, at: now - 60 };
        assert_eq!(next_count(Some(&fresh), now), 3);
        // Давняя попытка (за окном) — сброс: это плановая перезагрузка.
        let stale = Attempts { count: 2, at: now - ATTEMPT_WINDOW_SECS - 1 };
        assert_eq!(next_count(Some(&stale), now), 1);
    }

    #[test]
    fn rejected_marker_ttls_out() {
        let dir = test_dir();
        let path = dir.join("updates").join("rejected");
        let now = now_secs();

        // Свежая метка — версия читается.
        std::fs::write(
            &path,
            serde_json::to_string(&Rejected { version: "9.9.9".into(), at: now }).unwrap(),
        )
        .unwrap();
        assert_eq!(read_rejected().as_deref(), Some("9.9.9"));

        // Протухшая метка — не читается и удаляется.
        std::fs::write(
            &path,
            serde_json::to_string(&Rejected {
                version: "9.9.9".into(),
                at: now - REJECT_TTL_SECS - 10,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(read_rejected(), None);
        assert!(!path.exists());
    }

    #[test]
    fn applied_marker_requires_nonempty() {
        let dir = test_dir();
        let path = dir.join("updates").join("applied");
        std::fs::write(&path, "  1.2.3\n").unwrap();
        assert_eq!(read_applied().as_deref(), Some("1.2.3"));
        std::fs::write(&path, "   \n").unwrap();
        assert_eq!(read_applied(), None);
        std::fs::remove_file(&path).ok();
    }

    /// Кэш валиден только по паре «версия (сайдкар) + размер»: инцидент
    /// 0.8.1 показал, что одного размера недостаточно.
    #[test]
    fn cache_file_keyed_by_version_not_size() {
        let dir = test_dir().join("updates");
        let name = "cache_test.exe";
        let sidecar = dir.join(format!("{name}.version"));
        // Файл нужного размера, но без сайдкара — не валиден.
        std::fs::write(dir.join(name), [0u8; 16]).unwrap();
        assert!(!cache_file_ok(&dir, name, "0.8.1", 16));
        // Сайдкар с чужой версией — не валиден.
        std::fs::write(&sidecar, "0.8.0").unwrap();
        assert!(!cache_file_ok(&dir, name, "0.8.1", 16));
        // Версия и размер совпали — валиден (пробелы/перевод строки — ок).
        std::fs::write(&sidecar, "0.8.1\n").unwrap();
        assert!(cache_file_ok(&dir, name, "0.8.1", 16));
        // Размер не совпал — не валиден.
        assert!(!cache_file_ok(&dir, name, "0.8.1", 17));
        std::fs::remove_file(dir.join(name)).ok();
        std::fs::remove_file(&sidecar).ok();
    }

    #[test]
    fn probe_addr_loops_back_unspecified() {
        use std::net::SocketAddr;
        let any4: SocketAddr = "0.0.0.0:8080".parse().unwrap();
        assert_eq!(probe_addr(any4), "127.0.0.1:8080".parse().unwrap());
        let any6: SocketAddr = "[::]:8080".parse().unwrap();
        assert_eq!(probe_addr(any6), "127.0.0.1:8080".parse().unwrap());
        // Конкретный IP не трогаем.
        let specific: SocketAddr = "192.168.77.242:8080".parse().unwrap();
        assert_eq!(probe_addr(specific), specific);
    }

    #[test]
    fn retry_io_succeeds_after_failures() {
        let mut attempts = 0;
        let res = retry_io("test", || {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::other("временная блокировка"))
            } else {
                Ok(())
            }
        });
        assert!(res.is_ok());
        assert_eq!(attempts, 3);
    }

    /// SHA-256 файла — проверка загрузки инсталлятора WebView2 Runtime
    /// (закреплённый хэш обязан совпасть с эталоном с fwlink). Векторы —
    /// стандартные тест-векторы FIPS 180-4.
    #[test]
    fn file_sha256_known_vectors() {
        let dir = test_dir();
        let empty = dir.join("sha_empty.bin");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            file_sha256(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let abc = dir.join("sha_abc.bin");
        std::fs::write(&abc, b"abc").unwrap();
        assert_eq!(
            file_sha256(&abc).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Блок больше 64 КБ — hasher обязан обработать несколько буферов.
        let big = dir.join("sha_big.bin");
        let data = vec![0xABu8; 200 * 1024];
        std::fs::write(&big, &data).unwrap();
        let mut hasher = sha2::Sha256::new();
        use sha2::Digest;
        hasher.update(&data);
        assert_eq!(file_sha256(&big).unwrap(), format!("{:x}", hasher.finalize()));
        std::fs::remove_file(&empty).ok();
        std::fs::remove_file(&abc).ok();
        std::fs::remove_file(&big).ok();
    }

    /// Метаданные WebView2 Runtime для launcher'а: закреплённые версия и
    /// размер; в свежем тестовом каталоге инсталлятора нет — ready=false.
    #[test]
    fn webview2_info_shape() {
        let _ = test_dir();
        let info = webview2_info();
        assert_eq!(info.version, WEBVIEW2_VERSION);
        assert_eq!(info.size, WEBVIEW2_SIZE);
        assert!(!info.ready); // инсталлятор в тестовый каталог не клали
        assert!(webview2_asset().is_none());
    }
}
