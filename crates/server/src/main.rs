//! EA-TV server — HTTP-сервер: медиа, плейлисты, API, web-панель.
//!
//! Этап 4: REST API (медиа + плейлисты + устройства/плеер), раздача видео
//! с Range-поддержкой, дашборд (web/ встраивается в бинарник через rust-embed).

mod api;
mod db;
mod installer;
mod media;
mod uninstall;
mod update;

use std::path::PathBuf;
use std::time::Duration;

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
    update::init(&data_dir);

    // Этап 11: guard обновления при старте — счётчик запусков после подмены
    // exe; при исчерпании попыток откатывает exe и организует перезапуск
    // (процесс паркуется до отложенного выхода).
    let update_pending = match update::startup_guard() {
        update::StartupOutcome::RolledBack => {
            std::future::pending::<()>().await;
            return;
        }
        update::StartupOutcome::PendingConfirm => true,
        update::StartupOutcome::Normal => false,
    };

    let pool = db::open(&data_dir).await.expect("не удалось открыть базу данных");
    tracing::info!("база данных: {}", data_dir.display());

    // Порт можно переопределить (тесты, несколько инстансов): EA_TV_ADDR=host:port.
    let addr = std::env::var("EA_TV_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    // Повтор привязки порта: после самообновления новый процесс стартует,
    // пока старый ещё держит порт — ждём освобождения (до ~15 секунд).
    let listener = {
        let mut attempts = 0u32;
        loop {
            match tokio::net::TcpListener::bind(&addr).await {
                Ok(l) => break l,
                Err(e) if attempts < 30 => {
                    attempts += 1;
                    tracing::warn!("порт {addr} занят ({e}) — повтор через 0.5 c");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => panic!("не удалось занять порт {addr}: {e}"),
            }
        }
    };
    tracing::info!("EA-TV server запущен: http://{}", listener.local_addr().expect("адрес"));
    let addr = listener.local_addr().expect("адрес");
    update::set_port(addr);

    let state = api::AppState {
        pool,
        data_dir,
        port: addr.port(),
    };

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
        // Плейлист по умолчанию (этап 16): новым устройствам назначается он.
        .route("/api/playlists/{id}/default", axum::routing::put(api::set_playlist_default))
        // Устройства и плеер
        .route("/api/devices", get(api::list_devices))
        .route(
            "/api/devices/{id}",
            put(api::update_device).delete(api::delete_device),
        )
        .route("/api/devices/{id}/playlist", axum::routing::put(api::assign_playlist))
        .route("/api/devices/{id}/schedule", axum::routing::put(api::set_schedule))
        .route("/api/devices/{id}/command", axum::routing::post(api::send_command))
        .route("/api/devices/{id}/screenshot", get(api::get_screenshot))
        .route("/api/player/state", get(api::player_state))
        .route("/api/player/heartbeat", axum::routing::post(api::heartbeat))
        .route("/api/player/ack", axum::routing::post(api::ack_command))
        .route("/api/player/screenshot", axum::routing::post(api::upload_screenshot))
        // Обновления: статус/проверка/самообновление сервера + раздача
        // плеерного exe устройствам (сервер — хаб обновлений в ЛВС).
        .route("/api/update/status", get(update::status_handler))
        .route("/api/update/check", axum::routing::post(update::check_handler))
        .route("/api/update/apply", axum::routing::post(update::apply_handler))
        .route(
            "/api/update/rollback",
            axum::routing::post(update::rollback_handler),
        )
        .route("/api/updates/player", get(update::player_file_handler))
        // Хаб WebView2 Runtime для launcher'а (ТВ-ПК без интернета): метаданные
        // набора (версия/размер/готовность) и сам инсталлятор Microsoft.
        .route("/api/updates/webview2/info", get(update::webview2_info_handler))
        .route("/api/updates/webview2", get(update::webview2_file_handler))
        // Launcher установки клиентского плеера (.ps1 с адресом сервера внутри).
        .route("/api/installer", get(installer::handler))
        // Скрипт полного удаления плеера с ТВ-ПК (тест циклов чистой установки).
        .route("/api/uninstaller", get(uninstall::handler))
        // Дашборд (статика из бинарника)
        .route("/style.css", get(asset))
        .route("/app.js", get(asset))
        // Видео могут быть тяжёлыми — поднимаем лимит тела запроса до 2 GiB.
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024))
        .with_state(state);

    // Фоновые проверки последнего релиза (GitHub) и кэш бинарников обновлений.
    update::spawn_background();
    // Хаб WebView2 Runtime: докачать инсталлятор Microsoft, если его нет в кэше
    // (ТВ-ПК без интернета — сервер раздаёт инсталлятор launcher'у).
    update::spawn_webview2_background();
    // Этап 11: подтверждение обновления (снятие меток через 30 c живой работы).
    update::spawn_confirm(update_pending);

    // Этап 11: остановка слушателя по запросу — самообновление в неслужебном
    // режиме гасит порт старого процесса, чтобы новый привязался и его
    // удалось пробовать до отложенного выхода.
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    update::set_shutdown_tx(shutdown_tx);

    // ConnectInfo нужен хендлерам плеера (IP устройства в heartbeat/state).
    let serve = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    );
    tokio::select! {
        r = serve => r.expect("сервер аварийно завершился"),
        _ = shutdown_rx => {
            tracing::info!("слушатель остановлен по запросу (самообновление)");
        }
    }
    // Если идёт наблюдение за обновлённым exe — задача пробы решит судьбу
    // процесса (отложенный выход либо откат), main не завершается раньше.
    // Жёсткий предел (0.8.2): pending() никогда не разрешится сам, так что
    // этот await завершится только по таймауту — значит, задача наблюдения
    // зависла или мертва. Раньше именно здесь процесс повисал навсегда
    // (зомби-родители инцидента 0.8.1).
    if update::rollback_watch_active() {
        let _ =
            tokio::time::timeout(update::WATCH_PARK_TIMEOUT, std::future::pending::<()>()).await;
        tracing::error!(
            "наблюдение за откатом не завершилось за {:?} — принудительный выход",
            update::WATCH_PARK_TIMEOUT
        );
        std::process::exit(0);
    }
}