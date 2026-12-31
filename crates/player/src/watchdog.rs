//! Watchdog и автоперезапуск плеера (этап 14).
//!
//! Плеер пишет метку жизни `cache/alive` (unix-секунды, раз в 10 секунд из
//! отдельного потока — см. `sync::spawn_alive_heartbeat`). За ней следят две
//! задачи планировщика Windows:
//!
//! * `EA-TV-Watchdog` — триггер по входу пользователя + повтор каждые 1 минуту:
//!   запускает режим `--watchdog`: процесса плеера нет — запускаем; процесс
//!   есть, но метка жизни протухла (> [STALE_AFTER_SECS]) или отсутствует —
//!   плеер завис, убиваем и запускаем заново;
//! * `EA-TV-Daily-Restart` — ежедневно в 04:00 (StartWhenAvailable): режим
//!   `--restart` — плановый перезапуск плеера (профилактика утечек в долгих
//!   WebView2-сессиях).
//!
//! Автозапуск регистрируется `--autostart` (эти задачи + удаление legacy
//! Run-ключа HKCU). При старте плеера `migrate_legacy`: если legacy Run-ключ
//! ещё есть (установка до этапа 14) — мигрируем на задачи.
//!
//! Задачи регистрируются от текущего пользователя: явный principal
//! (Interactive — «только при входе пользователя») и logon-триггер,
//! ограниченный текущим пользователем. Неограниченный logon-триггер —
//! «вход любого пользователя» — непривилегированный пользователь
//! зарегистрировать не может (Access is denied; инцидент 2026-12-31 на
//! TV65_01_VNVGRD). Если регистрация задач всё же не удалась
//! (ограничивающая политика, задачу создал другой пользователь) —
//! запасной вариант: Run-ключ HKCU (плеер запускается при входе, без
//! watchdog); `migrate_legacy` повторит попытку при следующем запуске.
//!
//! Процессы плеера ищутся по имени образа (`tasklist`), убиваются через
//! `taskkill` с фильтром «PID не наш» — сам watchdog/restart-процесс имеет то
//! же имя образа, поэтому исключается по своему PID.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Имя образа процесса плеера (для tasklist/taskkill).
const PLAYER_IMAGE: &str = "ea-tv-player.exe";

/// Метка жизни старше этого считается протухшей (плеер завис).
pub const STALE_AFTER_SECS: u64 = 120;

/// Время суточного планового перезапуска (задача планировщика, «HH:MM»).
const DAILY_RESTART_AT: &str = "04:00";

/// Имена задач планировщика Windows.
pub const WATCHDOG_TASK: &str = "EA-TV-Watchdog";
pub const DAILY_RESTART_TASK: &str = "EA-TV-Daily-Restart";

/// Legacy-автозапуск: Run-ключ HKCU (этап 14 отменён, заменяется задачами).
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "EA-TV";

/// Решение watchdog'а по двум сигналам: есть ли процесс плеера и возраст
/// метки жизни. Чистая логика — покрыта юнит-тестами.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogAction {
    /// Плеер работает, метка свежая — не делаем ничего.
    Nothing,
    /// Процесса нет — запускаем плеер.
    Start,
    /// Процесс есть, но метка протухла или отсутствует — убиваем и запускаем.
    Restart,
}

pub fn decide(has_process: bool, alive_age_secs: Option<u64>, stale_after: u64) -> WatchdogAction {
    if !has_process {
        return WatchdogAction::Start;
    }
    match alive_age_secs {
        Some(age) if age <= stale_after => WatchdogAction::Nothing,
        // Протухшая метка или её отсутствие: плеер не пишет метку = завис/сломан.
        _ => WatchdogAction::Restart,
    }
}

// ---------- Режимы командной строки ----------

