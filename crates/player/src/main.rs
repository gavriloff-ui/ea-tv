//! EA-TV player — плеер для ТВ: fullscreen-киоск, очередь mp4, запрет сна, автозапуск,
//! сон по расписанию.
//!
//! Использование:
//!   ea-tv-player.exe                                — сервер и очередь из config.json
//!   ea-tv-player.exe [путь_к_mp4]                   — локальный режим (или серверный, см. config.json)
//!   ea-tv-player.exe --server http://ip:8080        — синхронизация с сервером
//!   ea-tv-player.exe --autostart                     — зарегистрировать автозапуск
//!   ea-tv-player.exe --no-autostart                 — убрать автозапуск (задачи планировщика)
//!   ea-tv-player.exe --watchdog                     — внутренний: проверка watchdog'а (задача EA-TV-Watchdog)
//!   ea-tv-player.exe --restart                      — внутренний: плановый перезапуск (задача EA-TV-Daily-Restart)
//!
//! config.json рядом с exe: {"server": "http://...", "video": "C:\\ads\\ad.mp4"}
//! device_id генерируется при первом запуске и дописывается в config.json.
//!
//! Сон: команда с сервера или расписание (отбой) — уход в S3; пробуждение —
//! RTC-таймер (задача «EA-TV-Wake» в планировщике Windows) или кнопка питания.
//! Второй экземпляр плеера не запускается (именованный мьютекс) — это защита
//! от дублирования при пробуждении по задаче планировщика.
//!
//! Watchdog (этап 14): плеер пишет метку жизни `cache/alive` раз в 10 секунд;
//! задача «EA-TV-Watchdog» (при входе + каждую минуту) поднимает плеер, если
//! он умер, или убивает и перезапускает зависший; «EA-TV-Daily-Restart»
//! ежедневно в 04:00 планово перезапускает плеер. Автозапуск — задачами
//! планировщика, Run-ключ HKCU отменён (старые установки мигрируют сами).
//!
//! Выход из киоска: Alt+F4 или Esc.

// Релизная сборка — GUI-подсистема: иначе при каждом запуске (в том числе
// watchdog'ом раз в минуту) на ТВ мелькает консольное окно. В отладочной
// сборке консоль остаётся для удобства разработки.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId, WindowLevel};
use wry::WebViewBuilderExtWindows;

use shared::PlayerCommand;

mod screenshot;
mod sync;
mod watchdog;

/// События потока синхронизации в цикл окон.
#[derive(Debug, Clone)]
pub enum SyncEvent {
    /// Готовая очередь роликов (из плейлиста сервера или кэша).
    Queue(Vec<PathBuf>),
    /// Локальный ролик из config.json (локальный режим).
    LocalVideo(PathBuf),
    /// Команда с сервера (пульт): id для ack + сама команда.
    Command(i64, PlayerCommand),
    /// Громкость с сервера, 0..=100.
    Volume(u8),
    /// Расписание сказало «пора спать» — уйти в S3.
    Sleep,
}

struct App {
    /// Конфигурация (нужна потоку синхронизации и для ack/скриншотов).
    cfg: sync::Config,
    /// Прокси потока синхронизации в цикл окон.
    proxy: EventLoopProxy<SyncEvent>,
    window: Option<Window>,
    webview: Option<wry::WebView>,
    /// Окно для BitBlt-скриншота (Win32 HWND как isize — Send-safe).
    hwnd: Option<isize>,
}

