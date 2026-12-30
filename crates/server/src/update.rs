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
//!   слушатель и пробует новое (`/api/version` до 30 c); не ответило —
//!   снимает новый exe, возвращает `.old.exe` на место и запускает его;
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
        can_rollback: has_backup(),
        rolled_back: read_rejected(),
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
    if let Some(r) = rejected_path() {
        let _ = std::fs::rename(&exe, &r);
    }
    std::fs::rename(&backup, &exe)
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
/// пробует новое exe (`/api/version` до PROBE_TIMEOUT): ответило — выходим,
/// не ответило — убиваем новый процесс, возвращаем `.old.exe` на место и
/// запускаем его (автооткат, этап 11).
///
/// Защита от цикла: версия применяется только один раз (метка `updates/applied`);
/// автоматически откатанная версия не применяется повторно в течение суток
/// (метка `updates/rejected`).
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
        match probe_new_exe().await {
            Ok(()) => {
                tracing::info!("обновление до v{version} подтверждено пробой /api/version");
                std::process::exit(0);
            }
            Err(e) => {
                tracing::error!(
                    "новое exe не подтвердилось ({e}) — откат на предыдущую версию"
                );
                if let Ok(mut slot) = SPAWNED_CHILD.lock() {
                    if let Some(mut child) = slot.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
                match restore_backup() {
                    Ok(()) => write_rejected(&version),
                    Err(re) => tracing::error!("не удалось вернуть резервную копию: {re}"),
                }
                schedule_restart_after_swap("автооткат: запущен предыдущий exe");
            }
        }
    });
    Ok(())
}

/// Пробы нового exe: ждём, пока он привяжет порт и ответит на /api/version.
/// Любой HTTP-ответ считается признаком жизни (код не важен).
async fn probe_new_exe() -> Result<(), String> {
    let addr = *PORT.get().ok_or("адрес сервера неизвестен")?;
    let url = format!("http://{addr}/api/version");
    let deadline = tokio::time::Instant::now() + PROBE_TIMEOUT;
    loop {
        let url = url.clone();
        let resp = tokio::time::timeout(
            deadline.saturating_duration_since(tokio::time::Instant::now()),
            tokio::task::spawn_blocking(move || {
                ureq::get(&url)
                    .set("User-Agent", "ea-tv-server")
                    .timeout(Duration::from_secs(3))
                    .call()
                    .map(|r| r.status())
            }),
        )
        .await;
        match resp {
            Ok(Ok(Ok(_status))) => return Ok(()),
            Ok(Ok(Err(_))) => {
                // Новый exe ещё не поднялся — повторяем до дедлайна.
            }
            Ok(Err(e)) => return Err(format!("проба упала: {e}")),
            Err(_) => return Err(format!("новое exe не ответило за {:?}", PROBE_TIMEOUT)),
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
}
