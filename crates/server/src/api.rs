//! REST API: медиа и плейлисты.

use std::path::PathBuf;

use axum::extract::multipart::Multipart;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use sqlx::SqlitePool;

use shared::{Media, Playlist, PlaylistDetail, PlaylistItem};

use crate::media;

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub data_dir: PathBuf,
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
    uploaded_at: String,
}

impl From<MediaRow> for Media {
    fn from(r: MediaRow) -> Self {
        Self {
            id: r.id,
            filename: r.filename,
            stored_name: r.stored_name,
            size: r.size,
            duration: r.duration,
            uploaded_at: r.uploaded_at,
        }
    }
}

/// GET /api/media
pub async fn list_media(State(state): State<AppState>) -> Result<Json<Vec<Media>>, ApiError> {
    let rows = sqlx::query_as::<_, MediaRow>(
        "SELECT id, filename, stored_name, size, duration, uploaded_at FROM media ORDER BY id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// POST /api/media — multipart-загрузка, поле `file`.
pub async fn upload_media(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<Media>), ApiError> {
    let mut saved: Option<Media> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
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
        std::fs::create_dir_all(path.parent().unwrap()).map_err(internal)?;

        let mut file = tokio::fs::File::create(&path).await.map_err(internal)?;
        let mut size: i64 = 0;
        while let Some(chunk) = futures_util::StreamExt::next(&mut field).await {
            let chunk = chunk.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            size += chunk.len() as i64;
            tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await.map_err(internal)?;
        }
        tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(internal)?;
        drop(file);

        let uploaded_at = chrono::Utc::now().to_rfc3339();
        let row = sqlx::query_as::<_, MediaRow>(
            "INSERT INTO media (filename, stored_name, size, duration, uploaded_at)
             VALUES (?, ?, ?, NULL, ?)
             RETURNING id, filename, stored_name, size, duration, uploaded_at",
        )
        .bind(&original)
        .bind(&stored)
        .bind(size)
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
        sqlx::query_as("SELECT id, filename, stored_name, size, duration, uploaded_at FROM media WHERE id = ?")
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
    Ok(StatusCode::NO_CONTENT)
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
}

impl From<PlaylistRow> for Playlist {
    fn from(r: PlaylistRow) -> Self {
        Self { id: r.id, name: r.name }
    }
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: i64,
    playlist_id: i64,
    media_id: i64,
    position: i32,
}

impl From<ItemRow> for PlaylistItem {
    fn from(r: ItemRow) -> Self {
        Self { id: r.id, playlist_id: r.playlist_id, media_id: r.media_id, position: r.position }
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
    let rows = sqlx::query_as::<_, PlaylistRow>("SELECT id, name FROM playlists ORDER BY id")
        .fetch_all(&state.pool)
        .await
        .map_err(internal)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// POST /api/playlists
pub async fn create_playlist(
    State(state): State<AppState>,
    Json(body): Json<CreatePlaylist>,
) -> Result<(StatusCode, Json<Playlist>), ApiError> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "пустое имя плейлиста".into()));
    }
    let row = sqlx::query_as::<_, PlaylistRow>("INSERT INTO playlists (name) VALUES (?) RETURNING id, name")
        .bind(name)
        .fetch_one(&state.pool)
        .await
        .map_err(internal)?;
    Ok((StatusCode::CREATED, Json(row.into())))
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
pub async fn delete_playlist(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let res = sqlx::query("DELETE FROM playlists WHERE id = ?")
        .bind(id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "плейлист не найден".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn fetch_playlist(pool: &SqlitePool, id: i64) -> Result<Playlist, ApiError> {
    let row = sqlx::query_as::<_, PlaylistRow>("SELECT id, name FROM playlists WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(internal)?;
    row.map(Into::into)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "плейлист не найден".into()))
}

async fn fetch_items(pool: &SqlitePool, playlist_id: i64) -> Result<Vec<PlaylistItem>, ApiError> {
    let rows = sqlx::query_as::<_, ItemRow>(
        "SELECT id, playlist_id, media_id, position FROM playlist_items
         WHERE playlist_id = ? ORDER BY position",
    )
    .bind(playlist_id)
    .fetch_all(pool)
    .await
    .map_err(internal)?;
    Ok(rows.into_iter().map(Into::into).collect())
}