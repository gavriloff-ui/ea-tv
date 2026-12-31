//! Синхронизация с сервером: плейлист, кэш роликов, heartbeat, оффлайн-режим,
//! расписание сна/пробуждения.
//!
//! Работает в отдельном потоке: раз в несколько секунд опрашивает
//! `GET /api/player/state`, докачивает недостающие ролики в `cache/` и
//! шлёт события в цикл окон (winit proxy). Если сервер недоступен —
//! играет из кэша (последняя известная очередь хранится в `cache/queue.json`).
//!
//! Расписание (v0.6.0): в назначенное «отбой» плеер усыпляет ПК (S3),
//! а на «пробуждение» регистрируется задача в планировщике Windows
//! (RTC-таймер, WakeToRun) — она поднимает ПК из сна без WOL.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use serde::{Deserialize, Serialize};
use shared::{DeviceSchedule, Heartbeat, PlayerStateResponse, PlayerStatus, UpdateInfo, version_gt};
use winit::event_loop::EventLoopProxy;

use crate::SyncEvent;

/// Период опроса сервера.
const POLL: Duration = Duration::from_secs(5);

/// Минимум свободного места на диске плеера для загрузки новых роликов.
const MIN_FREE_CACHE: u64 = 200 * 1024 * 1024; // 200 MiB

/// Конфигурация плеера: config.json рядом с exe (+ переопределение аргументами).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// Адрес сервера, например "http://192.168.1.10:8080". None — локальный режим.
    pub server: Option<String>,
    /// Локальный ролик (локальный режим или запасной, если сервер не назначил плейлист).
    pub video: Option<PathBuf>,
    /// Постоянный идентификатор этого плеера (генерируется при первом запуске).
    pub device_id: Option<String>,
    /// Имя устройства на дашборде (задаёт установщик плеера; по умолчанию — hostname).
    #[serde(default)]
    pub name: Option<String>,
}

fn config_path() -> PathBuf {
    crate::exe_dir().unwrap_or_else(|_| PathBuf::from("."))
        .join("config.json")
}

pub(crate) fn cache_dir() -> PathBuf {
    crate::exe_dir().unwrap_or_else(|_| PathBuf::from("."))
        .join("cache")
}

/// Прочитать config.json; если device_id нет — сгенерировать и сохранить.
pub fn load_config() -> Config {
    let path = config_path();
    let mut cfg: Config = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();

    if cfg.device_id.is_none() {
        cfg.device_id = Some(generate_device_id());
        save_config(&cfg);
    }
    cfg
}

/// Записать config.json рядом с exe.
pub fn save_config(cfg: &Config) {
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(config_path(), json);
    }
}

fn generate_device_id() -> String {
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:016x}-{:x}", ns, std::process::id())
}

/// Поток синхронизации: крутится вечно, ошибки сервера не роняют плеер.
pub fn spawn(proxy: EventLoopProxy<SyncEvent>, cfg: Config) {
    std::thread::Builder::new()
        .name("sync".into())
        .spawn(move || {
            let start = Instant::now(); // для uptime в heartbeat
            let mut last_sig: Option<String> = None;
            let mut last_vol: Option<u8> = None;
            let mut last_min: Option<u32> = None; // локальные минуты суток (для «отбоя»)
            let mut last_sched: Option<String> = None; // подпись расписания (для задачи сна)
            loop {
                let sig = match &cfg.server {
                    Some(url) => poll_server(
                        &proxy,
                        url,
                        &cfg,
                        &mut last_sig,
                        &mut last_vol,
                        start,
                        &mut last_min,
                        &mut last_sched,
                    ),
                    None => {
                        // Локальный режим: один раз отдать видео из конфига.
                        if let Some(video) = &cfg.video {
                            if video.is_file() && last_sig.is_none() {
                                last_sig = Some("local".into());
                                let _ = proxy.send_event(SyncEvent::LocalVideo(video.clone()));
                            }
                        }
                        None
                    }
                };
                let _ = sig;
                std::thread::sleep(POLL);
            }
        })
        .expect("поток синхронизации не запущен");
}

