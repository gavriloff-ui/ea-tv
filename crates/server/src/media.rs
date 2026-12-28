//! Загрузка и раздача медиафайлов.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Имя файла на диске: метка времени + pid + расширение. Ординарное имя
/// храним в БД, на диске — только это (защита от путей и подставных имён).
pub fn stored_name(original: &str) -> String {
    let ext = Path::new(original)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4")
        .to_ascii_lowercase();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{ts}-{}.{ext}", std::process::id())
}

pub fn media_path(data_dir: &Path, stored_name: &str) -> PathBuf {
    data_dir.join("media").join(stored_name)
}

/// Путь к миниатюре ролика: `data/thumbs/<id>.jpg` (ключ — id из БД).
pub fn thumb_path(data_dir: &Path, id: i64) -> PathBuf {
    data_dir.join("thumbs").join(format!("{id}.jpg"))
}

/// Минимум свободного места на диске сервера для загрузки медиа.
pub const MIN_FREE_BYTES: u64 = 100 * 1024 * 1024; // 100 MiB

/// Свободное место на диске с `dir` (байты); `None` — если определить не удалось.
pub fn free_space(dir: &Path) -> Option<u64> {
    disk_space::DiskSpace::new(dir).ok().map(|d| d.available)
}

/// Раздать файл с поддержкой HTTP Range (206) — иначе `<video>` в браузере
/// не сможет перематывать.
pub async fn serve_file(path: &Path, headers: &HeaderMap) -> Response {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return (StatusCode::NOT_FOUND, "файл не найден").into_response();
    };
    let total = meta.len();

    // Диапазон вида "bytes=START-END", "bytes=START-" или "bytes=-N".
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_range)
        .and_then(|spec| resolve_range(spec, total));

    let (status, start, end) = match range {
        Some((start, end)) if start <= end => (StatusCode::PARTIAL_CONTENT, start, end),
        // Неверный/невыполнимый диапазон — весь файл.
        _ => (StatusCode::OK, 0, total.saturating_sub(1)),
    };
    let length = end - start + 1;

    let file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "ошибка чтения").into_response(),
    };
    use tokio::io::{AsyncSeekExt, AsyncReadExt};
    let mut file = file;
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "ошибка чтения").into_response();
    }
    let mut buf = vec![0u8; length as usize];
    if file.read_exact(&mut buf).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "ошибка чтения").into_response();
    }

    let mut res = Response::new(Body::from(buf));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, "video/mp4".parse().unwrap());
    h.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    if status == StatusCode::PARTIAL_CONTENT {
        h.insert(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}").parse().unwrap(),
        );
    }
    h.insert(header::CONTENT_LENGTH, length.to_string().parse().unwrap());
    res
}

/// Разобрать заголовок Range. Поддерживаем только один диапазон.
#[derive(Debug, PartialEq)]
enum RangeSpec {
    /// От START до конца.
    From(u64),
    /// Последние N байт.
    Last(u64),
    /// Между START и END включительно.
    Between(u64, u64),
}

fn parse_range(value: &str) -> Option<RangeSpec> {
    let spec = value.strip_prefix("bytes=")?.trim();
    if let Some(rest) = spec.strip_prefix('-') {
        let n: u64 = rest.parse().ok()?;
        return Some(RangeSpec::Last(n));
    }
    let (a, b) = spec.split_once('-')?;
    let start: u64 = a.parse().ok()?;
    let end = if b.is_empty() { None } else { Some(b.parse().ok()?) };
    Some(match end {
        Some(end) => RangeSpec::Between(start, end),
        None => RangeSpec::From(start),
    })
}

fn resolve_range(spec: RangeSpec, total: u64) -> Option<(u64, u64)> {
    let last = total.saturating_sub(1);
    let (start, end) = match spec {
        RangeSpec::From(start) => (start, last),
        RangeSpec::Last(n) => (last.saturating_sub(n - 1), last),
        RangeSpec::Between(start, end) => (start, end.min(last)),
    };
    if start <= end && total > 0 {
        Some((start, end))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_name_keeps_lowercased_ext() {
        let n = stored_name("Ролик.MP4");
        assert!(n.ends_with(".mp4"), "получено: {n}");
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-99"), Some(RangeSpec::Between(0, 99)));
        assert_eq!(parse_range("bytes=500-"), Some(RangeSpec::From(500)));
        assert_eq!(parse_range("bytes=-200"), Some(RangeSpec::Last(200)));
        assert_eq!(parse_range("items=abc-def"), None);
    }

    #[test]
    fn range_resolution() {
        // Всего 1000 байт (0..=999).
        assert_eq!(resolve_range(RangeSpec::Between(0, 999), 1000), Some((0, 999)));
        assert_eq!(resolve_range(RangeSpec::Between(500, 2000), 1000), Some((500, 999)));
        assert_eq!(resolve_range(RangeSpec::From(999), 1000), Some((999, 999)));
        assert_eq!(resolve_range(RangeSpec::Last(100), 1000), Some((900, 999)));
        assert_eq!(resolve_range(RangeSpec::From(2000), 1000), None);
    }
}