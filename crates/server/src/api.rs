//! REST API: медиа и плейлисты.

use std::net::SocketAddr;
use std::path::PathBuf;

use axum::extract::multipart::Multipart;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use sqlx::SqlitePool;

use shared::{
    AckCommand, Device, DeviceSchedule, Heartbeat, Media, PendingCommand, PlayerCommand,
    PlayerStateResponse, PlayerStatus, Playlist, PlaylistDetail, PlaylistItem,
};

use crate::media;

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub data_dir: PathBuf,
    /// Порт, на котором слушает сервер (для генератора launcher'а плеера).
    pub port: u16,
}

type ApiError = (StatusCode, String);

fn internal(e: impl std::fmt::Display) -> ApiError {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

// ---------- медиа ----------

#[derive(sqlx::FromRow)]
struct MediaRow {
    id: i64,
    filename: String,
    stored_name: String,
    size: i64,
    duration: Option<f64>,
    width: Option<i64>,
    height: Option<i64>,
    uploaded_at: String,
    #[sqlx(default)]
    playlist_count: i64,
}

/// SELECT всех полей media + счётчик ссылок в плейлистах.
const MEDIA_SELECT: &str = "SELECT m.id, m.filename, m.stored_name, m.size, m.duration, \
     m.width, m.height, m.uploaded_at, \
     (SELECT COUNT(*) FROM playlist_items pi WHERE pi.media_id = m.id) AS playlist_count \
     FROM media m";

impl From<MediaRow> for Media {
    fn from(r: MediaRow) -> Self {
        Self {
            id: r.id,
            filename: r.filename,
            stored_name: r.stored_name,
            size: r.size,
            duration: r.duration,
            width: r.width,
            height: r.height,
            playlist_count: r.playlist_count,
            uploaded_at: r.uploaded_at,
        }
    }
}

/// GET /api/media
pub async fn list_media(State(state): State<AppState>) -> Result<Json<Vec<Media>>, ApiError> {
    let rows = sqlx::query_as::<_, MediaRow>(&format!("{MEDIA_SELECT} ORDER BY m.id"))
        .fetch_all(&state.pool)
        .await
        .map_err(internal)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// POST /api/media — multipart-загрузка, поле `file`.

/// Размер кадра: целое 1…16384 пикселей (всё остальное — «неизвестно»).
fn parse_dim(text: &str) -> Option<i64> {
    text.parse::<i64>().ok().filter(|v| (1..=16384).contains(v))
}

pub async fn upload_media(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<Media>), ApiError> {
    let mut saved: Option<Media> = None;
    let mut duration: Option<f64> = None; // необязательное поле: длительность в секундах
    let mut width: Option<i64> = None;  // разрешение кадра, снимает браузер
    let mut height: Option<i64> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        // Служебные поля приходят текстом от браузера (видео уже «посчитано» клиентом).
        if field.file_name().is_none() {
            let mut buf: Vec<u8> = Vec::new();
            while let Some(chunk) = futures_util::StreamExt::next(&mut field).await {
                if let Ok(c) = chunk {
                    if buf.len() < 64 {
                        buf.extend_from_slice(&c);
                    }
                }
            }
            let text = String::from_utf8_lossy(&buf).trim().to_string();
            match field.name() {
                Some("duration") => {
                    if let Ok(v) = text.parse::<f64>() {
                        if v.is_finite() && v > 0.0 && v < 24.0 * 3600.0 {
                            duration = Some(v);
                        }
                    }
                }
                Some("width") => width = parse_dim(&text),
                Some("height") => height = parse_dim(&text),
                _ => {}
            }
            continue;
        }
        if field.name() != Some("file") || field.file_name().is_none() {
            continue;
        }
        let original = field.file_name().unwrap().to_string();
        let ext = std::path::Path::new(&original)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext != "mp4" {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("принимается только mp4 (получено: {original})"),
            ));
        }
        let stored = media::stored_name(&original);
        let path = media::media_path(&state.data_dir, &stored);
        let parent = path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&parent).map_err(internal)?;

        // Проверка диска до записи: не занимаем весь том обрывками.
        if let Some(free) = media::free_space(&parent) {
            if free < media::MIN_FREE_BYTES {
                return Err((
                    StatusCode::INSUFFICIENT_STORAGE,
                    format!(
                        "недостаточно места на диске сервера: свободно {} MiB, нужно минимум {} MiB",
                        free / (1024 * 1024),
                        media::MIN_FREE_BYTES / (1024 * 1024)
                    ),
                ));
            }
        }

        let mut file = tokio::fs::File::create(&path).await.map_err(internal)?;
        let mut size: i64 = 0;
        let mut write_error: Option<(StatusCode, String)> = None;
        while let Some(chunk) = futures_util::StreamExt::next(&mut field).await {
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    // Обрыв тела запроса — вина клиента.
                    write_error = Some((StatusCode::BAD_REQUEST, e.to_string()));
                    break;
                }
            };
            size += chunk.len() as i64;
            if let Err(e) = tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await {
                write_error = Some((StatusCode::INTERNAL_SERVER_ERROR, format!("ошибка записи на диск: {e}")));
                break;
            }
        }
        if write_error.is_none() {
            if let Err(e) = tokio::io::AsyncWriteExt::flush(&mut file).await {
                write_error = Some((StatusCode::INTERNAL_SERVER_ERROR, format!("ошибка записи на диск: {e}")));
            }
        }
        drop(file);
        if let Some((status, msg)) = write_error {
            let _ = tokio::fs::remove_file(&path).await; // убрать недокачанный хвост
            return Err((status, msg));
        }

        let uploaded_at = chrono::Utc::now().to_rfc3339();
        let row = sqlx::query_as::<_, MediaRow>(
            "INSERT INTO media (filename, stored_name, size, duration, width, height, uploaded_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             RETURNING id, filename, stored_name, size, duration, width, height, uploaded_at, 0 AS playlist_count",
        )
        .bind(&original)
        .bind(&stored)
        .bind(size)
        .bind(duration)
        .bind(width)
        .bind(height)
        .bind(&uploaded_at)
        .fetch_one(&state.pool)
        .await
        .map_err(internal)?;

        saved = Some(row.into());
        break; // один файл на запрос
    }
    match saved {
        Some(m) => Ok((StatusCode::CREATED, Json(m))),
        None => Err((StatusCode::BAD_REQUEST, "нет поля file с файлом".into())),
    }
}

