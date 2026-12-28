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
}

/// Результат выполнения команды (`POST /api/player/ack`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AckCommand {
    pub device_id: String,
    pub command_id: i64,
    pub ok: bool,
    pub error: Option<String>,
}