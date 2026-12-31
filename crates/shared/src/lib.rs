//! Общие типы и контракт API между сервером и плеером (EA-TV).

pub mod logging;

use serde::{Deserialize, Serialize};

/// Состояние плеера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerStatus {
    Playing,
    Idle,
    Error,
    Offline,
}

/// Устройство — плеер на ПК с ТВ.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    /// Уникальный идентификатор плеера (guid).
    pub id: String,
    /// Человекочитаемое имя ("ТВ-касса 1", "Витрина"...).
    pub name: String,
    pub ip: Option<String>,
    /// Назначенный плейлист, если есть.
    pub playlist_id: Option<i64>,
    /// Громкость 0..=100.
    pub volume: u8,
    /// Время последнего heartbeat (ISO-8601), пока строкой.
    pub last_seen: Option<String>,
    pub status: PlayerStatus,
    /// Время последнего снятого скриншота экрана (ISO-8601), если есть.
    pub screenshot_at: Option<String>,
    /// Время работы плеера с последнего запуска, секунды (из heartbeat).
    #[serde(default)]
    pub uptime_secs: u64,
    /// Расписание сна/пробуждения, если задано.
    #[serde(default)]
    pub schedule: Option<DeviceSchedule>,
}

/// Расписание работы устройства: во сколько уснуть и во сколько проснуться.
///
/// Дни недели — битовая маска: Пн=1, Вт=2, ..., Вс=64; 0 — каждый день.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceSchedule {
    /// Время пробуждения, "HH:MM" (локальное время устройства).
    pub wake_time: String,
    /// Время отхода ко сну, "HH:MM" (локальное время устройства).
    pub sleep_time: String,
    /// Дни работы (битовая маска, 0 — каждый день).
    #[serde(default)]
    pub days: u8,
}

/// Медиафайл — рекламный ролик.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Media {
    pub id: i64,
    /// Оригинальное имя файла.
    pub filename: String,
    /// Имя файла на диске сервера.
    pub stored_name: String,
    pub size: i64,
    /// Длительность в секундах, если известна.
    pub duration: Option<f64>,
    /// Ширина кадра в пикселях, если известна.
    pub width: Option<i64>,
    /// Высота кадра в пикселях, если известна.
    pub height: Option<i64>,
    /// Сколько плейлистов используют ролик (заполняется сервером для дашборда).
    #[serde(default)]
    pub playlist_count: i64,
    /// Время загрузки (ISO-8601).
    pub uploaded_at: String,
}

/// Плейлист — именованная очередь роликов.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    /// Плейлист по умолчанию: новым устройствам назначается при регистрации
    /// (этап 16). По умолчанию на сервере может быть только один.
    #[serde(default)]
    pub is_default: bool,
    /// Сколько устройств используют этот плейлист.
    #[serde(default)]
    pub device_count: i64,
    /// Количество роликов в очереди.
    #[serde(default)]
    pub item_count: i64,
    /// Суммарная длительность очереди в секундах (NULL — нет роликов
    /// или длительность неизвестна).
    #[serde(default)]
    pub total_duration: Option<f64>,
}

/// Плейлист вместе с элементами очереди (для дашборда и плеера).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistDetail {
    pub playlist: Playlist,
    pub items: Vec<PlaylistItem>,
}

/// Элемент плейлиста: позиция ролика в очереди.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistItem {
    pub id: i64,
    pub playlist_id: i64,
    pub media_id: i64,
    pub position: i32,
    /// Размер файла ролика в байтах — плеер сверяет по нему кэш (этап 13).
    /// 0 — неизвестен: старый сервер поле не передаёт (обратная
    /// совместимость через `serde(default)`), такой размер не проверяется.
    #[serde(default)]
    pub size: i64,
}

/// Команда плееру с сервера.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PlayerCommand {
    Play,
    Pause,
    Resume,
    Next,
    Volume { value: u8 },
    Reload,
    Screenshot,
    /// Уйти в сон (S3). Пробуждение — по расписанию (RTC-таймер в
    /// планировщике Windows) или кнопкой питания.
    Sleep,
}