impl ApplicationHandler<SyncEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = Window::default_attributes()
            .with_title("EA-TV")
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(false);
        let window = event_loop.create_window(attrs).expect("окно не создано");
        window.set_fullscreen(Some(Fullscreen::Borderless(None)));

        // HTML пишем на диск и открываем по file:// — с data:-origin Chromium
        // запрещает <video src="file://..."> («Not allowed to load local resource»).
        let html_path = std::env::temp_dir().join("ea-tv-player.html");
        let cfg = &self.cfg;
        let initial = match (&cfg.server, &cfg.video) {
            // Сервер не задан — сразу показываем локальный ролик, если есть.
            (None, Some(video)) if video.is_file() => Some(video.clone()),
            _ => None,
        };
        std::fs::write(&html_path, player_html(initial.as_deref())).expect("не удалось записать HTML");

        let webview = wry::WebViewBuilder::new()
            .with_autoplay(true)
            // Свой аргументы замещают дефолтные у wry — перечисляем их все.
            .with_additional_browser_args(concat!(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection ",
                "--autoplay-policy=no-user-gesture-required ",
                "--allow-file-access-from-files"
            ))
            .with_url(&file_url(&html_path))
            .build(&window)
            .expect("WebView2 не запустился (нужен Microsoft Edge WebView2 Runtime)");

        window.set_visible(true);
        window.focus_window();

        // Поток синхронизации шлёт очереди сюда же, в цикл окон.
        sync::spawn(self.proxy.clone(), self.cfg.clone());

        // HWND окна — для GDI-скриншота (BitBlt работает из любого потока).
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = window.window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                self.hwnd = Some(w.hwnd.get());
            }
        }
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

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: SyncEvent) {
        match event {
            SyncEvent::Queue(paths) => {
                if paths.is_empty() {
                    // Пустая очередь — не трогаем то, что уже играет.
                    return;
                }
                let urls: Vec<String> = paths.iter().map(|p| file_url(p)).collect();
                let js = format!("setQueue({})", serde_json::to_string(&urls).unwrap_or_default());
                self.eval_js(&js);
            }
            SyncEvent::LocalVideo(video) => {
                let urls = vec![file_url(&video)];
                let js = format!("setQueue({})", serde_json::to_string(&urls).unwrap_or_default());
                self.eval_js(&js);
            }
            SyncEvent::Volume(vol) => {
                self.eval_js(&format!("setVolume({vol})"));
            }
            SyncEvent::Sleep => {
                // Расписание: уход в сон из потока синхронизации. Уводим
                // SetSuspendState в поток — он «зависнет» до пробуждения.
                tracing::info!("расписание: ухожу в сон");
                std::thread::Builder::new()
                    .name("sleep".into())
                    .spawn(|| sync::go_to_sleep())
                    .ok();
            }
            SyncEvent::Command(id, cmd) => {
                // JS-команды выполняем сразу (webview — не Send), ack и
                // скриншот уводим в поток, чтобы не блокировать цикл окон.
                let js = match &cmd {
                    PlayerCommand::Play | PlayerCommand::Resume => Some("if (v.paused) v.play();".to_string()),
                    PlayerCommand::Pause => Some("v.pause();".to_string()),
                    PlayerCommand::Next => Some("qi = (qi + 1) % Math.max(queue.length, 1); playCurrent();".to_string()),
                    PlayerCommand::Volume { value } => Some(format!("setVolume({value})")),
                    PlayerCommand::Reload => Some("location.reload();".to_string()),
                    PlayerCommand::Screenshot => None,
                    PlayerCommand::Sleep => None,
                };
                if let Some(js) = js {
                    self.eval_js(&js);
                }
                let (server, device_id, hwnd_raw) = (
                    self.cfg.server.clone(),
                    self.cfg.device_id.clone().unwrap_or_default(),
                    self.hwnd,
                );
                std::thread::Builder::new()
                    .name("command".into())
                    .spawn(move || {
                        let result: anyhow::Result<()> = match (&server, &cmd) {
                            (Some(server), PlayerCommand::Screenshot) => match hwnd_raw {
                                Some(h) => sync::screenshot_and_upload(server, &device_id, h),
                                None => Err(anyhow::anyhow!("нет hwnd")),
                            },
                            _ => Ok(()),
                        };
                        let ok = result.is_ok();
                        if let Some(server) = &server {
                            sync::ack(
                                server,
                                &device_id,
                                id,
                                ok,
                                result.err().map(|e| e.to_string()),
                            );
                        }
                        // Сон — после ack: до отправки результата ПК ещё «жив».
                        if ok && matches!(cmd, PlayerCommand::Sleep) {
                            sync::go_to_sleep();
                        }
                    })
                    .ok();
            }
        }
    }
}

impl App {
    fn eval_js(&self, js: &str) {
        if let Some(wv) = &self.webview {
            if let Err(e) = wv.evaluate_script(js) {
                tracing::error!("не удалось выполнить JS: {e}");
            }
        }
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        Some("--autostart") => {
            match watchdog::install()? {
                watchdog::Autostart::Tasks => println!(
                    "Автозапуск включён: задачи {} и {} в планировщике Windows (legacy Run-ключ удалён)",
                    watchdog::WATCHDOG_TASK,
                    watchdog::DAILY_RESTART_TASK
                ),
                watchdog::Autostart::RunKey(reason) => println!(
                    "ВНИМАНИЕ: не удалось зарегистрировать задачи планировщика: {reason}. \
                     Включён запасной автозапуск (Run-ключ HKCU): плеер будет запускаться \
                     при входе в Windows; watchdog и суточный перезапуск неактивны. \
                     Регистрация задач повторится автоматически при следующем запуске плеера."
                ),
            }
            return Ok(());
        }
        Some("--no-autostart") => {
            watchdog::uninstall()?;
            println!(
                "Автозапуск удалён: задачи {} и {} сняты",
                watchdog::WATCHDOG_TASK,
                watchdog::DAILY_RESTART_TASK
            );
            return Ok(());
        }
        // Внутренние режимы — вызываются задачами планировщика, см. watchdog.
        Some("--watchdog") => return watchdog::tick(),
        Some("--restart") => return watchdog::restart(),
        _ => {}
    }