/// DELETE /api/media/:id
pub async fn delete_media(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let refs: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM playlist_items WHERE media_id = ?")
        .bind(id)
        .fetch_one(&state.pool)
        .await
        .map_err(internal)?;
    if refs.0 > 0 {
        return Err((
            StatusCode::CONFLICT,
            format!("медиа используется в плейлистах ({ } ссылок)", refs.0),
        ));
    }
    let row: Option<MediaRow> =
        sqlx::query_as::<_, MediaRow>(&format!("{MEDIA_SELECT} WHERE m.id = ?"))
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    let Some(row) = row else {
        return Err((StatusCode::NOT_FOUND, "медиа не найдена".into()));
    };
    sqlx::query("DELETE FROM media WHERE id = ?")
        .bind(id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    let _ = tokio::fs::remove_file(media::media_path(&state.data_dir, &row.stored_name)).await;
    let _ = tokio::fs::remove_file(media::thumb_path(&state.data_dir, id)).await;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/media/:id/thumb — миниатюра ролика (тело запроса — байты JPEG).
/// Снимает кадр браузер: при загрузке файла и лениво для старых роликов.
pub async fn put_media_thumb(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> Result<StatusCode, ApiError> {
    if body.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "пустое изображение".into()));
    }
    // Миниатюра 320px JPEG — десятки килобайт; 2 МБ заведомо с запасом.
    if body.len() > 2 * 1024 * 1024 {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "изображение слишком большое".into()));
    }
    // Проверяем сигнатуру JPEG (FF D8 FF) — сохраняем только изображение.
    if body.len() < 3 || body[0] != 0xFF || body[1] != 0xD8 || body[2] != 0xFF {
        return Err((StatusCode::BAD_REQUEST, "ожидался JPEG".into()));
    }
    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM media WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    if exists.is_none() {
        return Err((StatusCode::NOT_FOUND, "медиа не найдена".into()));
    }

    let dir = state.data_dir.join("thumbs");
    std::fs::create_dir_all(&dir).map_err(internal)?;
    let path = media::thumb_path(&state.data_dir, id);
    // Пишем через .part + rename, чтобы не отдать браузеру недописанный файл.
    let part = state.data_dir.join("thumbs").join(format!("{id}.jpg.part"));
    std::fs::write(&part, &body).map_err(internal)?;
    std::fs::rename(&part, &path).map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// PUT /api/media/:id — переименование и/или сохранение разрешения/длительности.
/// Клиент шлёт только изменённые поля; неизвестные (`null`) не трогаем.
#[derive(Deserialize)]
pub struct UpdateMedia {
    filename: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    duration: Option<f64>,
}

pub async fn update_media(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<UpdateMedia>,
) -> Result<Json<Media>, ApiError> {
    if body.filename.is_none() && body.width.is_none() && body.height.is_none() && body.duration.is_none() {
        return Err((StatusCode::BAD_REQUEST, "нечего обновлять".into()));
    }
    for (name, v) in [("width", body.width), ("height", body.height)] {
        if let Some(v) = v {
            if parse_dim(&v.to_string()).is_none() {
                return Err((StatusCode::BAD_REQUEST, format!("некорректное {name}: {v}")));
            }
        }
    }
    if let Some(d) = body.duration {
        // Длительность в секундах: разумный предел — 24 часа.
        if !(d.is_finite() && d > 0.0 && d <= 86400.0) {
            return Err((StatusCode::BAD_REQUEST, format!("некорректная длительность: {d}")));
        }
    }
    let mut filename: Option<String> = None;
    if let Some(f) = body.filename {
        // Ординарное имя: отсекаем разделители путей и управляющие символы.
        let clean: String = f
            .chars()
            .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
            .collect();
        let clean = clean.trim().to_string();
        if clean.is_empty() || clean.chars().count() > 255 {
            return Err((StatusCode::BAD_REQUEST, "некорректное имя файла".into()));
        }
        filename = Some(clean);
    }

    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM media WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    if exists.is_none() {
        return Err((StatusCode::NOT_FOUND, "медиа не найдена".into()));
    }

    if let Some(f) = &filename {
        sqlx::query("UPDATE media SET filename = ? WHERE id = ?")
            .bind(f)
            .bind(id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }
    if let Some(w) = body.width {
        sqlx::query("UPDATE media SET width = ? WHERE id = ?")
            .bind(w)
            .bind(id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }
    if let Some(h) = body.height {
        sqlx::query("UPDATE media SET height = ? WHERE id = ?")
            .bind(h)
            .bind(id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }
    if let Some(d) = body.duration {
        sqlx::query("UPDATE media SET duration = ? WHERE id = ?")
            .bind(d)
            .bind(id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }

    let row = sqlx::query_as::<_, MediaRow>(&format!("{MEDIA_SELECT} WHERE m.id = ?"))
        .bind(id)
        .fetch_one(&state.pool)
        .await
        .map_err(internal)?;
    Ok(Json(row.into()))
}

/// GET /api/media/:id/download — скачать оригинал файлом (attachment).
pub async fn download_media(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: axum::http::HeaderMap,
) -> Response {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT stored_name, filename FROM media WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let Some((stored, filename)) = row else {
        return (StatusCode::NOT_FOUND, "медиа не найдена").into_response();
    };
    let mut res = media::serve_file(&media::media_path(&state.data_dir, &stored), &headers).await;
    // Имя файла может быть на кириллице — кодируем UTF-8 (RFC 5987).
    let enc: String = filename
        .bytes()
        .map(|b| format!("%{b:02X}"))
        .collect();
    res.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        format!("attachment; filename*=UTF-8''{enc}").parse().unwrap(),
    );
    res
}

/// GET /media/:id/thumb — миниатюра ролика (404, если ещё не снята).
pub async fn get_media_thumb(State(state): State<AppState>, Path(id): Path<i64>) -> Response {
    let path = media::thumb_path(&state.data_dir, id);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return (StatusCode::NOT_FOUND, "миниатюра не найдена").into_response();
    };
    Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "image/jpeg")
        // Ключ — id ролика; файл переснимается только при повторной загрузке.
        .header(axum::http::header::CACHE_CONTROL, "public, max-age=86400")
        .body(axum::body::Body::from(bytes))
        .unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "ошибка").into_response())
}