/// Локальные «минуты суток» и день недели (Пн=0..Вс=6) по системным часам.
fn local_now() -> (u32, u32) {
    use chrono::{Datelike, Timelike};
    let d = chrono::Local::now();
    let mins = d.hour() * 60 + d.minute();
    // weekday(): Пн=1..Вс=7 — переводим в Пн=0..Вс=6.
    (mins, d.weekday().number_from_monday() - 1)
}

/// «HH:MM» → минуты суток; None при разборе ошибки.
fn hhmm_to_min(s: &str) -> Option<u32> {
    let (h, m) = s.split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    if h < 24 && m < 60 {
        Some(h * 60 + m)
    } else {
        None
    }
}

/// Расписание: зарегистрировать/обновить задачу пробуждения и, если пора,
/// отправить плеер спать. Вызывается каждый опрос.
fn apply_schedule(
    proxy: &EventLoopProxy<SyncEvent>,
    schedule: &Option<DeviceSchedule>,
    last_min: &mut Option<u32>,
    last_sched: &mut Option<String>,
) {
    // Задача в планировщике — пересоздаём только при изменении расписания.
    let sig = schedule
        .as_ref()
        .map(|s| format!("{}|{}|{}", s.wake_time, s.sleep_time, s.days));
    if sig != *last_sched {
        *last_sched = sig.clone();
        match schedule {
            Some(s) => match register_wake_task(s) {
                Ok(()) => tracing::info!(
                    "расписание: отбой {}, пробуждение {} — задача «EA-TV-Wake» зарегистрирована",
                    s.sleep_time,
                    s.wake_time
                ),
                Err(e) => tracing::warn!("не удалось зарегистрировать задачу пробуждения: {e}"),
            },
            None => {
                remove_wake_task();
                tracing::info!("расписание убрано — задача «EA-TV-Wake» удалена");
            }
        }
    }

    let Some(sched) = schedule else {
        *last_min = None;
        return;
    };
    let (now_min, weekday) = local_now();
    let prev = last_min.replace(now_min);
    // День работы: маска 0 — каждый день; иначе бит дня (Пн=1..Вс=64).
    let day_ok = sched.days == 0 || (sched.days & (1 << weekday)) != 0;
    if !day_ok {
        return;
    }
    let (Some(sleep_at), Some(prev)) = (hhmm_to_min(&sched.sleep_time), prev) else {
        return;
    };
    // Сон при «пересечении» времени отбоя: prev <= sleep < now (оба в минутах
    // суток). После пробуждения часы прыгают вперёд (now < prev) — не спим.
    let crossed = if now_min >= prev {
        prev <= sleep_at && sleep_at < now_min
    } else {
        false // скачок часов (проснулись после сна) — пропускаем
    };
    if crossed {
        tracing::info!("расписание: время отбоя {} — ухожу в сон", sched.sleep_time);
        let _ = proxy.send_event(SyncEvent::Sleep);
    }
}

/// Задача планировщика Windows «EA-TV-Wake»: ежедневный запуск плеера в
/// wake_time с RTC-таймером (WakeToRun) — будит ПК из S3 без WOL.
/// Задача — для текущего пользователя (явный principal Interactive): задачу
/// на другого пользователя непривилегированный зарегистрировать не может
/// (тот же класс сбоя, что и с watchdog-задачами — инцидент 2026-12-31).
#[cfg(windows)]
fn register_wake_task(sched: &DeviceSchedule) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let script = format!(
        "$u = [Security.Principal.WindowsIdentity]::GetCurrent().Name; \
         $pr = New-ScheduledTaskPrincipal -UserId $u -LogonType Interactive -RunLevel Limited; \
         $a = New-ScheduledTaskAction -Execute '{}'; \
         $t = New-ScheduledTaskTrigger -Daily -At '{}'; \
         $s = New-ScheduledTaskSettingsSet -WakeToRun -AllowStartIfOnBatteries \
              -DontStopIfGoingOnBatteries; \
         Register-ScheduledTask -TaskName 'EA-TV-Wake' -Action $a -Trigger $t \
             -Settings $s -Principal $pr -Force | Out-Null",
        crate::watchdog::escape_ps_single(&exe.to_string_lossy()),
        sched.wake_time
    );
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status()?;
    anyhow::ensure!(status.success(), "Register-ScheduledTask завершился с ошибкой");
    Ok(())
}