    let mut cfg = sync::load_config();

    // Единственный экземпляр: задача планировщика «EA-TV-Wake» при пробуждении
    // запускает exe заново — второй экземпляр сразу выходит, чтобы не было
    // двух окон и двух опросов сервера от одного устройства.
    #[cfg(windows)]
    let _player_mutex = {
        use windows::core::w;
        use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
        use windows::Win32::System::Threading::CreateMutexW;
        // После самообновления новый процесс стартует, пока старый ещё
        // выходит и держит мьютекс — ждём освобождения до ~10 секунд.
        let mut attempts = 0u32;
        loop {
            let mutex = unsafe { CreateMutexW(None, false, w!("Local\\EA-TV-Player-SingleInstance")) }?;
            if unsafe { windows::Win32::Foundation::GetLastError() } != ERROR_ALREADY_EXISTS {
                // Дескриптор держим до конца процесса (ОС закроет его при выходе).
                break mutex;
            }
            attempts += 1;
            if attempts >= 20 {
                println!("Экземпляр плеера уже запущен — выходим.");
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    };

    // Метка жизни (этап 14): первая отметка сразу, далее раз в 10 секунд из
    // отдельного потока — по ней watchdog распознаёт зависший плеер.
    sync::touch_alive();
    sync::spawn_alive_heartbeat();

    // Уборка после обновления: exe старой версии (.old.exe) больше не нужен —
    // но только если обновление уже подтверждено (этап 11: свежая метка
    // попытки означает, что бэкап ещё служит страховкой отката).
    sync::cleanup_old_exe();

    // Логи: <каталог exe>/logs/player.log.YYYY-MM-DD + консоль.
    if let Ok(dir) = exe_dir() {
        shared::logging::init("player", &dir);
    }
    // Миграция с legacy-автозапуска (Run-ключ) на задачи watchdog (этап 14):
    // действует только если legacy-ключ ещё есть — однократно для установок
    // до этапа 14.
    watchdog::migrate_legacy();
    // Аргументы переопределяют config.json; если что-то задано — сохраняем,
    // чтобы автозапуск после перезагрузки работал без аргументов.
    let mut changed = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--server" => {
                if let Some(url) = args.get(i + 1) {
                    if cfg.server.as_deref() != Some(url.as_str()) {
                        cfg.server = Some(url.clone());
                        changed = true;
                    }
                }
                i += 1; // значение уже разобрано
            }
            a if !a.starts_with("--") => {
                let path = PathBuf::from(a);
                if cfg.video.as_deref() != Some(path.as_path()) {
                    cfg.video = Some(path);
                    changed = true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if changed {
        sync::save_config(&cfg);
    }
    if let Some(server) = &cfg.server {
        tracing::info!("сервер {server}, устройство {}", cfg.device_id.as_deref().unwrap_or("?"));
    } else if let Some(video) = &cfg.video {
        tracing::info!("локальный режим, играю {}", video.display());
    }

    // Запрет сна и гашения экрана, пока процесс жив.
    unsafe {
        windows::Win32::System::Power::SetThreadExecutionState(
            windows::Win32::System::Power::ES_CONTINUOUS
                | windows::Win32::System::Power::ES_DISPLAY_REQUIRED
                | windows::Win32::System::Power::ES_SYSTEM_REQUIRED,
        );
    }

    let event_loop = EventLoop::<SyncEvent>::with_user_event().build()?;
    let mut app = App {
        cfg,
        proxy: event_loop.create_proxy(),
        window: None,
        webview: None,
        hwnd: None,
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

/// canonicalize() на Windows добавляет префикс `\\?\` (и `\\?\UNC\` для сетевых
/// путей) — в file:// URL такой путь не кодируется корректно, поэтому убираем его.
#[allow(dead_code)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy().to_string();
    let Some(rest) = s
        .strip_prefix(r"\\?\UNC\")
        .map(|r| format!(r"\\{r}"))
        .or_else(|| s.strip_prefix(r"\\?\").map(str::to_string))
    else {
        return path;
    };
    PathBuf::from(rest)
}

pub(crate) fn exe_dir() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?.parent().unwrap().to_path_buf())
}

/// HTML-страница плеера: чёрный фон, очередь видео на весь экран, автолистание.
/// При ошибке показывает текст на экране — это видно при установке на ТВ.
fn player_html(initial: Option<&Path>) -> String {
    let initial_src = initial.map(file_url).unwrap_or_default();
    format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body {{ margin: 0; height: 100%; background: #000; overflow: hidden; }}
  video {{ width: 100%; height: 100%; object-fit: contain; background: #000; }}
  #err {{
    display: none; position: fixed; left: 24px; bottom: 24px; right: 24px;
    color: #f66; font: 20px/1.4 Consolas, monospace; white-space: pre-wrap;
    background: rgba(0,0,0,.7); padding: 12px;
  }}
</style>
</head>
<body>
<video id="v" src="{initial_src}" autoplay playsinline preload="auto"></video>
<div id="err"></div>
<script>
  const v = document.getElementById('v');
  const err = document.getElementById('err');
  const MEDIA_ERRORS = {{
    1: 'загрузка прервана', 2: 'сетевая ошибка (MEDIA_ERR_NETWORK)',
    3: 'декодирование не удалось (MEDIA_ERR_DECODE)',
    4: 'источник недоступен (MEDIA_ERR_SRC_NOT_SUPPORTED)',
  }};
  function show(t) {{ err.style.display = 'block'; err.textContent = 'EA-TV: ' + t; }}
  function hide() {{ err.style.display = 'none'; }}

  let queue = [];
  let qi = 0;

  // Вызывается из Rust (evaluate_script) при обновлении очереди.
  function setQueue(urls) {{
    if (!urls || !urls.length) return;
    if (urls.length === queue.length && urls.every((u, i) => u === queue[i])) return;
    queue = urls;
    qi = 0;
    playCurrent();
  }}

  function playCurrent() {{
    if (!queue.length) {{ show('нет контента'); return; }}
    hide();
    v.src = queue[qi % queue.length];
    v.load();
    v.play().catch(e => {{ v.muted = true; v.play().catch(e2 => show('play() отклонён: ' + e2)); }});
  }}

  // Конец ролика — следующий в очереди (по кругу).
  v.addEventListener('ended', () => {{ qi = (qi + 1) % Math.max(queue.length, 1); playCurrent(); }});

  // Пульт с сервера: вызывается из Rust (evaluate_script).
  function setVolume(x) {{ v.volume = Math.min(1, Math.max(0, x / 100)); }}

  v.addEventListener('error', () => {{
    const m = v.error;
    show((m && MEDIA_ERRORS[m.code]) || 'ошибка видео');
    // Файл мог исчезнуть — пробуем снова через 3 секунды.
    setTimeout(() => {{ if (queue.length) playCurrent(); }}, 3000);
  }});
  v.addEventListener('playing', hide);
</script>
</body>
</html>"#,
        initial_src = initial_src
    )
}

/// file:// URL с процентным кодированием (пути могут содержать пробелы и кириллицу).
fn file_url(path: &Path) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::from("file:///");
    for &b in path.to_string_lossy().as_bytes() {
        if b == b'\\' {
            // Разделители диска приводим к прямым слэшем.
            out.push('/');
        } else if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'~' | b'/' | b':' | b'!' | b'$' | b'&'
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
        assert!(url.starts_with("file:///C:/"), "получен: {url}");
        assert!(!url.contains('\\'));
        assert!(!url.contains(' '));
        assert!(url.contains('%'));
        assert!(url.ends_with(".mp4"));
    }

    #[test]
    fn strip_verbatim_prefix_removes_windows_prefixes() {
        let p = strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Temp\a.mp4"));
        assert_eq!(p, PathBuf::from(r"C:\Temp\a.mp4"));
        let p = strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\a.mp4"));
        assert_eq!(p, PathBuf::from(r"\\server\share\a.mp4"));
        let p = strip_verbatim_prefix(PathBuf::from(r"C:\normal\path.mp4"));
        assert_eq!(p, PathBuf::from(r"C:\normal\path.mp4"));
    }

    #[test]
    fn player_html_contains_queue_logic() {
        let html = player_html(Some(Path::new(r"C:\ads\a.mp4")));
        assert!(html.contains("file:///"));
        assert!(html.contains("a.mp4"));
        assert!(html.contains("setQueue"));
        assert!(html.contains("autoplay"));
    }
}