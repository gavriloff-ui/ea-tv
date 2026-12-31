//! SQLite: подключение и миграции.

use std::path::Path;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS playlists (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS devices (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    ip          TEXT,
    playlist_id INTEGER REFERENCES playlists(id),
    volume      INTEGER NOT NULL DEFAULT 80,
    last_seen   TEXT,
    status      TEXT NOT NULL DEFAULT 'offline',
    screenshot_at TEXT
);

CREATE TABLE IF NOT EXISTS media (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    filename    TEXT NOT NULL,
    stored_name TEXT NOT NULL UNIQUE,
    size        INTEGER NOT NULL,
    duration    REAL,
    width       INTEGER,
    height      INTEGER,
    uploaded_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS playlist_items (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    media_id    INTEGER NOT NULL REFERENCES media(id),
    position    INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_playlist_items_playlist ON playlist_items(playlist_id, position);

CREATE TABLE IF NOT EXISTS commands (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id   TEXT NOT NULL,
    command     TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'pending',
    created_at  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_commands_device ON commands(device_id, status);

CREATE TABLE IF NOT EXISTS device_schedules (
    device_id  TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    wake_time  TEXT NOT NULL,
    sleep_time TEXT NOT NULL,
    days       INTEGER NOT NULL DEFAULT 0
);
"#;

/// Открыть (и при необходимости создать) базу `ea-tv.db` в каталоге данных.
pub async fn open(data_dir: &Path) -> anyhow::Result<SqlitePool> {
    std::fs::create_dir_all(data_dir)?;
    let db_path = data_dir.join("ea-tv.db");
    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        // WAL: чтения не блокируют запись.
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        // Ждать захвата блокировки, а не падать сразу (0.8.2): в логе инцидента
        // sqlx выдавал slow-acquire 2.5-9.9 c, когда несколько процессов (зомби
        // после неудачного обновления) писали в одну базу.
        .busy_timeout(std::time::Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await?;
    // raw_sql: в одной строке несколько CREATE TABLE — query() не prepared-запрос.
    sqlx::raw_sql(SCHEMA).execute(&pool).await?;
    // Миграция: колонка screenshot_at появилась в Этапе 5.
    let has_col: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM pragma_table_info('devices') WHERE name = 'screenshot_at'")
            .fetch_one(&pool)
            .await?;
    if has_col.0 == 0 {
        sqlx::query("ALTER TABLE devices ADD COLUMN screenshot_at TEXT")
            .execute(&pool)
            .await?;
    }
    // Миграция: разрешение кадра (v0.4.0) — браузер снимает его при загрузке
    // или лениво для старых роликов.
    let has_col: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM pragma_table_info('media') WHERE name = 'width'")
            .fetch_one(&pool)
            .await?;
    if has_col.0 == 0 {
        sqlx::query("ALTER TABLE media ADD COLUMN width INTEGER")
            .execute(&pool)
            .await?;
        sqlx::query("ALTER TABLE media ADD COLUMN height INTEGER")
            .execute(&pool)
            .await?;
    }
    // Миграция: время работы плеера (v0.6.0) — приходит в heartbeat.
    let has_col: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM pragma_table_info('devices') WHERE name = 'uptime_secs'")
            .fetch_one(&pool)
            .await?;
    if has_col.0 == 0 {
        sqlx::query("ALTER TABLE devices ADD COLUMN uptime_secs INTEGER")
            .execute(&pool)
            .await?;
    }
    // Миграция: плейлист по умолчанию (v0.11.0, этап 16) — новым устройствам
    // назначается при регистрации. У существующих баз по умолчанию помечаем
    // самый старый плейлист (первый созданный); только один раз — при добавлении
    // колонки (дальше пометкой управляет пользователь).
    let has_col: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM pragma_table_info('playlists') WHERE name = 'is_default'",
    )
    .fetch_one(&pool)
    .await?;
    if has_col.0 == 0 {
        sqlx::query("ALTER TABLE playlists ADD COLUMN is_default INTEGER NOT NULL DEFAULT 0")
            .execute(&pool)
            .await?;
        sqlx::query(
            "UPDATE playlists SET is_default = 1 WHERE id = (SELECT MIN(id) FROM playlists)",
        )
        .execute(&pool)
        .await?;
    }
    Ok(pool)
}