#[cfg(not(windows))]
fn register_wake_task(_sched: &DeviceSchedule) -> anyhow::Result<()> {
    anyhow::bail!("расписание работает только на Windows")
}

#[cfg(windows)]
fn remove_wake_task() {
    let script = "Unregister-ScheduledTask -TaskName 'EA-TV-Wake' -Confirm:$false -ErrorAction SilentlyContinue";
    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .creation_flags(0x0800_0000)
        .status();
}

#[cfg(not(windows))]
fn remove_wake_task() {}

/// Уснуть (S3). Блокирует поток до пробуждения: при S3 процесс «замирает»
/// вместе с системой и продолжает с того же места.
///
/// ES_SYSTEM_REQUIRED, который держит главный поток, не мешает: он блокирует
/// только автоматический сон по простою, явный SetSuspendState проходит.
#[cfg(windows)]
pub fn go_to_sleep() {
    use windows::Win32::System::Power::SetSuspendState;
    // (Hibernate = нет, ForceCritical = нет, DisableWakeEvent = нет —
    //  RTC-таймер из задачи «EA-TV-Wake» должен сработать.)
    let (ok, err) = unsafe {
        let ok = SetSuspendState(0, 0, 0);
        (ok, windows::Win32::Foundation::GetLastError())
    };
    if ok == 0 {
        tracing::error!("SetSuspendState: код ошибки {}", err.0);
    } else {
        tracing::info!("сон завершён — система проснулась");
    }
}

#[cfg(not(windows))]
pub fn go_to_sleep() {
    tracing::warn!("сон доступен только на Windows");
}

/// Один опрос сервера; возвращает подпись очереди (для дедупликации).
fn poll_server(
    proxy: &EventLoopProxy<SyncEvent>,
    server: &str,
    cfg: &Config,
    last_sig: &mut Option<String>,
    last_vol: &mut Option<u8>,
    start: Instant,
    last_min: &mut Option<u32>,
    last_sched: &mut Option<String>,
) -> Option<String> {
    let device_id = cfg.device_id.clone().unwrap_or_default();
    let result = fetch_state(server, &device_id);
    let mut hb_error: Option<String> = None;

    match result {
        Ok(state) => {
            // Команды с сервера (пульт): пересылаем в цикл окон, там выполнится
            // и уйдёт ack.
            for pc in state.commands {
                let _ = proxy.send_event(SyncEvent::Command(pc.id, pc.command));
            }
            // Громкость с сервера — применяем при изменении.
            if *last_vol != Some(state.volume) {
                *last_vol = Some(state.volume);
                let _ = proxy.send_event(SyncEvent::Volume(state.volume));
            }
            // Расписание сна/пробуждения: задача в планировщике + авто сон.
            apply_schedule(proxy, &state.schedule, last_min, last_sched);

            // Автообновление: на сервере более новый плеер — скачаем и
            // перезапустимся; иначе — уборка файлов прошлого обновления.
            maybe_update(proxy, server, state.update.as_ref());

            let queue = match &state.playlist {
                Some(detail) => {
                    save_queue(&detail.items.iter().map(|i| i.media_id).collect::<Vec<_>>());
                    let cache = cache_dir();
                    let mut paths = Vec::new();
                    let mut dl_error: Option<String> = None;
                    for item in &detail.items {
                        match ensure_cached(server, item.media_id, &cache, item.size) {
                            Ok(p) => paths.push(p),
                            Err(e) => {
                                tracing::warn!("не удалось скачать ролик {}: {e}", item.media_id);
                                if dl_error.is_none() {
                                    dl_error = Some(e.to_string());
                                }
                            }
                        }
                    }
                    // Этап 13: плейлист загружен успешно — убираем из кэша
                    // файлы роликов, удалённых из библиотеки (сироты).
                    let ids: std::collections::HashSet<i64> =
                        detail.items.iter().map(|i| i.media_id).collect();
                    cleanup_orphans(&cache, &ids);
                    // Ошибки загрузки показываем в дашборде через heartbeat.
                    hb_error = dl_error;
                    Some(paths)
                }
                // Плейлист не назначен: локальный ролик из конфига, если есть.
                None => cfg
                    .video
                    .as_ref()
                    .filter(|v| v.is_file())
                    .cloned()
                    .map(|v| vec![v]),
            };

            let status = match &queue {
                Some(paths) if !paths.is_empty() => PlayerStatus::Playing,
                _ if hb_error.is_some() => PlayerStatus::Error,
                _ => PlayerStatus::Idle,
            };
            let sig = queue
                .as_ref()
                .map(|paths| paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("|"));
            if sig.as_deref() != last_sig.as_deref() {
                *last_sig = sig;
                if let Some(paths) = queue {
                    let _ = proxy.send_event(SyncEvent::Queue(paths));
                }
            }

            let _ = send_heartbeat(
                server,
                &device_id,
                status,
                hb_error,
                start.elapsed().as_secs(),
                cfg.name.as_deref(),
            );
        }
        Err(e) => {
            tracing::warn!("сервер недоступен ({e}) — играю из кэша");
            // Оффлайн: последняя известная очередь, только уже скачанные файлы.
            if let Some(paths) = cached_queue() {
                let sig = Some(format!(
                    "offline|{}",
                    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("|")
                ));
                if sig != *last_sig {
                    *last_sig = sig;
                    let _ = proxy.send_event(SyncEvent::Queue(paths));
                }
            }
        }
    }
    last_sig.clone()
}

