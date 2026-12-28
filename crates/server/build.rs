//! Build script: вшивает в бинарник номер сборки — короткий хэш git-коммита
//! (с пометкой `-dirty`, если дерево изменений не закоммичено).

use std::process::Command;

fn main() {
    let hash = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);

    let build = match hash {
        Some(h) => format!("{h}{}", if dirty { "-dirty" } else { "" }),
        None => "no-git".to_string(),
    };
    println!("cargo:rustc-env=EA_BUILD={build}");

    // Пересобирать build.rs при изменении состояния репозитория не нужно —
    // достаточно любого изменения исходников; но отслеживаем HEAD.
    println!("cargo:rerun-if-changed=../.git/HEAD");
}