/// `--watchdog`: одна проверка watchdog'а. Запускается задачей EA-TV-Watchdog
/// раз в минуту (и при входе пользователя). Если плеер здоров — ничего не
/// делает; иначе запускает или перезапускает (см. `decide`).
pub fn tick() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        init_logging();
        let running = player_running();
        let age = crate::sync::alive_age_secs();
        match decide(running, age, STALE_AFTER_SECS) {
            WatchdogAction::Nothing => {}
            WatchdogAction::Start => {
                tracing::info!("watchdog: плеер не работает — запускаю");
                start_player()?;
            }
            WatchdogAction::Restart => {
                match age {
                    Some(a) => tracing::info!(
                        "watchdog: метка жизни протухла ({a} c > {STALE_AFTER_SECS} c) — плеер завис, убиваю и перезапускаю"
                    ),
                    None => tracing::info!("watchdog: метка жизни отсутствует — плеер завис, убиваю и перезапускаю"),
                }
                kill_players();
                // Дать ОС время освободить дескрипторы (включая мьютекс
                // единственного экземпляра) перед запуском нового процесса.
                std::thread::sleep(Duration::from_secs(2));
                start_player()?;
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("watchdog работает только на Windows")
    }
}

/// `--restart`: плановый перезапуск плеера (задача EA-TV-Daily-Restart,
/// ежедневно в 04:00). Убивает все экземпляры плеера (кроме этого процесса)
/// и запускает новый. Если запуск не удался — плеер поднимет watchdog
/// в течение минуты.
pub fn restart() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        init_logging();
        if player_running() {
            tracing::info!("плановый перезапуск: останавливаю плеер");
            kill_players();
            std::thread::sleep(Duration::from_secs(2));
        }
        start_player()?;
        tracing::info!("плановый перезапуск: плеер запущен");
        Ok(())
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("плановый перезапуск работает только на Windows")
    }
}

// ---------- Регистрация/снятие задач автозапуска ----------

/// Как фактически включён автозапуск.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Autostart {
    /// Штатный режим: задачи `EA-TV-Watchdog` и `EA-TV-Daily-Restart`.
    Tasks,
    /// Запасной режим: Run-ключ HKCU — плеер запускается при входе в Windows,
    /// но watchdog и суточный перезапуск неактивны. Аргумент — причина, по
    /// которой регистрация задач не удалась (для сообщения пользователю).
    RunKey(String),
}

/// Зарегистрировать задачи watchdog'а в планировщике Windows и удалить
/// legacy Run-ключ (если ещё есть). Вызывается из `--autostart` и из
/// `migrate_legacy`.
///
/// Если регистрация задач не удалась (Access is denied: ограничивающая
/// политика или задачу создал другой пользователь) — запасной вариант:
/// Run-ключ HKCU (плеер запускается при входе, без watchdog). При следующем
/// запуске плеера `migrate_legacy` повторит регистрацию задач — если она
/// удалась, Run-ключ удалится автоматически.
pub fn install() -> anyhow::Result<Autostart> {
    #[cfg(windows)]
    {
        // Логирование: диагностика и предупреждение о запасном режиме уходят
        // в лог-файл (init идемпотентна — повторный set_global_default игнор.).
        init_logging();
        let exe = std::env::current_exe()?;
        let exe_str = exe.to_string_lossy().to_string();
        match run_powershell(&register_tasks_script(&exe_str)) {
            Ok(()) => {
                // Legacy Run-ключ больше не нужен: удаляем (best effort —
                // отсутствие ключа не ошибка).
                remove_legacy_run_key();
                return Ok(Autostart::Tasks);
            }
            Err(task_err) => {
                log_register_diagnostics();
                if let Err(run_err) = set_legacy_run_key(&exe_str) {
                    anyhow::bail!(
                        "не удалось зарегистрировать задачи планировщика: {task_err}; \
                         запасной Run-ключ также не записан: {run_err}"
                    );
                }
                tracing::warn!(
                    "не удалось зарегистрировать задачи планировщика: {task_err} — \
                     включён запасной автозапуск (Run-ключ HKCU): плеер запускается \
                     при входе в Windows, watchdog и суточный перезапуск неактивны"
                );
                return Ok(Autostart::RunKey(task_err.to_string()));
            }
        }
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("автозапуск поддерживается только на Windows")
    }
}

/// Снять задачи watchdog'а и legacy Run-ключ. Вызывается из `--no-autostart`.
pub fn uninstall() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        let res = run_powershell(&unregister_tasks_script());
        remove_legacy_run_key();
        res
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("автозапуск поддерживается только на Windows")
    }
}