// ---------- Метка жизни (этап 14) ----------

/// Записать метку жизни `alive` (unix-секунды) в каталог кэша. Watchdog
/// (задача EA-TV-Watchdog) следит за возрастом метки: протухла — плеер завис.
fn write_alive(cache: &Path) {
    let _ = std::fs::write(cache.join("alive"), unix_now().to_string());
}

/// Возраст метки жизни в секундах; None — файла нет или он не читается.
pub(crate) fn alive_age(cache: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(cache.join("alive")).ok()?;
    let ts: u64 = text.trim().parse().ok()?;
    Some(unix_now().saturating_sub(ts))
}

/// Обновить метку жизни (рядом с exe, в каталоге кэша).
pub fn touch_alive() {
    let _ = std::fs::create_dir_all(cache_dir());
    write_alive(&cache_dir());
}

/// Возраст метки жизни в секундах; None — метка отсутствует/нечитаема.
pub fn alive_age_secs() -> Option<u64> {
    alive_age(&cache_dir())
}

/// Поток метки жизни: обновляет `alive` раз в 10 секунд. Отдельный поток —
/// зависание потока синхронизации (сеть) не должно влиять на метку. После
/// пробуждения из S3 поток продолжается с того же места и обновляет метку в
/// течение 10 секунд.
pub fn spawn_alive_heartbeat() {
    std::thread::Builder::new()
        .name("alive".into())
        .spawn(|| loop {
            touch_alive();
            std::thread::sleep(Duration::from_secs(10));
        })
        .ok();
}

// ---------- Автообновление плеера (v0.7.0) ----------

/// Метка попытки обновления: одна и та же версия — не чаще раза в 24 часа.
#[derive(Debug, Serialize, Deserialize)]
struct UpdateAttempt {
    version: String,
    /// Unix-время попытки (секунды).
    at: u64,
}

fn attempt_path() -> PathBuf {
    cache_dir().join("update-attempt.json")
}

/// Сколько держать `.old.exe` после обновления (страховка отката): пока
/// метка попытки свежее этого возраста, бэкап не удаляем — новый exe ещё
/// не доказал, что жив.
const BACKUP_KEEP_SECS: u64 = 120;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Идёт ли подтверждение только что применённого обновления: метка попытки
/// указывает на текущую версию и свежее BACKUP_KEEP_SECS.
fn backup_pending_confirm() -> bool {
    let Ok(text) = std::fs::read_to_string(attempt_path()) else {
        return false;
    };
    let Ok(a) = serde_json::from_str::<UpdateAttempt>(&text) else {
        return false;
    };
    a.version == env!("CARGO_PKG_VERSION") && unix_now().saturating_sub(a.at) < BACKUP_KEEP_SECS
}

