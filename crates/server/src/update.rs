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

/// Код выхода при самообновлении в служебном режиме: WinSW считает ненулевой
/// выход процесса отказом и через `<onfailure action="restart">` поднимает
/// службу заново — уже с новым exe.
const EXIT_RESTART: i32 = 1001;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
/// Последняя ошибка проверки — для дашборда.
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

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
    let resp = ureq::get(&api_url())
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
        let cached_ok = std::fs::metadata(&path).map(|m| m.len() == a.size).unwrap_or(false);
        if !cached_ok {
            download(&a.browser_download_url, &path, a.size)
                .map_err(|e| format!("скачивание {name}: {e}"))?;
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

/// Скачать файл по URL во временный .part и атомарно переименовать.
///
/// Имя .part уникально (pid + счётчик): параллельные проверки (фоновая при
/// старте и ручной POST /api/update/check) не должны коллизировать одним
/// временным файлом — иначе проигравший гонку не сможет сделать rename.
fn download(url: &str, path: &Path, size: u64) -> Result<(), String> {
    let seq = DOWNLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let part = path.with_file_name(format!(
        "{}.{}.{}.part",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        seq
    ));
    let result = (|| -> Result<(), String> {
        let resp = ureq::get(url)
            .set("User-Agent", "ea-tv-server")
            .timeout(DOWNLOAD_TIMEOUT)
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
        std::fs::rename(&part, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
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
    }
}

/// Информация об обновлении для ответа плееру (None — плеерного exe в кэше нет).
pub fn player_info() -> Option<shared::UpdateInfo> {
    let cache = read_cache()?;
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

/// Самообновление сервера: подменить exe закешированным и перезапуститься.
///
/// Порядок: текущий exe откладывается в `.old.exe`, новый копируется на его
/// место, пишется метка применённой версии, запускается новый процесс, старый
/// выходит. В служебном режиме (`EA_TV_SERVICE=1`, ставит WinSW) процесс не
/// спавним: выходим с ненулевым кодом, а служба поднимает нас заново уже с
/// новым exe (`<onfailure action="restart">`). Защита от цикла: версия
/// применяется только один раз (метка `updates/applied`) — сломанный бинарник
/// не зациклит перезапуски.
pub async fn apply_server() -> Result<(), String> {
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

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let backup = with_name(&exe, "ea-tv-server.old.exe");
    let _ = std::fs::remove_file(&backup);
    std::fs::rename(&exe, &backup)
        .map_err(|e| format!("не удалось отложить текущий exe: {e}"))?;
    if let Err(e) = std::fs::copy(&src, &exe) {
        // Не получилось — возвращаем старый exe на место.
        let _ = std::fs::rename(&backup, &exe);
        return Err(format!("не удалось скопировать новый exe: {e}"));
    }
    std::fs::write(&marker, &cache.version).map_err(|e| e.to_string())?;

    if std::env::var_os("EA_TV_SERVICE").is_some() {
        // Служебный режим (WinSW: <env name="EA_TV_SERVICE" value="1"/>):
        // ненулевой выход WinSW трактует как отказ процесса и через
        // <onfailure action="restart"> поднимает службу заново — уже с новым
        // exe (~10 с). Без спавна потомка: никаких двойных процессов и удержания
        // порта старым процессом.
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

    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(&exe);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.spawn()
        .map_err(|e| format!("не удалось запустить новый процесс: {e}"))?;

    // Даём HTTP-ответу дойти до браузера и выходим (новый процесс займёт порт
    // с повтором — см. bind-retry в main).
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        std::process::exit(0);
    });
    Ok(())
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