/// Миграция с legacy-автозапуска (Run-ключ HKCU) на задачи планировщика.
/// Вызывается при старте плеера: действует только если legacy-ключ ещё есть —
/// однократно для установок до этапа 14 (и повторяется, если регистрация
/// задач раньше не удалась). При сбое регистрации задач ключ остаётся —
/// старый механизм автозапуска продолжает работать.
pub fn migrate_legacy() {
    #[cfg(windows)]
    {
        if !legacy_run_key_exists() {
            return;
        }
        match install() {
            Ok(Autostart::Tasks) => tracing::info!(
                "миграция автозапуска: задачи {WATCHDOG_TASK} и {DAILY_RESTART_TASK} зарегистрированы, Run-ключ удалён"
            ),
            Ok(Autostart::RunKey(reason)) => tracing::warn!(
                "миграция автозапуска не удалась ({reason}) — Run-ключ остаётся в силе"
            ),
            Err(e) => tracing::warn!("миграция автозапуска не удалась: {e} — Run-ключ остаётся в силе"),
        }
    }
    #[cfg(not(windows))]
    {
    }
}

// ---------- Вспомогательные функции ----------

/// Логгер плеера для режимов watchdog/restart: действия пишутся в тот же файл,
/// что и логи плеера. Тики без действий (Nothing) ничего не пишут.
#[cfg(windows)]
fn init_logging() {
    if let Ok(dir) = crate::exe_dir() {
        shared::logging::init("player", &dir);
    }
}

/// Есть ли работающий процесс плеера (любой, кроме этого — сам watchdog /
/// restart-процесс имеет то же имя образа). Вывод tasklist'а проверяется на
/// наличие имени образа: строка «нет задач» локализована и имени не содержит.
#[cfg(windows)]
fn player_running() -> bool {
    let name_filter = format!("IMAGENAME eq {PLAYER_IMAGE}");
    let pid_filter = format!("PID ne {}", std::process::id());
    let Ok(out) = Command::new("tasklist.exe")
        .args(["/NH", "/FI", &name_filter, "/FI", &pid_filter])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
    else {
        // tasklist не запустился — считаем, что плеера нет: мьютекс
        // единственного экземпляра защитит от случайного дубля.
        return false;
    };
    String::from_utf8_lossy(&out.stdout)
        .to_lowercase()
        .contains(PLAYER_IMAGE)
}

/// Убить все процессы плеера, кроме этого (фильтр «PID не наш»).
#[cfg(windows)]
fn kill_players() {
    let pid_filter = format!("PID ne {}", std::process::id());
    let _ = Command::new("taskkill.exe")
        .args(["/F", "/IM", PLAYER_IMAGE, "/FI", &pid_filter])
        .creation_flags(0x0800_0000)
        .status();
}

/// Запустить плеер: голый exe (config.json с сервером/видео лежит рядом).
#[cfg(windows)]
fn start_player() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let mut cmd = Command::new(&exe);
    cmd.current_dir(&dir);
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.spawn()?;
    Ok(())
}

/// Legacy Run-ключ на месте? `reg query` успешен только если значение есть.
#[cfg(windows)]
fn legacy_run_key_exists() -> bool {
    Command::new("reg")
        .args(["query", RUN_KEY, "/v", RUN_VALUE])
        .creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Удалить legacy Run-ключ. Значение может уже отсутствовать (код 1) — это
/// не ошибка; прочие сбои только логируются (best effort).
#[cfg(windows)]
fn remove_legacy_run_key() {
    let status = Command::new("reg")
        .args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
        .creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() || s.code() == Some(1) => {}
        Ok(s) => tracing::warn!("не удалось удалить legacy Run-ключ (код {:?})", s.code()),
        Err(e) => tracing::warn!("не удалось запустить reg delete: {e}"),
    }
}

/// Запасной автозапуск: записать путь к exe (в кавычках) в Run-ключ HKCU —
/// плеер будет запускаться при входе в Windows. Пишем напрямую через API, а
/// не `reg add`: reg.exe нестандартно разбирает кавычки в пути (урок v0.8.0).
/// config.json плеер читает рядом с exe — аргументы не нужны.
#[cfg(windows)]
fn set_legacy_run_key(exe: &str) -> anyhow::Result<()> {
    use windows::core::w;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegSetKeyValueW};
    let command = format!("\"{exe}\"");
    // REG_SZ: UTF-16 с завершающим нулём. Подключ в литералах: макрос w!
    // принимает только строковые литералы.
    let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let rc = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            w!("EA-TV"),
            1, // REG_SZ
            Some(wide.as_ptr().cast()),
            (wide.len() * std::mem::size_of::<u16>()) as u32,
        )
    };
    anyhow::ensure!(rc.is_ok(), "не удалось записать Run-ключ (код 0x{:X})", rc.0);
    Ok(())
}