/// Удалить exe прошлого обновления (`.old.exe`) — лучший усилиями.
///
/// Этап 11: бэкап НЕ удаляется, пока идёт подтверждение обновления
/// (см. `backup_pending_confirm`) — .old.exe служит страховкой отката.
pub fn cleanup_old_exe() {
    if backup_pending_confirm() {
        return;
    }
    let Some(dir) = crate::exe_dir().ok() else { return };
    let old = dir.join("ea-tv-player.old.exe");
    if old.is_file() {
        match std::fs::remove_file(&old) {
            Ok(()) => tracing::info!("старый exe удалён: {}", old.display()),
            Err(e) => tracing::warn!("не удалось удалить старый exe: {e}"),
        }
    }
}

/// Подтверждение обновления (этап 11): если метка попытки указывает на
/// текущую версию и ей больше BACKUP_KEEP_SECS (новый exe стабильно живёт) —
/// снимаем метку; тогда `cleanup_old_exe` удалит и .old.exe.
fn confirm_update() {
    let Ok(text) = std::fs::read_to_string(attempt_path()) else {
        return;
    };
    let Ok(a) = serde_json::from_str::<UpdateAttempt>(&text) else {
        return;
    };
    if a.version != env!("CARGO_PKG_VERSION") {
        return;
    }
    if unix_now().saturating_sub(a.at) < BACKUP_KEEP_SECS {
        return;
    }
    let _ = std::fs::remove_file(attempt_path());
    tracing::info!("обновление до v{} подтверждено — метка снята", a.version);
}

/// Автообновление: сервер предложил версию новее текущей — скачиваем новый
/// exe с сервера (сервер — хаб обновлений), подменяем себя и перезапускаемся.
///
/// Защита от зацикливания: для одной и той же версии повторяем попытку не
/// чаще раза в 24 часа (`cache/update-attempt.json`); если после замены
/// новый exe не запустится — метка не даст бесконечно обновляться обратно.
fn maybe_update(proxy: &EventLoopProxy<SyncEvent>, server: &str, info: Option<&UpdateInfo>) {
    let _ = proxy; // перезапуск через новый процесс, событие не нужно
    let Some(info) = info else {
        confirm_update();
        cleanup_old_exe();
        return;
    };
    let current = env!("CARGO_PKG_VERSION");
    if !version_gt(&info.latest, current) {
        confirm_update();
        cleanup_old_exe();
        return;
    }

    // Подтверждение предыдущего обновления (этап 11): текущая версия — та,
    // на которую мы обновлялись, и ей уже больше BACKUP_KEEP_SECS — метка
    // больше не нужна (и .old.exe будет удалён cleanup_old_exe).
    confirm_update();

    // Попытка для этой версии была недавно — не повторяем (защита от цикла).
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(text) = std::fs::read_to_string(attempt_path()) {
        if let Ok(a) = serde_json::from_str::<UpdateAttempt>(&text) {
            if a.version == info.latest && now.saturating_sub(a.at) < 24 * 3600 {
                tracing::warn!(
                    "обновление до v{} уже пробовали <24 ч назад — пропускаю",
                    info.latest
                );
                return;
            }
        }
    }

    tracing::info!("доступно обновление плеера v{} → v{}", current, info.latest);
    let result = (|| -> anyhow::Result<()> {
        let exe = std::env::current_exe()?;
        let dir = exe
            .parent()
            .map(|d| d.to_path_buf())
            .ok_or_else(|| anyhow::anyhow!("неизвестен каталог exe"))?;

        // Полный URL: сервер отдаёт относительный путь, собираем от своей базы.
        let url = if info.url.starts_with("http") {
            info.url.clone()
        } else {
            format!("{server}{}", info.url)
        };

        // 1. Скачиваем новый exe рядом с собой во временный файл.
        let new_path = dir.join("ea-tv-player.new.exe");
        let _ = std::fs::remove_file(&new_path);
        let resp = ureq::get(&url)
            .timeout(Duration::from_secs(600))
            .call()?;
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&new_path)?;
            std::io::copy(&mut resp.into_reader(), &mut file)?;
            file.flush()?;
        }
        let new_size = std::fs::metadata(&new_path)?.len();
        if let Some(expect) = info.size {
            if new_size != expect {
                let _ = std::fs::remove_file(&new_path);
                anyhow::bail!("размер обновления не совпал: {new_size} из {expect}");
            }
        }

        // 2. Метка попытки — ДО подмены: даже если замена упадёт на середине,
        // цикл «обновился → не запустился → обновились обратно» невозможен.
        let attempt = UpdateAttempt { version: info.latest.clone(), at: now };
        let _ = std::fs::create_dir_all(cache_dir());
        if let Ok(text) = serde_json::to_string(&attempt) {
            let _ = std::fs::write(attempt_path(), text);
        }

        // 3. Подмена: текущий exe → .old.exe, новый → на его место.
        let old_path = dir.join("ea-tv-player.old.exe");
        let _ = std::fs::remove_file(&old_path);
        std::fs::rename(&exe, &old_path)?;
        if let Err(e) = std::fs::rename(&new_path, &exe) {
            // Не получилось — возвращаем старый exe на место.
            let _ = std::fs::rename(&old_path, &exe);
            return Err(e.into());
        }

        // 4. Запускаем новый процесс (без окна) и коротко проверяем живучесть:
        //    сломанный бинарник обычно падает сразу (отсутствует DLL, паника
        //    на старте). Не выжил — этап 11: откатываем .old.exe на место и
        //    запускаем его. Метка попытки записана ДО подмены — повтор той же
        //    версии не раньше чем через 24 ч, цикл откатов невозможен.
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new(&exe);
        cmd.current_dir(&dir);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd.spawn()?;

        // Окно проверки короткое (~2 с): новый процесс ждёт освобождения
        // мьютекса единственного экземпляра, который держим мы, — долгое
        // ожидание привело бы к ложному откату живого обновления.
        std::thread::sleep(Duration::from_secs(2));
        if let Some(status) = child.try_wait().ok().flatten() {
            tracing::error!(
                "новый exe плеера завершился сразу ({status}) — откат на предыдущую версию"
            );
            if old_path.is_file() && std::fs::rename(&old_path, &exe).is_ok() {
                let mut back = std::process::Command::new(&exe);
                back.current_dir(&dir);
                #[cfg(windows)]
                back.creation_flags(0x0800_0000);
                if back.spawn().is_ok() {
                    tracing::info!("откат выполнен — запущен предыдущий exe");
                } else {
                    tracing::error!("не удалось запустить восстановленный exe");
                }
            } else {
                tracing::error!("откат не удался — нет резервной копии .old.exe");
            }
            std::process::exit(1);
        }

        tracing::info!("плеер обновлён до v{} — перезапуск", info.latest);
        std::process::exit(0);
    })();
    if let Err(e) = result {
        tracing::error!("не удалось обновить плеер: {e}");
    }
}

