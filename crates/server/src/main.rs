//! EA-TV server — HTTP-сервер: медиа, плейлисты, API, web-панель.
//!
//! Этап 4: REST API (медиа + плейлисты + устройства/плеер), раздача видео
//! с Range-поддержкой, дашборд (web/ встраивается в бинарник через rust-embed).

mod api;
mod db;
mod media;

use std::path::PathBuf;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::response::IntoResponse;
use axum::routing::{delete, get, put};
use rust_embed::Embed;

/// Статика дашборда, вшитая в бинарник при сборке (debug-embed в dev-режиме).
#[derive(Embed)]
#[folder = "web/"]
struct Web;

async fn index() -> axum::response::Response {
    asset_response("index.html")
}

/// GET /api/version — версия и номер сборки (для дашборда).
async fn version() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "build": env!("EA_BUILD"),
    }))
}

async fn asset(uri: axum::http::Uri) -> axum::response::Response {
    let path = uri.path().trim_start_matches('/');
    asset_response(path)
}

fn asset_response(path: &str) -> axum::response::Response {
    match Web::get(path) {
        Some(file) => {
            let mime = match path.rsplit_once('.').map(|(_, ext)| ext) {
                Some("html") => "text/html; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                Some("js") => "text/javascript; charset=utf-8",
                _ => "application/octet-stream",
            };
            axum::response::Response::builder()
                .header("Content-Type", mime)
                // Панель часто обновляется — браузер не должен кешировать старую JS/HTML.
                .header("Cache-Control", "no-cache")
                .body(axum::body::Body::from(file.data.into_owned()))
                .unwrap_or_else(|_| axum::response::Response::new(axum::body::Body::empty()))
        }
        None => (axum::http::StatusCode::NOT_FOUND, "не найдено").into_response(),
    }
}

#[tokio::main]
async fn main() {
    // Каталог данных: рядом с exe или ./data (gitignore).
    let data_dir = std::env::var_os("EA_TV_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let beside_exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("data")));
            beside_exe.filter(|p| p.exists()).unwrap_or_else(|| PathBuf::from("data"))
        });

    shared::logging::init("server", &data_dir);

    let pool = db::open(&data_dir).await.expect("не удалось открыть базу данных");
    tracing::info!("база данных: {}", data_dir.display());
    let state = api::AppState { pool, data_dir };

    let app = Router::new()
        .route("/", get(index))
        .route("/api/version", get(version))
        // Медиа
        .route("/api/media", get(api::list_media).post(api::upload_media))
        .route(
            "/api/media/{id}",
            delete(api::delete_media).put(api::update_media),
        )
        .route("/api/media/{id}/thumb", axum::routing::post(api::put_media_thumb))
        .route("/api/media/{id}/download", get(api::download_media))
        .route("/media/{id}/file", get(api::get_media_file))
        .route("/media/{id}/thumb", get(api::get_media_thumb))
        // Плейлисты
        .route("/api/playlists", get(api::list_playlists).post(api::create_playlist))
        .route(
            "/api/playlists/{id}",
            get(api::get_playlist).put(api::update_playlist).delete(api::delete_playlist),
        )
        .route("/api/playlists/{id}/duplicate", axum::routing::post(api::duplicate_playlist))
        // Устройства и плеер
        .route("/api/devices", get(api::list_devices))
        .route("/api/devices/{id}", put(api::update_device))
        .route("/api/devices/{id}/playlist", axum::routing::put(api::assign_playlist))
        .route("/api/devices/{id}/schedule", axum::routing::put(api::set_schedule))
        .route("/api/devices/{id}/command", axum::routing::post(api::send_command))
        .route("/api/devices/{id}/screenshot", get(api::get_screenshot))
        .route("/api/player/state", get(api::player_state))
        .route("/api/player/heartbeat", axum::routing::post(api::heartbeat))
        .route("/api/player/ack", axum::routing::post(api::ack_command))
        .route("/api/player/screenshot", axum::routing::post(api::upload_screenshot))
        // Дашборд (статика из бинарника)
        .route("/style.css", get(asset))
        .route("/app.js", get(asset))
        // Видео могут быть тяжёлыми — поднимаем лимит тела запроса до 2 GiB.
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024))
        .with_state(state);

    let addr = "0.0.0.0:8080";
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("не удалось занять порт 8080 — сервер уже запущен?");

    tracing::info!("EA-TV server запущен: http://{}", listener.local_addr().expect("адрес"));

    // ConnectInfo нужен хендлерам плеера (IP устройства в heartbeat/state).
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .expect("сервер аварийно завершился");
}