/// Диагностика сбоя регистрации задач (вызывается только на пути сбоя):
/// текущий пользователь, администратор ли он, и существует ли уже задача.
/// Задача, созданная другим пользователем (например, админом), не
/// перезаписывается `-Force` — «Access is denied»; эти факты указывают
/// причину. Пустой вывод команд не критичен — best effort.
#[cfg(windows)]
fn log_register_diagnostics() {
    fn probe(args: &[&str]) -> String {
        let Ok(out) = Command::new(args[0])
            .args(&args[1..])
            .creation_flags(0x0800_0000)
            .output()
        else {
            return "<команда не запустилась>".to_string();
        };
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    let user = probe(&["whoami"]);
    let admin = probe(&[
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
    ]);
    let task_exists = Command::new("schtasks.exe")
        .args(["/Query", "/TN", WATCHDOG_TASK])
        .creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    tracing::warn!(
        "диагностика регистрации задач: пользователь={user}, администратор={admin}, \
         задача {WATCHDOG_TASK} уже существует={task_exists}"
    );
}

/// Экранировать путь для одинарной кавычки PowerShell (' → '').
pub(crate) fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
}

/// Скрипт регистрации обеих задач (одна строка через `;` — как у задачи сна).
/// Watchdog: триггеры «при входе» + «каждую минуту» (повтор от времени
/// регистрации, 3650 дней — фактически бессрочно; после перезагрузки расписание
/// повторов продолжается). Daily: ежедневно в 04:00; StartWhenAvailable —
/// пропущенный запуск (ПК был выключен/спал) выполнится при первой возможности.
///
/// Обе задачи — для текущего пользователя: явный principal (Interactive —
/// «запускать только при входе пользователя», без сохранения пароля) и
/// logon-триггер, ограниченный текущим пользователем (`-User $u`).
/// Неограниченный logon-триггер («вход любого пользователя») непривилегированный
/// пользователь зарегистрировать не может — Access is denied (инцидент
/// 2026-12-31, TV65_01_VNVGRD); ограниченный — регистрируется без elevation.
fn register_tasks_script(exe: &str) -> String {
    let e = escape_ps_single(exe);
    format!(
        "$ErrorActionPreference = 'Stop'; \
[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
$exe = '{e}'; \
$dir = Split-Path -Parent $exe; \
$u = [Security.Principal.WindowsIdentity]::GetCurrent().Name; \
$pr = New-ScheduledTaskPrincipal -UserId $u -LogonType Interactive -RunLevel Limited; \
$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -MultipleInstances IgnoreNew; \
$wa = New-ScheduledTaskAction -Execute $exe -Argument '--watchdog' -WorkingDirectory $dir; \
$wt1 = New-ScheduledTaskTrigger -AtLogOn -User $u; \
$wt2 = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 1) -RepetitionDuration (New-TimeSpan -Days 3650); \
Register-ScheduledTask -TaskName '{wd}' -Action $wa -Trigger $wt1,$wt2 -Settings $s -Principal $pr -Force -Description 'EA-TV: watchdog плеера, проверка каждую минуту' | Out-Null; \
$ra = New-ScheduledTaskAction -Execute $exe -Argument '--restart' -WorkingDirectory $dir; \
$rt = New-ScheduledTaskTrigger -Daily -At '{at}'; \
Register-ScheduledTask -TaskName '{rd}' -Action $ra -Trigger $rt -Settings $s -Principal $pr -Force -Description 'EA-TV: суточный плановый перезапуск плеера' | Out-Null",
        wd = WATCHDOG_TASK,
        rd = DAILY_RESTART_TASK,
        at = DAILY_RESTART_AT,
    )
}

/// Скрипт снятия обеих задач (отсутствующая задача — не ошибка).
fn unregister_tasks_script() -> String {
    format!(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
Unregister-ScheduledTask -TaskName '{wd}' -Confirm:$false -ErrorAction SilentlyContinue; \
Unregister-ScheduledTask -TaskName '{rd}' -Confirm:$false -ErrorAction SilentlyContinue",
        wd = WATCHDOG_TASK,
        rd = DAILY_RESTART_TASK,
    )
}