fn fetch_state(server: &str, device_id: &str) -> anyhow::Result<PlayerStateResponse> {
    let url = format!("{server}/api/player/state?device={device_id}");
    let resp = ureq::get(&url)
        .timeout(Duration::from_secs(10))
        .call()?;
    Ok(resp.into_json()?)
}

fn send_heartbeat(
    server: &str,
    device_id: &str,
    status: PlayerStatus,
    error: Option<String>,
    uptime_secs: u64,
    name: Option<&str>,
) -> anyhow::Result<()> {
    let hb = Heartbeat {
        device_id: device_id.to_string(),
        status,
        current_media: None,
        error,
        uptime_secs,
        name: name.map(str::to_string),
    };
    let resp = ureq::post(&format!("{server}/api/player/heartbeat"))
        .timeout(Duration::from_secs(10))
        .send_json(serde_json::to_value(&hb)?)?;
    let _ = resp.into_string()?;
    Ok(())
}

/// Ролик в кэше: `<cache>/<media_id>.mp4`. Если есть и размер совпадает с
/// ожидаемым — отдаём как есть; размер не совпал (ролик заменили на
/// сервере) — перекачиваем. Иначе качаем целиком во временный .part и
/// переименовываем (атомарность).
///
/// Этап 13: `expected_size` — размер из плейлиста (media.size), 0 — неизвестен
/// (старый сервер). При загрузке объём дополнительно сверяется с
/// Content-Length сервера; не совпал — файл не сохраняется.
fn ensure_cached(
    server: &str,
    media_id: i64,
    cache: &Path,
    expected_size: i64,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(cache)?;
    let path = cache.join(format!("{media_id}.mp4"));
    if path.is_file() {
        // Этап 13: сверка кэша по размеру — устаревший/битый файл
        // перекачается сам (раньше кэш проверялся только по факту наличия).
        // Старый файл НЕ удаляем заранее: новый качается в .part и
        // атомарно заменяет его в конце — если загрузка упадёт, кэш
        // останется прежним.
        let actual = std::fs::metadata(&path)?.len();
        if expected_size <= 0 || actual == expected_size as u64 {
            return Ok(path);
        }
        tracing::info!(
            "кэш {media_id}.mp4: размер {actual} != {expected_size} — перекачиваю"
        );
    }
    // Диск кончился — не начинаем загрузку, оставляем место под работающий кэш.
    if let Some(free) = disk_space::DiskSpace::new(cache).ok().map(|d| d.available) {
        if free < MIN_FREE_CACHE {
            anyhow::bail!(
                "мало места на диске: свободно {} MiB (нужно {} MiB)",
                free / (1024 * 1024),
                MIN_FREE_CACHE / (1024 * 1024)
            );
        }
    }
    let url = format!("{server}/media/{media_id}/file");
    let resp = ureq::get(&url)
        .timeout(Duration::from_secs(300))
        .call()?;
    // Ожидаемый объём: из плейлиста, иначе из Content-Length сервера
    // (ureq 2.x: Response::header — одиночный заголовок, не map).
    let expect = if expected_size > 0 {
        Some(expected_size as u64)
    } else {
        resp.header("content-length").and_then(|s| s.parse().ok())
    };
    let part = cache.join(format!("{media_id}.mp4.part"));
    let result = (|| -> anyhow::Result<()> {
        let mut file = std::fs::File::create(&part)?;
        let copied = std::io::copy(&mut resp.into_reader(), &mut file)?;
        use std::io::Write;
        file.flush()?;
        drop(file);
        if let Some(expect) = expect {
            if copied != expect {
                anyhow::bail!("размер не совпал: скачано {copied} байт, ожидалось {expect}");
            }
        }
        std::fs::rename(&part, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part); // убрать недокачанный хвост
    }
    result?;
    Ok(path)
}

/// Этап 13: удалить из кэша файлы роликов, которых нет в текущем плейлисте
/// (сироты — удалённые из библиотеки). Вызывается только после успешной
/// загрузки полного плейлиста; при недоступности сервера кэш не трогаем.
///
/// Рассматриваются только файлы вида `<число>.mp4`; служебные файлы
/// (`queue.json`, `alive`, `update-attempt.json`) и `.part` не удаляются —
/// они под этот шаблон не подходят.
fn cleanup_orphans(cache: &Path, playlist_ids: &std::collections::HashSet<i64>) {
    let Ok(entries) = std::fs::read_dir(cache) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".mp4") else {
            continue;
        };
        let Ok(id) = stem.parse::<i64>() else {
            continue;
        };
        if playlist_ids.contains(&id) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => tracing::info!("кэш: удалён сирота {name} (нет в плейлисте)"),
            Err(e) => tracing::warn!("кэш: не удалось удалить сироту {name}: {e}"),
        }
    }
}

