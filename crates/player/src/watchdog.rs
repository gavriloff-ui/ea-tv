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

/// Зарегистрировать задачи watchdog'а в планировщике Windows и удалить
/// legacy Run-ключ (если ещё есть). Вызывается из `--autostart` и из
/// `migrate_legacy`.
pub fn install() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        let exe_str = exe.to_string_lossy().to_string();
        run_powershell(&register_tasks_script(&exe_str))
            .map_err(|e| anyhow::anyhow!("не удалось зарегистрировать задачи планировщика: {e}"))?;
        // Legacy Run-ключ больше не нужен: удаляем (best effort — отсутствие
        // ключа не ошибка).
        remove_legacy_run_key();
        return Ok(());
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
/// однократно для установок до этапа 14. При сбое регистрации задач ключ
/// остаётся — старый механизм автозапуска продолжает работать.
pub fn migrate_legacy() {
    #[cfg(windows)]
    {
        if !legacy_run_key_exists() {
            return;
        }
        match install() {
            Ok(()) => tracing::info!(
                "миграция автозапуска: задачи {WATCHDOG_TASK} и {DAILY_RESTART_TASK} зарегистрированы, Run-ключ удалён"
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

/// Экранировать путь для одинарной кавычки PowerShell (' → '').
fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
}

/// Скрипт регистрации обеих задач (одна строка через `;` — как у задачи сна).
/// Watchdog: триггеры «при входе» + «каждую минуту» (повтор от времени
/// регистрации, 3650 дней — фактически бессрочно; после перезагрузки расписание
/// повторов продолжается). Daily: ежедневно в 04:00; StartWhenAvailable —
/// пропущенный запуск (ПК был выключен/спал) выполнится при первой возможности.
fn register_tasks_script(exe: &str) -> String {
    let e = escape_ps_single(exe);
    format!(
        "$ErrorActionPreference = 'Stop'; \
$exe = '{e}'; \
$dir = Split-Path -Parent $exe; \
$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -MultipleInstances IgnoreNew; \
$wa = New-ScheduledTaskAction -Execute $exe -Argument '--watchdog' -WorkingDirectory $dir; \
$wt1 = New-ScheduledTaskTrigger -AtLogOn; \
$wt2 = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 1) -RepetitionDuration (New-TimeSpan -Days 3650); \
Register-ScheduledTask -TaskName '{wd}' -Action $wa -Trigger $wt1,$wt2 -Settings $s -Force -Description 'EA-TV: watchdog плеера, проверка каждую минуту' | Out-Null; \
$ra = New-ScheduledTaskAction -Execute $exe -Argument '--restart' -WorkingDirectory $dir; \
$rt = New-ScheduledTaskTrigger -Daily -At '{at}'; \
Register-ScheduledTask -TaskName '{rd}' -Action $ra -Trigger $rt -Settings $s -Force -Description 'EA-TV: суточный плановый перезапуск плеера' | Out-Null",
        wd = WATCHDOG_TASK,
        rd = DAILY_RESTART_TASK,
        at = DAILY_RESTART_AT,
    )
}

/// Скрипт снятия обеих задач (отсутствующая задача — не ошибка).
fn unregister_tasks_script() -> String {
    format!(
        "Unregister-ScheduledTask -TaskName '{wd}' -Confirm:$false -ErrorAction SilentlyContinue; \
Unregister-ScheduledTask -TaskName '{rd}' -Confirm:$false -ErrorAction SilentlyContinue",
        wd = WATCHDOG_TASK,
        rd = DAILY_RESTART_TASK,
    )
}

/// Выполнить PowerShell-скрипт регистрации/снятия задач (без окна).
#[cfg(windows)]
fn run_powershell(script: &str) -> anyhow::Result<()> {
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status()?;
    anyhow::ensure!(
        status.success(),
        "скрипт планировщика завершился с ошибкой (код {:?})",
        status.code()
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
    fn unregister_script_removes_both_tasks() {
        let s = unregister_tasks_script();
        assert!(s.contains("EA-TV-Watchdog"));
        assert!(s.contains("EA-TV-Daily-Restart"));
        assert_eq!(s.matches("Unregister-ScheduledTask").count(), 2);
    }
}