/// GET /media/:id/file — раздача видео (Range поддерживается).
pub async fn get_media_file(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: axum::http::HeaderMap,
) -> Response {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT stored_name FROM media WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let Some((stored,)) = row else {
        return (StatusCode::NOT_FOUND, "медиа не найдена").into_response();
    };
    media::serve_file(&media::media_path(&state.data_dir, &stored), &headers).await
}

// ---------- плейлисты ----------

#[derive(sqlx::FromRow)]
struct PlaylistRow {
    id: i64,
    name: String,
    is_default: i64,
    device_count: i64,
    item_count: i64,
    total_duration: Option<f64>,
}

impl From<PlaylistRow> for Playlist {
    fn from(r: PlaylistRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            is_default: r.is_default != 0,
            device_count: r.device_count,
            item_count: r.item_count,
            total_duration: r.total_duration,
        }
    }
}

/// Выборка плейлиста со счётчиками: устройства, ролики, суммарная
/// длительность очереди. Используется везде, где отдаётся Playlist.
const PLAYLIST_SELECT: &str = "SELECT p.id, p.name, p.is_default, \
     (SELECT COUNT(*) FROM devices d WHERE d.playlist_id = p.id) AS device_count, \
     (SELECT COUNT(*) FROM playlist_items pi WHERE pi.playlist_id = p.id) AS item_count, \
     (SELECT SUM(m.duration) FROM playlist_items pi \
        JOIN media m ON m.id = pi.media_id \
      WHERE pi.playlist_id = p.id) AS total_duration \
     FROM playlists p";

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: i64,
    playlist_id: i64,
    media_id: i64,
    position: i32,
    /// Размер файла ролика из media.size (этап 13) — плеер сверяет кэш.
    size: i64,
}

impl From<ItemRow> for PlaylistItem {
    fn from(r: ItemRow) -> Self {
        Self { id: r.id, playlist_id: r.playlist_id, media_id: r.media_id, position: r.position, size: r.size }
    }
}

#[derive(Deserialize)]
pub struct CreatePlaylist {
    pub name: String,
}

#[derive(Deserialize)]
pub struct UpdatePlaylist {
    pub name: Option<String>,
    /// Если задано — полная замена очереди (список media_id в нужном порядке).
    pub items: Option<Vec<i64>>,
}

/// GET /api/playlists
pub async fn list_playlists(
    State(state): State<AppState>,
) -> Result<Json<Vec<Playlist>>, ApiError> {
    let rows = sqlx::query_as::<_, PlaylistRow>(&format!("{PLAYLIST_SELECT} ORDER BY p.id"))
        .fetch_all(&state.pool)
        .await
        .map_err(internal)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// POST /api/playlists
///
/// Первый созданный плейлист помечается плейлистом по умолчанию (этап 16):
/// новым устройствам он назначается при регистрации.
pub async fn create_playlist(
    State(state): State<AppState>,
    Json(body): Json<CreatePlaylist>,
) -> Result<(StatusCode, Json<Playlist>), ApiError> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "пустое имя плейлиста".into()));
    }
    let mut tx = state.pool.begin().await.map_err(internal)?;
    let (id,): (i64,) =
        sqlx::query_as("INSERT INTO playlists (name) VALUES (?) RETURNING id")
            .bind(name)
            .fetch_one(&mut *tx)
            .await
            .map_err(internal)?;
    // Единственный в базе плейлист = первый созданный → по умолчанию.
    let count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM playlists")
            .fetch_one(&mut *tx)
            .await
            .map_err(internal)?;
    if count.0 == 1 {
        sqlx::query("UPDATE playlists SET is_default = 1 WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    let playlist = fetch_playlist(&state.pool, id).await?;
    Ok((StatusCode::CREATED, Json(playlist)))
}

/// GET /api/playlists/:id
pub async fn get_playlist(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<PlaylistDetail>, ApiError> {
    let playlist = fetch_playlist(&state.pool, id).await?;
    let items = fetch_items(&state.pool, id).await?;
    Ok(Json(PlaylistDetail { playlist, items }))
}

/// PUT /api/playlists/:id — переименовать и/или заменить очередь.
pub async fn update_playlist(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<UpdatePlaylist>,
) -> Result<Json<PlaylistDetail>, ApiError> {
    fetch_playlist(&state.pool, id).await?; // 404, если нет

    let mut tx = state.pool.begin().await.map_err(internal)?;

    if let Some(name) = body.name.as_deref() {
        let name = name.trim();
        if name.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "пустое имя плейлиста".into()));
        }
        sqlx::query("UPDATE playlists SET name = ? WHERE id = ?")
            .bind(name)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }

    if let Some(media_ids) = body.items {
        // Валидируем, что все медиа существуют.
        for mid in &media_ids {
            let exists: Option<(i64,)> =
                sqlx::query_as("SELECT id FROM media WHERE id = ?")
                    .bind(mid)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(internal)?;
            if exists.is_none() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("медиа {mid} не существует"),
                ));
            }
        }
        sqlx::query("DELETE FROM playlist_items WHERE playlist_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        for (position, mid) in media_ids.into_iter().enumerate() {
            sqlx::query(
                "INSERT INTO playlist_items (playlist_id, media_id, position) VALUES (?, ?, ?)",
            )
            .bind(id)
            .bind(mid)
            .bind(position as i32)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        }
    }

    tx.commit().await.map_err(internal)?;
    let playlist = fetch_playlist(&state.pool, id).await?;
    let items = fetch_items(&state.pool, id).await?;
    Ok(Json(PlaylistDetail { playlist, items }))
}

