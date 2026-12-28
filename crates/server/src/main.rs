//! EA-TV server —HTTP-сервер: медиа, плейлисты, API, web-панель.
//!
//! Этап 0: заглушка, отвечающая "EA-TV server ok" на `/`.

use axum::{Router, routing::get};

#[tokio::main]
async fn main() {
    let app = Router::new().route("/", get(index));

    let addr = "0.0.0.0:8080";
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("не удалось занять порт 8080 — сервер уже запущен?");

    println!("EA-TV server запущен: http://{}", listener.local_addr().expect("адрес"));

    axum::serve(listener, app).await.expect("сервер аварийно завершился");
}

async fn index() -> &'static str {
    "EA-TV server ok"
}