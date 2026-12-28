//! Синхронизация с сервером: плейлист, кэш роликов, heartbeat, оффлайн-режим.
//!
//! Работает в отдельном потоке: раз в несколько секунд опрашивает
//! `GET /api/player/state`, докачивает недостающие ролики в `cache/` и
//! шлёт события в цикл окон (winit proxy). Если сервер недоступен —
//! играет из кэша (последняя известная очередь хранится в `cache/queue.json`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shared::{Heartbeat, PlayerStateResponse, PlayerStatus};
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
}

fn config_path() -> PathBuf {
    crate::exe_dir().unwrap_or_else(|_| PathBuf::from("."))
        .join("config.json")
}

fn cache_dir() -> PathBuf {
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
            let mut last_sig: Option<String> = None;
            let mut last_vol: Option<u8> = None;
            loop {
                let sig = match &cfg.server {
                    Some(url) => poll_server(&proxy, url, &cfg, &mut last_sig, &mut last_vol),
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

/// Один опрос сервера; возвращает подпись очереди (для дедупликации).
fn poll_server(
    proxy: &EventLoopProxy<SyncEvent>,
    server: &str,
    cfg: &Config,
    last_sig: &mut Option<String>,
    last_vol: &mut Option<u8>,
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

            let queue = match &state.playlist {
                Some(detail) => {
                    save_queue(&detail.items.iter().map(|i| i.media_id).collect::<Vec<_>>());
                    let cache = cache_dir();
                    let mut paths = Vec::new();
                    let mut dl_error: Option<String> = None;
                    for item in &detail.items {
                        match ensure_cached(server, item.media_id, &cache) {
                            Ok(p) => paths.push(p),
                            Err(e) => {
                                tracing::warn!("не удалось скачать ролик {}: {e}", item.media_id);
                                if dl_error.is_none() {
                                    dl_error = Some(e.to_string());
                                }
                            }
                        }
                    }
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

            let _ = send_heartbeat(server, &device_id, status, hb_error);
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
) -> anyhow::Result<()> {
    let hb = Heartbeat {
        device_id: device_id.to_string(),
        status,
        current_media: None,
        error,
    };
    let resp = ureq::post(&format!("{server}/api/player/heartbeat"))
        .timeout(Duration::from_secs(10))
        .send_json(serde_json::to_value(&hb)?)?;
    let _ = resp.into_string()?;
    Ok(())
}

/// Ролик в кэше: `<cache>/<media_id>.mp4`. Если есть — отдаём как есть,
/// иначе качаем целиком во временный .part и переименовываем (атомарность).
fn ensure_cached(server: &str, media_id: i64, cache: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(cache)?;
    let path = cache.join(format!("{media_id}.mp4"));
    if path.is_file() {
        return Ok(path);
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
    let part = cache.join(format!("{media_id}.mp4.part"));
    let result = (|| -> anyhow::Result<()> {
        let mut file = std::fs::File::create(&part)?;
        std::io::copy(&mut resp.into_reader(), &mut file)?;
        use std::io::Write;
        file.flush()?;
        std::fs::rename(&part, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part); // убрать недокачанный хвост
    }
    result?;
    Ok(path)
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