/// DELETE /api/playlists/:id
///
/// Если после удаления остался единственный плейлист и он не помечен —
/// помечаем его плейлистом по умолчанию (этап 16): новым устройствам
/// всё равно некуда назначаться.
pub async fn delete_playlist(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    // Нельзя удалить плейлист, назначенный устройству (FK не даст, но лучше понятная ошибка).
    let refs: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM devices WHERE playlist_id = ?")
            .bind(id)
            .fetch_one(&state.pool)
            .await
            .map_err(internal)?;
    if refs.0 > 0 {
        return Err((
            StatusCode::CONFLICT,
            format!("плейлист назначен устройствам ({} шт.)", refs.0),
        ));
    }
    let mut tx = state.pool.begin().await.map_err(internal)?;
    let res = sqlx::query("DELETE FROM playlists WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "плейлист не найден".into()));
    }
    let remaining: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM playlists")
            .fetch_one(&mut *tx)
            .await
            .map_err(internal)?;
    if remaining.0 == 1 {
        sqlx::query("UPDATE playlists SET is_default = 1 WHERE is_default = 0")
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// PUT /api/playlists/:id/default — пометить плейлист плейлистом по умолчанию
/// (или снять пометку). По умолчанию на сервере может быть только один:
/// установка снимает пометку со всех остальных. Снятая пометка восстанавливается
/// автоматически, если плейлист остаётся единственным (см. delete_playlist).
#[derive(Deserialize)]
pub struct SetPlaylistDefault {
    pub is_default: bool,
}

pub async fn set_playlist_default(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<SetPlaylistDefault>,
) -> Result<Json<Playlist>, ApiError> {
    fetch_playlist(&state.pool, id).await?; // 404, если плейлиста нет
    let mut tx = state.pool.begin().await.map_err(internal)?;
    if body.is_default {
        sqlx::query("UPDATE playlists SET is_default = 0")
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        sqlx::query("UPDATE playlists SET is_default = 1 WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    } else {
        sqlx::query("UPDATE playlists SET is_default = 0 WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    let playlist = fetch_playlist(&state.pool, id).await?;
    Ok(Json(playlist))
}

/// POST /api/playlists/:id/duplicate — копия плейлиста вместе с очередью.
pub async fn duplicate_playlist(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<Playlist>), ApiError> {
    let mut tx = state.pool.begin().await.map_err(internal)?;
    let name: Option<(String,)> =
        sqlx::query_as("SELECT name FROM playlists WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?;
    let Some((name,)) = name else {
        return Err((StatusCode::NOT_FOUND, "плейлист не найден".into()));
    };
    let new_name = if name.len() > 250 {
        format!("{} (копия)", &name[..250])
    } else {
        format!("{name} (копия)")
    };
    let (new_id,): (i64,) =
        sqlx::query_as("INSERT INTO playlists (name) VALUES (?) RETURNING id")
            .bind(&new_name)
            .fetch_one(&mut *tx)
            .await
            .map_err(internal)?;
    let items: Vec<(i32, i64)> =
        sqlx::query_as("SELECT position, media_id FROM playlist_items WHERE playlist_id = ? ORDER BY position")
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(internal)?;
    for (position, media_id) in items {
        sqlx::query("INSERT INTO playlist_items (playlist_id, media_id, position) VALUES (?, ?, ?)")
            .bind(new_id)
            .bind(media_id)
            .bind(position)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    let playlist = fetch_playlist(&state.pool, new_id).await?;
    Ok((StatusCode::CREATED, Json(playlist)))
}

async fn fetch_playlist(pool: &SqlitePool, id: i64) -> Result<Playlist, ApiError> {
    let row = sqlx::query_as::<_, PlaylistRow>(&format!(
        "{PLAYLIST_SELECT} WHERE p.id = ?"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?;
    row.map(Into::into)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "плейлист не найден".into()))
}

async fn fetch_items(pool: &SqlitePool, playlist_id: i64) -> Result<Vec<PlaylistItem>, ApiError> {
    // JOIN с media: размер файла нужен плееру для сверки кэша (этап 13).
    let rows = sqlx::query_as::<_, ItemRow>(
        "SELECT pi.id, pi.playlist_id, pi.media_id, pi.position, m.size
         FROM playlist_items pi JOIN media m ON m.id = pi.media_id
         WHERE pi.playlist_id = ? ORDER BY pi.position",
    )
    .bind(playlist_id)
    .fetch_all(pool)
    .await
    .map_err(internal)?;
    Ok(rows.into_iter().map(Into::into).collect())
}

// ---------- устройства и плеер ----------

/// SELECT устройств с расписанием (LEFT JOIN — расписание может отсутствовать).
const DEVICE_SELECT: &str = "SELECT d.id, d.name, d.ip, d.playlist_id, d.volume, \
     d.last_seen, d.status, d.screenshot_at, d.uptime_secs, \
     s.wake_time, s.sleep_time, s.days \
     FROM devices d LEFT JOIN device_schedules s ON s.device_id = d.id";

#[derive(sqlx::FromRow)]
struct DeviceRow {
    id: String,
    name: String,
    ip: Option<String>,
    playlist_id: Option<i64>,
    volume: i64,
    last_seen: Option<String>,
    status: String,
    screenshot_at: Option<String>,
    uptime_secs: Option<i64>,
    wake_time: Option<String>,
    sleep_time: Option<String>,
    days: Option<i64>,
}

impl From<DeviceRow> for Device {
    fn from(r: DeviceRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            ip: r.ip,
            playlist_id: r.playlist_id,
            volume: r.volume as u8,
            last_seen: r.last_seen,
            status: match r.status.as_str() {
                "playing" => PlayerStatus::Playing,
                "idle" => PlayerStatus::Idle,
                "error" => PlayerStatus::Error,
                _ => PlayerStatus::Offline,
            },
            screenshot_at: r.screenshot_at,
            uptime_secs: r.uptime_secs.unwrap_or(0).max(0) as u64,
            schedule: match (r.wake_time, r.sleep_time) {
                (Some(wake), Some(sleep)) => Some(DeviceSchedule {
                    wake_time: wake,
                    sleep_time: sleep,
                    days: r.days.unwrap_or(0).max(0) as u8,
                }),
                _ => None,
            },
        }
    }
}

/// Имя-заготовка для устройства, зарегистрированного до получения имени
/// (первый запрос /api/player/state имени не передаёт — он приходит позже,
/// в heartbeat).
fn placeholder_name(id: &str) -> String {
    format!("Плеер-{}", &id.chars().take(8).collect::<String>())
}

/// Регистрация/обновление плеера: новое устройство получает имя из heartbeat
/// (его задаёт установщик плеера) или имя-заготовку «Плеер-XXXXXXXX»;
/// существующее — только обновляем ip и last_seen (имя на дашборде могут
/// переименовать вручную, heartbeat его не перетирает). Исключение: имя-
/// заготовка (создана первым запросом /api/player/state, до heartbeat)
/// заменяется настоящим именем плеера — иначе на дашборде навсегда оставалось
/// «Плеер-XXXXXXXX» вместо имени из config.json (инцидент 2026-12-31).
///
/// Новому устройству сразу назначается плейлист по умолчанию (этап 16),
/// если он помечен; повторный heartbeat назначение не меняет.
async fn upsert_device(
    pool: &SqlitePool,
    id: &str,
    ip: Option<&str>,
    name: Option<&str>,
) -> Result<(), ApiError> {
    let now = chrono::Utc::now().to_rfc3339();
    // Имя из плеера: обрезаем пустое/длинное.
    let clean = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    // Существующее имя вручную заданное не трогаем; заготовку — заменяем.
    let current: Option<(String,)> =
        sqlx::query_as("SELECT name FROM devices WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(internal)?;
    let display = match current {
        None => clean.unwrap_or_else(|| placeholder_name(id)),
        Some((n,)) => {
            if n == placeholder_name(id) {
                clean.unwrap_or(n)
            } else {
                n
            }
        }
    };
    sqlx::query(
        "INSERT INTO devices (id, name, ip, playlist_id, last_seen, status)
         VALUES (?, ?, ?, (SELECT id FROM playlists WHERE is_default = 1), ?, 'idle')
         ON CONFLICT(id) DO UPDATE SET ip = excluded.ip, last_seen = excluded.last_seen, name = excluded.name",
    )
    .bind(id)
    .bind(display)
    .bind(ip)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(internal)?;
    Ok(())
}

/// GET /api/devices
pub async fn list_devices(State(state): State<AppState>) -> Result<Json<Vec<Device>>, ApiError> {
    let rows = sqlx::query_as::<_, DeviceRow>(&format!("{DEVICE_SELECT} ORDER BY d.name"))
        .fetch_all(&state.pool)
        .await
        .map_err(internal)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// Дочитать устройство (с расписанием) по id; 404, если нет.
async fn fetch_device_row(pool: &SqlitePool, id: &str) -> Result<DeviceRow, ApiError> {
    let row: Option<DeviceRow> =
        sqlx::query_as(&format!("{DEVICE_SELECT} WHERE d.id = ?"))
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(internal)?;
    row.ok_or((StatusCode::NOT_FOUND, "устройство не найдено".into()))
}

#[derive(Deserialize)]
pub struct AssignPlaylist {
    /// None/null — снять плейлист.
    pub playlist_id: Option<i64>,
}

/// PUT /api/devices/:id/playlist — назначить (или снять) плейлист устройству.
pub async fn assign_playlist(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<AssignPlaylist>,
) -> Result<Json<Device>, ApiError> {
    fetch_device_row(&state.pool, &id).await?; // 404, если устройства нет
    if let Some(pid) = body.playlist_id {
        fetch_playlist(&state.pool, pid).await?; // 404, если плейлиста нет
        sqlx::query("UPDATE devices SET playlist_id = ? WHERE id = ?")
            .bind(pid)
            .bind(&id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    } else {
        sqlx::query("UPDATE devices SET playlist_id = NULL WHERE id = ?")
            .bind(&id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }
    let row = fetch_device_row(&state.pool, &id).await?;
    Ok(Json(row.into()))
}

#[derive(Deserialize)]
pub struct UpdateDevice {
    /// None — не менять.
    pub name: Option<String>,
    /// None — не менять; 0..=100.
    pub volume: Option<u8>,
}

/// PUT /api/devices/{id} — переименовать устройство / задать громкость.
pub async fn update_device(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateDevice>,
) -> Result<Json<Device>, ApiError> {
    if body.volume.is_some_and(|v| v > 100) {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "громкость 0..=100".into()));
    }
    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT 1 FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    if exists.is_none() {
        return Err((StatusCode::NOT_FOUND, "устройство не найдено".into()));
    }
    if let Some(name) = body.name.filter(|n| !n.trim().is_empty()) {
        sqlx::query("UPDATE devices SET name = ? WHERE id = ?")
            .bind(name.trim())
            .bind(&id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }
    if let Some(volume) = body.volume {
        sqlx::query("UPDATE devices SET volume = ? WHERE id = ?")
            .bind(volume as i64)
            .bind(&id)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }
    let row = fetch_device_row(&state.pool, &id).await?;
    Ok(Json(row.into()))
}

/// DELETE /api/devices/{id} — удалить устройство с сервера (этап 16).
/// Нужно для циклов тестовой установки: переустановка плеера после полной
/// очистки генерирует новый device_id, а старая запись оставалась бы на
/// дашборде навсегда. Удаляет расписание, команды и файл скриншота.
pub async fn delete_device(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT 1 FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    if exists.is_none() {
        return Err((StatusCode::NOT_FOUND, "устройство не найдено".into()));
    }
    let mut tx = state.pool.begin().await.map_err(internal)?;
    sqlx::query("DELETE FROM device_schedules WHERE device_id = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    sqlx::query("DELETE FROM commands WHERE device_id = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    sqlx::query("DELETE FROM devices WHERE id = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    // Файл скриншота — вне базы; имя экранировано как при сохранении.
    let safe_id: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let _ = tokio::fs::remove_file(state.data_dir.join("screenshots").join(format!("{safe_id}.bmp"))).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SetSchedule {
    /// "HH:MM" (локальное время устройства); None — удалить расписание.
    pub wake_time: Option<String>,
    pub sleep_time: Option<String>,
    /// Дни работы (битовая маска, 0 — каждый день).
    #[serde(default)]
    pub days: u8,
}

fn validate_hhmm(s: &str) -> Result<(), ApiError> {
    let bad = || (StatusCode::UNPROCESSABLE_ENTITY, "время в формате ЧЧ:ММ".into());
    let (h, m) = s.split_once(':').ok_or_else(bad)?;
    let ok = h.len() == 2
        && m.len() == 2
        && h.parse::<u8>().map(|v| v < 24).unwrap_or(false)
        && m.parse::<u8>().map(|v| v < 60).unwrap_or(false);
    if ok {
        Ok(())
    } else {
        Err(bad())
    }
}

/// PUT /api/devices/{id}/schedule — расписание сна/пробуждения;
/// wake_time = null — удалить расписание.
pub async fn set_schedule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<SetSchedule>,
) -> Result<Json<Device>, ApiError> {
    fetch_device_row(&state.pool, &id).await?; // 404, если устройства нет
    match (&body.wake_time, &body.sleep_time) {
        (Some(w), Some(s)) => {
            validate_hhmm(w)?;
            validate_hhmm(s)?;
            sqlx::query(
                "INSERT INTO device_schedules (device_id, wake_time, sleep_time, days) \
                 VALUES (?, ?, ?, ?) \
                 ON CONFLICT(device_id) DO UPDATE SET \
                   wake_time = excluded.wake_time, sleep_time = excluded.sleep_time, \
                   days = excluded.days",
            )
            .bind(&id)
            .bind(w)
            .bind(s)
            .bind(body.days as i64)
            .execute(&state.pool)
            .await
            .map_err(internal)?;
        }
        (None, None) => {
            sqlx::query("DELETE FROM device_schedules WHERE device_id = ?")
                .bind(&id)
                .execute(&state.pool)
                .await
                .map_err(internal)?;
        }
        _ => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "укажите оба времени или уберите расписание целиком".into(),
            ))
        }
    }
    let row = fetch_device_row(&state.pool, &id).await?;
    Ok(Json(row.into()))
}

#[derive(Deserialize)]
pub struct StateQuery {
    pub device: String,
}

/// GET /api/player/state?device=<id> — активный плейлист + команды плееру.
/// Заодно регистрирует устройство и обновляет его last_seen.
pub async fn player_state(
    State(state): State<AppState>,
    Query(q): Query<StateQuery>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Result<Json<PlayerStateResponse>, ApiError> {
    upsert_device(&state.pool, &q.device, Some(&addr.ip().to_string()), None).await?;

    let playlist = match fetch_device_playlist(&state.pool, &q.device).await? {
        Some(pid) => Some(PlaylistDetail {
            playlist: fetch_playlist(&state.pool, pid).await?,
            items: fetch_items(&state.pool, pid).await?,
        }),
        None => None,
    };

    #[derive(sqlx::FromRow)]
    struct CommandRow {
        id: i64,
        command: String,
    }
    // Команды старше 10 минут не доставляем: «устаревшая» команда (особенно
    // сон) не должна сработать, когда устройство вернулось в сеть через часы.
    let cutoff = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
    let commands: Vec<PendingCommand> =
        sqlx::query_as::<_, CommandRow>(
            "SELECT id, command FROM commands WHERE device_id = ? AND status = 'pending' AND created_at >= ? ORDER BY id",
        )
        .bind(&q.device)
        .bind(&cutoff)
        .fetch_all(&state.pool)
        .await
        .map_err(internal)?
        .into_iter()
        .filter_map(|r| {
            serde_json::from_str::<shared::PlayerCommand>(&r.command)
                .map(|command| PendingCommand { id: r.id, command })
                .ok()
        })
        .collect();

    let volume: Option<(i64,)> =
        sqlx::query_as("SELECT volume FROM devices WHERE id = ?")
            .bind(&q.device)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;

    let sched: Option<(String, String, i64)> =
        sqlx::query_as(
            "SELECT wake_time, sleep_time, days FROM device_schedules WHERE device_id = ?",
        )
        .bind(&q.device)
        .fetch_optional(&state.pool)
        .await
        .map_err(internal)?;

    Ok(Json(PlayerStateResponse {
        playlist,
        commands,
        volume: volume.map(|(v,)| v as u8).unwrap_or(80),
        schedule: sched.map(|(wake_time, sleep_time, days)| DeviceSchedule {
            wake_time,
            sleep_time,
            days: days.max(0) as u8,
        }),
        // Обновление плеера: сервер — хаб, плеер качает exe здесь же (в ЛВС).
        update: crate::update::player_info(),
    }))
}

async fn fetch_device_playlist(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<i64>, ApiError> {
    let row: Option<(Option<i64>,)> =
        sqlx::query_as("SELECT playlist_id FROM devices WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(internal)?;
    Ok(row.and_then(|(pid,)| pid))
}

/// POST /api/player/heartbeat — статус плеера.
pub async fn heartbeat(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(hb): Json<Heartbeat>,
) -> Result<StatusCode, ApiError> {
    upsert_device(&state.pool, &hb.device_id, Some(&addr.ip().to_string()), hb.name.as_deref())
        .await?;
    let now = chrono::Utc::now().to_rfc3339();
    let status = match hb.status {
        PlayerStatus::Playing => "playing",
        PlayerStatus::Idle => "idle",
        PlayerStatus::Error => "error",
        PlayerStatus::Offline => "offline",
    };
    sqlx::query("UPDATE devices SET status = ?, last_seen = ?, uptime_secs = ? WHERE id = ?")
        .bind(status)
        .bind(&now)
        .bind(hb.uptime_secs.min(i64::MAX as u64) as i64)
        .bind(&hb.device_id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/player/ack — результат выполнения команды.
pub async fn ack_command(
    State(state): State<AppState>,
    Json(ack): Json<AckCommand>,
) -> Result<StatusCode, ApiError> {
    let status = if ack.ok { "done" } else { "failed" };
    let res = sqlx::query("UPDATE commands SET status = ? WHERE id = ? AND device_id = ?")
        .bind(status)
        .bind(ack.command_id)
        .bind(&ack.device_id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "команда не найдена".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------- пульт и мониторинг (Этап 5) ----------

/// POST /api/devices/{id}/command — поставить команду плееру
/// (play/pause/next/volume/reload/screenshot). Плеер заберёт её при
/// ближайшем опросе состояния (~5 секунд).
pub async fn send_command(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(command): Json<PlayerCommand>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT 1 FROM devices WHERE id = ?")
            .bind(&id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    if exists.is_none() {
        return Err((StatusCode::NOT_FOUND, "устройство не найдено".into()));
    }
    let now = chrono::Utc::now().to_rfc3339();
    // Просроченные (>10 мин) команды этого устройства удаляем — в очереди не копятся.
    let cutoff = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
    let _ = sqlx::query("DELETE FROM commands WHERE device_id = ? AND status = 'pending' AND created_at < ?")
        .bind(&id)
        .bind(&cutoff)
        .execute(&state.pool)
        .await;
    let res = sqlx::query(
        "INSERT INTO commands (device_id, command, status, created_at) VALUES (?, ?, 'pending', ?)",
    )
    .bind(&id)
    .bind(serde_json::to_string(&command).map_err(internal)?)
    .bind(&now)
    .execute(&state.pool)
    .await
    .map_err(internal)?;
    Ok(Json(serde_json::json!({ "command_id": res.last_insert_rowid() })))
}

/// POST /api/player/screenshot?device=<id> — плеер присылает BMP-скриншот
/// своего экрана (тело запроса — байты изображения).
pub async fn upload_screenshot(
    State(state): State<AppState>,
    Query(q): Query<StateQuery>,
    body: axum::body::Bytes,
) -> Result<StatusCode, ApiError> {
    if body.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "пустое изображение".into()));
    }
    // Скриншот 1080p 24-бит — ~6 МБ; 32 МБ заведомо достаточно с запасом.
    if body.len() > 32 * 1024 * 1024 {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "изображение слишком большое".into()));
    }
    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT 1 FROM devices WHERE id = ?")
            .bind(&q.device)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;
    if exists.is_none() {
        return Err((StatusCode::NOT_FOUND, "устройство не найдено".into()));
    }

    let dir = state.data_dir.join("screenshots");
    std::fs::create_dir_all(&dir).map_err(internal)?;
    // Имя файла из id устройства — экранируем недопустимые символы.
    let safe_id: String = q
        .device
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let path = dir.join(format!("{safe_id}.bmp"));
    let part = dir.join(format!("{safe_id}.bmp.part"));
    std::fs::write(&part, &body).map_err(internal)?;
    std::fs::rename(&part, &path).map_err(internal)?;

    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query("UPDATE devices SET screenshot_at = ? WHERE id = ?")
        .bind(&now)
        .bind(&q.device)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/devices/{id}/screenshot — последний скриншот экрана устройства.
pub async fn get_screenshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let safe_id: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let path = state.data_dir.join("screenshots").join(format!("{safe_id}.bmp"));
    let bytes = std::fs::read(&path)
        .map_err(|_| (StatusCode::NOT_FOUND, "скриншот ещё не снят".into()))?;
    Ok(Response::builder()
        .header("Content-Type", "image/bmp")
        .header("Cache-Control", "no-store")
        .body(axum::body::Body::from(bytes))
        .unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "ошибка").into_response()))
}

#[cfg(test)]
mod tests {
    use super::fetch_items;
    use crate::db;

    /// Этап 13: fetch_items отдаёт размер ролика из media.size —
    /// плеер сверяет по нему кэш.
    #[tokio::test]
    async fn fetch_items_includes_media_size() {
        let dir = std::env::temp_dir().join(format!(
            "ea-tv-api-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let pool = db::open(&dir).await.expect("открыть базу");
        let (m1,): (i64,) = sqlx::query_as(
            "INSERT INTO media (filename, stored_name, size, uploaded_at)
             VALUES ('a.mp4', 'a', 111, '2026-01-01T00:00:00Z') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .expect("ролик 1");
        let (m2,): (i64,) = sqlx::query_as(
            "INSERT INTO media (filename, stored_name, size, uploaded_at)
             VALUES ('b.mp4', 'b', 222, '2026-01-01T00:00:00Z') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .expect("ролик 2");
        let (pl,): (i64,) =
            sqlx::query_as("INSERT INTO playlists (name) VALUES ('тест') RETURNING id")
                .fetch_one(&pool)
                .await
                .expect("плейлист");
        sqlx::query("INSERT INTO playlist_items (playlist_id, media_id, position) VALUES (?, ?, 0)")
            .bind(pl)
            .bind(m1)
            .execute(&pool)
            .await
            .expect("элемент 1");
        sqlx::query("INSERT INTO playlist_items (playlist_id, media_id, position) VALUES (?, ?, 1)")
            .bind(pl)
            .bind(m2)
            .execute(&pool)
            .await
            .expect("элемент 2");

        let items = fetch_items(&pool, pl).await.expect("fetch_items");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_id, m1);
        assert_eq!(items[0].size, 111);
        assert_eq!(items[1].media_id, m2);
        assert_eq!(items[1].size, 222);

        drop(pool);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn temp_data_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ea-tv-api-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ))
    }

    /// Этап 16: имя-заготовка «Плеер-XXXXXXXX» заменяется настоящим именем
    /// из heartbeat; имя, изменённое вручную на дашборде, не перетирается.
    #[tokio::test]
    async fn upsert_device_placeholder_replaced_by_name() {
        let dir = temp_data_dir();
        let pool = db::open(&dir).await.expect("открыть базу");
        let id = "abc12345-ffff";

        // Первый запрос плеера (/api/player/state): имени нет → заготовка.
        super::upsert_device(&pool, id, Some("10.0.0.5"), None)
            .await
            .expect("регистрация");
        let (name,): (String,) = sqlx::query_as("SELECT name FROM devices WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("устройство");
        assert_eq!(name, "Плеер-abc12345");

        // Heartbeat с именем: заготовка заменена (инцидент 2026-12-31: на
        // дашборде навсегда оставалось «Плеер-XXXXXXXX»).
        super::upsert_device(&pool, id, Some("10.0.0.5"), Some("TV65_01_VNVGRD"))
            .await
            .expect("heartbeat");
        let (name,): (String,) = sqlx::query_as("SELECT name FROM devices WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("устройство");
        assert_eq!(name, "TV65_01_VNVGRD");

        // Ручное переименование на дашборде: heartbeat не перетирает.
        sqlx::query("UPDATE devices SET name = '65' WHERE id = ?")
            .bind(id)
            .execute(&pool)
            .await
            .expect("переименование");
        super::upsert_device(&pool, id, Some("10.0.0.5"), Some("TV65_01_VNVGRD"))
            .await
            .expect("heartbeat");
        let (name,): (String,) = sqlx::query_as("SELECT name FROM devices WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("устройство");
        assert_eq!(name, "65");

        drop(pool);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Этап 16: новому устройству сразу назначается плейлист по умолчанию;
    /// DELETE /api/devices/{id} убирает запись, расписание и команды.
    #[tokio::test]
    async fn upsert_device_default_playlist_and_delete_device() {
        let dir = temp_data_dir();
        let pool = db::open(&dir).await.expect("открыть базу");
        let (pl,): (i64,) =
            sqlx::query_as("INSERT INTO playlists (name) VALUES ('основной') RETURNING id")
                .fetch_one(&pool)
                .await
                .expect("плейлист");
        sqlx::query("UPDATE playlists SET is_default = 1 WHERE id = ?")
            .bind(pl)
            .execute(&pool)
            .await
            .expect("пометка");

        let id = "new-dev-1";
        super::upsert_device(&pool, id, Some("10.0.0.9"), Some("ТВ-гость"))
            .await
            .expect("регистрация");
        let (pid,): (Option<i64>,) =
            sqlx::query_as("SELECT playlist_id FROM devices WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("устройство");
        assert_eq!(pid, Some(pl));

        // Связанные записи для проверки удаления.
        sqlx::query("INSERT INTO device_schedules (device_id, wake_time, sleep_time, days) VALUES (?, '08:00', '23:00', 127)")
            .bind(id)
            .execute(&pool)
            .await
            .expect("расписание");
        sqlx::query("INSERT INTO commands (device_id, command, status, created_at) VALUES (?, '{}', 'pending', '2026-01-01T00:00:00Z')")
            .bind(id)
            .execute(&pool)
            .await
            .expect("команда");

        let st = super::AppState {
            pool: pool.clone(),
            data_dir: dir.clone(),
            port: 0,
        };
        let code = super::delete_device(
            axum::extract::State(st),
            axum::extract::Path(id.to_string()),
        )
        .await
        .expect("удаление");
        assert_eq!(code, axum::http::StatusCode::NO_CONTENT);
        let left: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM devices WHERE id = ?").bind(id).fetch_one(&pool).await.expect("проверка");
        assert_eq!(left.0, 0);
        let left: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM device_schedules WHERE device_id = ?")
            .bind(id).fetch_one(&pool).await.expect("проверка");
        assert_eq!(left.0, 0);
        let left: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM commands WHERE device_id = ?")
            .bind(id).fetch_one(&pool).await.expect("проверка");
        assert_eq!(left.0, 0);

        // Несуществующее устройство → 404.
        let st = super::AppState {
            pool: pool.clone(),
            data_dir: dir.clone(),
            port: 0,
        };
        let err = super::delete_device(
            axum::extract::State(st),
            axum::extract::Path("нет-такого".to_string()),
        )
        .await
        .expect_err("404");
        assert_eq!(err.0, axum::http::StatusCode::NOT_FOUND);

        drop(pool);
        std::fs::remove_dir_all(&dir).ok();
    }
}