/// Heartbeat плеера: статус + что сейчас играет.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Heartbeat {
    pub device_id: String,
    pub status: PlayerStatus,
    pub current_media: Option<i64>,
    pub error: Option<String>,
    /// Время работы плеера с запуска, секунды (для дашборда).
    #[serde(default)]
    pub uptime_secs: u64,
    /// Имя устройства (из config.json — задаётся установщиком плеера).
    /// Сервер применяет его при первой регистрации, а также заменяет им
    /// имя-заготовку «Плеер-XXXXXXXX», которое сам же создал до первого
    /// heartbeat; имя, изменённое пользователем вручную, не перетирается.
    /// Старые плееры поле не отправляют — обратная совместимость через
    /// `default`.
    #[serde(default)]
    pub name: Option<String>,
}

/// Ожидающая выполнения команда (id нужен для ack).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingCommand {
    pub id: i64,
    pub command: PlayerCommand,
}

/// Ответ `GET /api/player/state`: активный плейлист + очередь команд.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerStateResponse {
    /// Назначенный плейлист (None — плейлист не назначен).
    pub playlist: Option<PlaylistDetail>,
    pub commands: Vec<PendingCommand>,
    /// Громкость устройства — плеер применяет её при старте и после изменений.
    pub volume: u8,
    /// Расписание сна/пробуждения (None — расписание не задано).
    #[serde(default)]
    pub schedule: Option<DeviceSchedule>,
    /// Доступное обновление плеера (None — обновления нет или сервер ещё
    /// не скачал бинарник). Плеер сам сравнивает `latest` со своей версией.
    #[serde(default)]
    pub update: Option<UpdateInfo>,
}

/// Информация об обновлении: плеер скачивает новый exe с сервера (хаб).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    /// Последняя известная серверу версия (например "0.7.1").
    pub latest: String,
    /// Путь (или URL) для скачивания нового exe плеера.
    pub url: String,
    /// Размер файла в байтах — для контроля загрузки (None — неизвестен).
    #[serde(default)]
    pub size: Option<u64>,
}

/// Сравнение версий вида "major.minor.patch": true, если `a` строго новее `b`.
/// Нечисловые части считаются равными нулю ("1.2" == "1.2.0").
pub fn version_gt(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches('v')
            .split('.')
            .map(|p| p.split(['-', '+']).next().unwrap_or("0").parse().unwrap_or(0))
            .collect()
    };
    let (pa, pb) = (parse(a), parse(b));
    for i in 0..pa.len().max(pb.len()) {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::version_gt;

    #[test]
    fn compares_numeric_parts() {
        assert!(version_gt("0.7.1", "0.7.0"));
        assert!(version_gt("0.10.0", "0.9.9"));
        assert!(!version_gt("0.7.0", "0.7.0"));
        assert!(!version_gt("0.6.9", "0.7.0"));
        assert!(version_gt("1.0", "0.99.99"));
    }

    #[test]
    fn heartbeat_name_backward_compatible() {
        // Старый плеер (без поля name) — десериализуется как None.
        let old = r#"{"device_id":"abc","status":"idle","current_media":null,"error":null}"#;
        let hb: super::Heartbeat = serde_json::from_str(old).expect("старый heartbeat");
        assert_eq!(hb.name, None);
        // Новый плеер — имя приходит.
        let new = r#"{"device_id":"abc","status":"idle","current_media":null,"error":null,"name":"ТВ-зал"}"#;
        let hb: super::Heartbeat = serde_json::from_str(new).expect("новый heartbeat");
        assert_eq!(hb.name.as_deref(), Some("ТВ-зал"));
    }

    #[test]
    fn playlist_item_size_backward_compatible() {
        // Старый сервер (без поля size) — десериализуется как 0.
        let old = r#"{"id":1,"playlist_id":2,"media_id":3,"position":0}"#;
        let it: super::PlaylistItem = serde_json::from_str(old).expect("старый элемент");
        assert_eq!(it.size, 0);
        // Новый сервер — размер приходит.
        let new = r#"{"id":1,"playlist_id":2,"media_id":3,"position":0,"size":4096}"#;
        let it: super::PlaylistItem = serde_json::from_str(new).expect("новый элемент");
        assert_eq!(it.size, 4096);
    }

    #[test]
    fn handles_prefixes_and_junk() {
        assert!(version_gt("v0.7.0", "0.6.0"));
        assert!(version_gt("0.7.0-beta", "0.6.0"));
        assert!(!version_gt("abc", "0.0.1"));
        assert!(!version_gt("", "0.0.0"));
    }
}

/// Результат выполнения команды (`POST /api/player/ack`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AckCommand {
    pub device_id: String,
    pub command_id: i64,
    pub ok: bool,
    pub error: Option<String>,
}