/// Оффлайн-очередь из cache/queue.json: только те файлы, что уже скачаны.
fn cached_queue() -> Option<Vec<PathBuf>> {
    let text = std::fs::read_to_string(cache_dir().join("queue.json")).ok()?;
    let ids: Vec<serde_json::Value> = serde_json::from_str(&text).ok()?;
    let cache = cache_dir();
    let paths: Vec<PathBuf> = ids
        .iter()
        .filter_map(|v| v.as_i64())
        .map(|id| cache.join(format!("{id}.mp4")))
        .filter(|p| p.is_file())
        .collect();
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

/// Сообщить серверу результат выполнения команды (ack).
pub fn ack(server: &str, device_id: &str, command_id: i64, ok: bool, error: Option<String>) {
    let body = shared::AckCommand {
        device_id: device_id.to_string(),
        command_id,
        ok,
        error,
    };
    let value = match serde_json::to_value(&body) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("ack команды {command_id}: {e}");
            return;
        }
    };
    let res = ureq::post(&format!("{server}/api/player/ack"))
        .timeout(Duration::from_secs(10))
        .send_json(value);
    if let Err(e) = res {
        tracing::warn!("ack команды {command_id} не ушёл: {e}");
    }
}

/// Снять скриншот экрана и отправить его на сервер.
/// `hwnd_raw` — числовое значение Win32 HWND (Send-safe представление).
#[cfg(windows)]
pub fn screenshot_and_upload(server: &str, device_id: &str, hwnd_raw: isize) -> anyhow::Result<()> {
    use windows::Win32::Foundation::HWND;
    let bmp = crate::screenshot::capture_window_bmp(HWND(hwnd_raw as *mut _), 640)?;
    ureq::post(&format!("{server}/api/player/screenshot?device={device_id}"))
        .timeout(Duration::from_secs(30))
        .set("Content-Type", "image/bmp")
        .send_bytes(&bmp)?;
    Ok(())
}

