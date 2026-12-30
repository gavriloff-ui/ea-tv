//! Логирование для сервера и плеера: tracing + файл с подневной ротацией
//! в `<data_dir>/logs/<app>.log.YYYY-MM-DD`, плюс вывод в консоль.
//! Старые логи (старше `RETENTION_DAYS`) удаляются при старте.

use std::path::Path;

/// Сколько дней хранить лог-файлы.
pub const RETENTION_DAYS: i64 = 30;

/// Инициализировать логгер.
///
/// * `app` — префикс имени файла (`server` или `player`);
/// * `data_dir` — каталог данных, внутри создаётся `logs/`.
pub fn init(app: &str, data_dir: &Path) {
    use tracing_subscriber::prelude::*;

    let log_dir = data_dir.join("logs");
    if std::fs::create_dir_all(&log_dir).is_ok() {
        let removed = clean_old_logs(&log_dir, app, RETENTION_DAYS);
        if removed > 0 {
            eprintln!("логи: удалено старых файлов: {removed}");
        }
    }

    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info".into());

    // Если каталог логов не создался — пишем только в консоль.
    let installed = if log_dir.is_dir() {
        let prefix = format!("{app}.log");
        // Отдельный слой для файла. Дублировать в stderr нельзя: writer.and()
        // печатает каждую строку в оба места, а консоль уже покрыт fmt::layer —
        // строки лога выводились бы дважды.
        let file_layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(tracing_appender::rolling::daily(&log_dir, prefix));
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(tracing_subscriber::fmt::layer())
                .with(file_layer)
                .with(env_filter),
        )
    } else {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(tracing_subscriber::fmt::layer())
                .with(env_filter),
        )
    };
    installed.ok();
}

/// Удалить лог-файлы `<app>.log*` старше `days` дней; вернуть число удалённых.
/// Отдельная функция — её покрывает unit-тест.
pub fn clean_old_logs(log_dir: &Path, app: &str, days: i64) -> usize {
    let Some(cutoff) = chrono::Local::now()
        .checked_sub_days(chrono::Days::new(days.max(0) as u64))
        .map(|d| d.format("%Y-%m-%d").to_string())
    else {
        return 0;
    };
    let prefix = format!("{app}.log.");
    let mut removed = 0;
    let entries = match std::fs::read_dir(log_dir) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(date) = name.strip_prefix(&prefix) else {
            continue;
        };
        let date = date.trim_end_matches(".gz");
        // Имя вида server.log.2026-11-30 — сравниваем строки ISO-дат.
        if date.len() == 10 && date < cutoff.as_str() {
            if std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_old_logs_removes_only_stale() {
        let dir = std::env::temp_dir().join(format!("ea-tv-logtest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = chrono::Local::now() - chrono::Duration::days(60);
        let recent = chrono::Local::now() - chrono::Duration::days(2);
        std::fs::write(dir.join(format!("server.log.{}", old.format("%Y-%m-%d"))), b"x").unwrap();
        std::fs::write(dir.join(format!("server.log.{}", recent.format("%Y-%m-%d"))), b"x").unwrap();
        std::fs::write(dir.join("not-a-log.txt"), b"x").unwrap();

        let removed = clean_old_logs(&dir, "server", RETENTION_DAYS);
        assert_eq!(removed, 1);
        assert!(!dir.join(format!("server.log.{}", old.format("%Y-%m-%d"))).exists());
        assert!(dir.join(format!("server.log.{}", recent.format("%Y-%m-%d"))).exists());

        std::fs::remove_dir_all(&dir).ok();
    }
}
