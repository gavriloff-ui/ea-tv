//! EA-TV server — HTTP-сервер: медиа, плейлисты, API, web-панель.
//!
//! Этап 3: REST API (медиа + плейлисты + устройства/плеер), раздача видео
//! с Range-поддержкой. Web-панель (дашборд) — этап 4.

mod api;
mod db;
mod media;

use std::path::PathBuf;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get};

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

    let pool = db::open(&data_dir).await.expect("не удалось открыть базу данных");
    let state = api::AppState { pool, data_dir };

    let app = Router::new()
        .route("/", get(index))
        // Медиа
        .route("/api/media", get(api::list_media).post(api::upload_media))
        .route("/api/media/{id}", delete(api::delete_media))
        .route("/media/{id}/file", get(api::get_media_file))
        // Плейлисты
        .route("/api/playlists", get(api::list_playlists).post(api::create_playlist))
        .route(
            "/api/playlists/{id}",
            get(api::get_playlist).put(api::update_playlist).delete(api::delete_playlist),
        )
        // Устройства и плеер
        .route("/api/devices", get(api::list_devices))
        .route("/api/devices/{id}/playlist", axum::routing::put(api::assign_playlist))
        .route("/api/player/state", get(api::player_state))
        .route("/api/player/heartbeat", axum::routing::post(api::heartbeat))
        .route("/api/player/ack", axum::routing::post(api::ack_command))
        // Видео могут быть тяжёлыми — поднимаем лимит тела запроса до 2 GiB.
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024))
        .with_state(state);

    let addr = "0.0.0.0:8080";
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("не удалось занять порт 8080 — сервер уже запущен?");

    println!("EA-TV server запущен: http://{}", listener.local_addr().expect("адрес"));

    // ConnectInfo нужен хендлерам плеера (IP устройства в heartbeat/state).
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .expect("сервер аварийно завершился");
}

async fn index() -> &'static str {
    "EA-TV server ok"
}