/// Запомнить список media_id текущей очереди (для оффлайн-режима).
pub fn save_queue(ids: &[i64]) {
    if let Ok(json) = serde_json::to_string(ids) {
        let _ = std::fs::create_dir_all(cache_dir());
        let _ = std::fs::write(cache_dir().join("queue.json"), json);
    }
}

#[cfg(test)]
mod tests {
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ea-tv-sync-test-{tag}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Этап 13: очистка сирот удаляет только `<id>.mp4`, которых нет в
    /// плейлисте; служебные файлы и .part не трогаются.
    #[test]
    fn cleanup_orphans_removes_only_missing_media() {
        let dir = temp_dir("orphans");
        // В плейлисте: 1 и 3; сирота: 2.
        for name in ["1.mp4", "2.mp4", "3.mp4"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        // Служебные файлы и недокачанный хвост должны остаться.
        std::fs::write(dir.join("queue.json"), b"[]").unwrap();
        std::fs::write(dir.join("alive"), b"123").unwrap();
        std::fs::write(dir.join("update-attempt.json"), b"{}").unwrap();
        std::fs::write(dir.join("2.mp4.part"), b"y").unwrap();
        std::fs::write(dir.join("not-a-number.mp4"), b"z").unwrap();

        let ids: std::collections::HashSet<i64> = [1i64, 3].into_iter().collect();
        super::cleanup_orphans(&dir, &ids);

        assert!(dir.join("1.mp4").is_file());
        assert!(!dir.join("2.mp4").exists(), "сирота должна быть удалена");
        assert!(dir.join("3.mp4").is_file());
        assert!(dir.join("queue.json").is_file());
        assert!(dir.join("alive").is_file());
        assert!(dir.join("update-attempt.json").is_file());
        assert!(dir.join("2.mp4.part").is_file());
        assert!(dir.join("not-a-number.mp4").is_file());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Этап 13: попадание в кэш — файл есть и размер совпал → отдаётся
    /// как есть, без загрузки (сервер в тесте намеренно несуществующий).
    #[test]
    fn ensure_cached_returns_existing_file_with_matching_size() {
        let dir = temp_dir("cache-hit");
        std::fs::write(dir.join("7.mp4"), vec![0u8; 42]).unwrap();
        let p = super::ensure_cached("http://127.0.0.1:1", 7, &dir, 42).unwrap();
        assert_eq!(p, dir.join("7.mp4"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Этап 14: метка жизни — запись/чтение возраста, отсутствие и мусор
    /// трактуются как «метки нет» (watchdog решит, что плеер завис).
    #[test]
    fn alive_marker_roundtrip_and_garbage() {
        let dir = temp_dir("alive");
        // Метки нет — None.
        assert!(super::alive_age(&dir).is_none());
        // Свежая метка — возраст около нуля.
        super::write_alive(&dir);
        let age = super::alive_age(&dir).expect("метка записана");
        assert!(age < 5, "неожиданный возраст метки: {age}");
        // Мусор в метке — как если бы её не было.
        std::fs::write(dir.join("alive"), "не число".as_bytes()).unwrap();
        assert!(super::alive_age(&dir).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}