/// Выполнить PowerShell-скрипт регистрации/снятия задач (без окна).
/// Вывод захватываем и включаем в ошибку: текст сбоя Register-ScheduledTask
/// (например, «Access is denied») попадает в лог плеера и в сообщение
/// установщика — без него причина была видна только при перехвате stderr
/// лончером.
#[cfg(windows)]
fn run_powershell(script: &str) -> anyhow::Result<()> {
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "скрипт планировщика завершился с ошибкой (код {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_no_process_starts() {
        assert_eq!(decide(false, None, 120), WatchdogAction::Start);
        assert_eq!(decide(false, Some(0), 120), WatchdogAction::Start);
        assert_eq!(decide(false, Some(9999), 120), WatchdogAction::Start);
    }

    #[test]
    fn decide_fresh_marker_nothing() {
        assert_eq!(decide(true, Some(0), 120), WatchdogAction::Nothing);
        assert_eq!(decide(true, Some(119), 120), WatchdogAction::Nothing);
        // Граница: возраст ровно равен порогу — ещё не протух.
        assert_eq!(decide(true, Some(120), 120), WatchdogAction::Nothing);
    }

    #[test]
    fn decide_stale_marker_restart() {
        assert_eq!(decide(true, Some(121), 120), WatchdogAction::Restart);
        assert_eq!(decide(true, Some(9999), 120), WatchdogAction::Restart);
    }

    #[test]
    fn decide_missing_marker_restart() {
        // Процесс жив, но метку не пишет = завис или сломан.
        assert_eq!(decide(true, None, 120), WatchdogAction::Restart);
    }

    #[test]
    fn escape_ps_single_quotes_doubled() {
        assert_eq!(escape_ps_single(r"C:\pa'th"), r"C:\pa''th");
        assert_eq!(escape_ps_single(r"C:\normal\path"), r"C:\normal\path");
    }

    #[test]
    fn register_script_has_tasks_modes_and_triggers() {
        let s = register_tasks_script(r"C:\apps\ea-tv-player.exe");
        assert!(s.contains("EA-TV-Watchdog"));
        assert!(s.contains("EA-TV-Daily-Restart"));
        assert!(s.contains("--watchdog"));
        assert!(s.contains("--restart"));
        assert!(s.contains("04:00"));
        assert!(s.contains(r"C:\apps\ea-tv-player.exe"));
        assert!(s.contains("-AtLogOn"));
        assert!(s.contains("-RepetitionInterval"));
        assert!(s.contains("-StartWhenAvailable"));
        assert!(s.contains("-MultipleInstances IgnoreNew"));
        // Одиночные кавычки пути экранированы удвоением.
        let s2 = register_tasks_script(r"C:\pa'th\ea-tv-player.exe");
        assert!(s2.contains(r"C:\pa''th\ea-tv-player.exe"));
    }

    #[test]
    fn register_script_scopes_tasks_to_current_user() {
        // Регрессия (инцидент 2026-12-31, TV65_01_VNVGRD): logon-триггер без
        // -User означает «вход любого пользователя», и непривилегированный
        // пользователь не может его зарегистрировать — Access is denied
        // (0x80070005). Триггер должен быть ограничен текущим пользователем,
        // principal — явным (Interactive, без сохранения пароля).
        let s = register_tasks_script(r"C:\apps\ea-tv-player.exe");
        assert!(s.contains("$u = [Security.Principal.WindowsIdentity]::GetCurrent().Name"));
        assert!(s.contains("New-ScheduledTaskTrigger -AtLogOn -User $u"));
        assert!(s.contains("New-ScheduledTaskPrincipal -UserId $u -LogonType Interactive -RunLevel Limited"));
        // Principal передан обеим задачам.
        assert_eq!(s.matches("-Principal $pr").count(), 2);
    }

    #[test]
    fn unregister_script_removes_both_tasks() {
        let s = unregister_tasks_script();
        assert!(s.contains("EA-TV-Watchdog"));
        assert!(s.contains("EA-TV-Daily-Restart"));
        assert_eq!(s.matches("Unregister-ScheduledTask").count(), 2);
    }
}
