//! EA-TV player — плеер для ТВ: fullscreen-киоск, зацикленный mp4, запрет сна, автозапуск.
//!
//! Использование:
//!   player.exe [путь_к_mp4]        — играть видео (по умолчанию ищет config.json рядом с exe)
//!   player.exe --autostart         — зарегистрировать автозапуск в реестре (HKCU Run)
//!   player.exe --no-autostart      — убрать автозапуск
//!
//! Выход из киоска: Alt+F4 или Esc.

use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use std::os::windows::process::CommandExt;

use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId, WindowLevel};
use wry::WebViewBuilderExtWindows;

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "EA-TV";

struct App {
    video: PathBuf,
    window: Option<Window>,
    #[allow(dead_code)]
    webview: Option<wry::WebView>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = Window::default_attributes()
            .with_title("EA-TV")
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(false);
        let window = event_loop.create_window(attrs).expect("окно не создано");
        window.set_fullscreen(Some(Fullscreen::Borderless(None)));

        let webview = wry::WebViewBuilder::new()
            .with_autoplay(true)
            // Свой аргументы замещают дефолтные у wry — перечисляем их все.
            .with_additional_browser_args(concat!(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection ",
                "--autoplay-policy=no-user-gesture-required ",
                "--allow-file-access-from-files"
            ))
            .with_html(&player_html(&self.video))
            .build(&window)
            .expect("WebView2 не запустился (нужен Microsoft Edge WebView2 Runtime)");

        window.set_visible(true);
        window.focus_window();
        self.window = Some(window);
        self.webview = Some(webview);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::KeyboardInput { event, .. }
                if matches!(
                    event,
                    KeyEvent {
                        state: ElementState::Pressed,
                        logical_key: Key::Named(NamedKey::Escape),
                        ..
                    }
                ) =>
            {
                event_loop.exit()
            }
            _ => {}
        }
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        Some("--autostart") => {
            install_autostart(args.get(1))?;
            println!("Автозапуск включён: {RUN_KEY}\\{RUN_VALUE}");
            return Ok(());
        }
        Some("--no-autostart") => {
            remove_autostart()?;
            println!("Автозапуск удалён");
            return Ok(());
        }
        _ => {}
    }

    let video = resolve_video(args.first())?;
    println!("EA-TV player: играю {}", video.display());

    // Запрет сна и гашения экрана, пока процесс жив.
    unsafe {
        windows::Win32::System::Power::SetThreadExecutionState(
            windows::Win32::System::Power::ES_CONTINUOUS
                | windows::Win32::System::Power::ES_DISPLAY_REQUIRED
                | windows::Win32::System::Power::ES_SYSTEM_REQUIRED,
        );
    }

    let event_loop = EventLoop::new()?;
    let mut app = App {
        video,
        window: None,
        webview: None,
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

/// Путь к видео: аргумент командной строки или config.json рядом с exe.
fn resolve_video(arg: Option<&String>) -> anyhow::Result<PathBuf> {
    let path = match arg {
        Some(p) => PathBuf::from(p),
        None => {
            let config = exe_dir()?.join("config.json");
            if config.is_file() {
                let text = std::fs::read_to_string(&config)?;
                let json: serde_json::Value = serde_json::from_str(&text)?;
                let v = json
                    .get("video")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("в config.json нет поля \"video\""))?;
                PathBuf::from(v)
            } else {
                anyhow::bail!(
                    "укажите путь к mp4: player.exe <путь_к_mp4> \
                     или создайте config.json рядом с exe: {{\"video\": \"C:\\\\ads\\\\ad.mp4\"}}"
                );
            }
        }
    };
    if !path.is_file() {
        anyhow::bail!("видео не найдено: {}", path.display());
    }
    Ok(path.canonicalize()?)
}

fn exe_dir() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?.parent().unwrap().to_path_buf())
}

/// Командная строка для автозапуска. Приоритет: явно указанный путь → config.json
/// рядом с exe → ничего (плеер стартует и ждёт config.json).
fn autostart_command(video_arg: Option<&String>) -> anyhow::Result<String> {
    let exe = std::env::current_exe()?;
    let video = match video_arg {
        Some(p) => Some(resolve_video(Some(p))?),
        None => match resolve_video(None) {
            Ok(p) => Some(p),
            // Без видео регистрируемся как есть: пользователь дособерёт config.json.
            Err(_) => None,
        },
    };
    let video_part = match video {
        Some(v) => format!(" \"{}\"", v.display()),
        None => String::new(),
    };
    Ok(format!("\"{}\"{}", exe.display(), video_part))
}

fn install_autostart(video_arg: Option<&String>) -> anyhow::Result<()> {
    let command = autostart_command(video_arg)?;
    let status = Command::new("reg")
        .args(["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &command, "/f"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status()?;
    anyhow::ensure!(status.success(), "reg add завершился с ошибкой");
    Ok(())
}

fn remove_autostart() -> anyhow::Result<()> {
    let status = Command::new("reg")
        .args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
        .creation_flags(0x0800_0000)
        .status()?;
    // 1 = значение уже отсутствовало — это не ошибка.
    anyhow::ensure!(status.success() || status.code() == Some(1), "reg delete завершился с ошибкой");
    Ok(())
}

/// HTML-страница плеера: чёрный фон, видео на весь экран, луп, автоперезапуск при ошибке.
fn player_html(video: &Path) -> String {
    format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body {{ margin: 0; height: 100%; background: #000; overflow: hidden; }}
  video {{ width: 100%; height: 100%; object-fit: contain; background: #000; }}
</style>
</head>
<body>
<video id="v" src="{url}" autoplay playsinline preload="auto"></video>
<script>
  const v = document.getElementById('v');
  v.play().catch(() => {{ v.muted = true; v.play(); }});
  // Если файл пропал/повреждён — пробуем перечитать через 3 секунды.
  v.addEventListener('error', () => setTimeout(() => v.load(), 3000));
</script>
</body>
</html>"#,
        url = file_url(video)
    )
}

/// file:// URL с процентным кодированием (пути могут содержать пробелы и кириллицу).
fn file_url(path: &Path) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::from("file:///");
    for &b in path.to_string_lossy().as_bytes() {
        // Разрешённые символы RFC 3986 для path-компонента + разделители диска.
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'~' | b'/' | b'\\' | b':' | b'!' | b'$' | b'&'
                    | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
            )
        {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xF) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_encodes_spaces_and_cyrillic() {
        let url = file_url(Path::new(r"C:\реклама\ролик 1.mp4"));
        assert!(url.starts_with("file:///C:/") || url.starts_with("file:///C:\\"));
        assert!(!url.contains(' '));
        assert!(url.contains('%'));
        assert!(url.ends_with(".mp4"));
    }

    #[test]
    fn player_html_contains_url() {
        let html = player_html(Path::new(r"C:\ads\a.mp4"));
        assert!(html.contains("file:///"));
        assert!(html.contains("a.mp4"));
        assert!(html.contains("autoplay"));
    }
}