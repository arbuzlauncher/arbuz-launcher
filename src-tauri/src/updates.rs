//! Проверка обновлений самого лаунчера по релизам GitHub.
//!
//! Своего сервера у проекта нет: новая версия — это релиз в репозитории,
//! а файл установщика лежит в его assets.

use crate::error::Res;
use crate::state::AppState;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Репозиторий проекта.
const REPO: &str = "arbuzlauncher/arbuz-launcher";
/// Старое имя: если в новом репозитории релизов ещё нет, смотрим здесь.
const REPO_OLD: &str = "arbuz-top/arbuz-launcher";

/// Найденное обновление.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LauncherUpdate {
    /// Версия из тега релиза, без «v».
    pub version: String,
    /// Версия запущенного лаунчера.
    pub current: String,
    /// Страница релиза — если файла установщика нет.
    pub page: String,
    /// Прямая ссылка на установщик (или страница релиза).
    pub download: String,
    /// Что нового (Markdown из описания релиза).
    pub notes: String,
    /// Только если выбран настоящий установщик подходящего формата.
    pub auto_install: bool,
}

/// Текущая версия лаунчера.
pub fn current() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// `true`, если версия `a` новее `b`. Сравниваем числовые части: 1.0.10 > 1.0.9.
fn newer(a: &str, b: &str) -> bool {
    fn nums(s: &str) -> Option<[u64; 3]> {
        let raw = s.trim().trim_start_matches('v').split('+').next()?;
        let mut n = [0; 3];
        let mut count = 0;
        for (i, p) in raw.split('.').enumerate() {
            if i >= n.len() || p.is_empty() || !p.bytes().all(|b|b.is_ascii_digit()) { return None; }
            n[i] = p.parse().ok()?;
            count += 1;
        }
        (count > 0).then_some(n)
    }
    matches!((nums(a), nums(b)), (Some(a),Some(b)) if a>b)
}

/// Насколько файл релиза подходит текущей системе: меньше — лучше, `None` — не наш.
///
/// Имена файлов задаёт CI (.github/workflows/build.yml), но старые релизы
/// (только `*-setup.exe`) тоже должны находиться, поэтому Windows не требует
/// слова «windows» в имени.
fn rank(name: &str, os: &str, arch: &str) -> Option<u8> {
    let n = name.to_lowercase();
    if n.ends_with(".sig") || n.ends_with(".sha256") || n.ends_with(".txt") {
        return None;
    }
    let arm = ["aarch64","arm64"].iter().any(|s|n.contains(s));
    let intel = ["x86_64","amd64","x64","intel"].iter().any(|s|n.contains(s));
    let universal = n.contains("universal");
    if !universal && ((arch == "aarch64" && intel) || (arch != "aarch64" && arm)) {
        return None;
    }
    let arch_rank = if universal || arm || intel { 0 } else { 1 };
    match os {
        "windows" => {
            if n.ends_with(".exe") {
                Some(arch_rank + if n.contains("setup") || n.contains("installer") { 0 } else if n.contains("portable") { 4 } else { 8 })
            } else if n.ends_with(".msi") { Some(12 + arch_rank) } else { None }
        }
        "macos" if n.ends_with(".dmg") => Some(arch_rank),
        "linux" => {
            let base = if n.ends_with(".appimage") { 0 } else if n.ends_with(".deb") { 4 } else if n.ends_with(".rpm") { 8 } else { return None; };
            Some(base + arch_rank)
        }
        _ => None
    }
}

/// Индекс самого подходящего файла релиза.
fn best_asset(names: &[&str], os: &str, arch: &str) -> Option<usize> {
    names
        .iter()
        .enumerate()
        .filter_map(|(i, n)| rank(n, os, arch).map(|r| (r, i)))
        .min()
        .map(|(_, i)| i)
}

fn pick_download(rel: &serde_json::Value) -> Option<(String, String)> {
    let assets = rel.get("assets")?.as_array()?;
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };

    let (names, urls): (Vec<&str>, Vec<&str>) = assets
        .iter()
        .map(|a| {
            (
                a.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                a.get("browser_download_url")
                    .and_then(|x| x.as_str())
                    .unwrap_or(""),
            )
        })
        .unzip();

    let i = names.iter().enumerate().filter(|(i,_)| !urls[*i].is_empty())
        .filter_map(|(i,n)| rank(n,os,arch).map(|r|(r,i))).min()?.1;
    let url = urls.get(i).copied().unwrap_or("");
    if url.is_empty() {
        None
    } else {
        Some((url.to_string(), names[i].to_string()))
    }
}


fn auto_install_asset(name: &str, os: &str, appimage: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    match os {
        "windows" => lower.ends_with(".exe") && ["setup", "installer", "portable"].iter().any(|s|lower.contains(s)),
        "linux" => appimage && lower.ends_with(".appimage"),
        // Replacing a .app is not safe without a validated bundle and rollback.
        _ => false
    }
}

async fn releases(state: &AppState, repo: &str) -> Res<Option<Vec<serde_json::Value>>> {
    let resp = state.http.get(format!("https://api.github.com/repos/{repo}/releases?per_page=30"))
        .header("User-Agent", "arbuz-launcher").header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(15)).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND { return Ok(None); }
    Ok(Some(resp.error_for_status()?.json().await?))
}

fn select_update(arr: &[serde_json::Value], me: &str) -> Option<LauncherUpdate> {
    let mut best: Option<LauncherUpdate> = None;
    for rel in arr {
        if rel["draft"].as_bool() == Some(true) || rel["prerelease"].as_bool() == Some(true) { continue; }
        let version = rel["tag_name"].as_str().unwrap_or("").trim_start_matches('v').trim().to_string();
        if !newer(&version, me) || best.as_ref().is_some_and(|b| !newer(&version, &b.version)) { continue; }
        let page = rel["html_url"].as_str().unwrap_or("").to_string();
        let asset = pick_download(rel);
        let auto_install = asset.as_ref().is_some_and(|(_,name)|auto_install_asset(name,std::env::consts::OS,std::env::var_os("APPIMAGE").is_some()));
        let download = asset.map(|(url,_)|url).unwrap_or_else(||page.clone());
        if download.is_empty() { continue; }
        best = Some(LauncherUpdate { version, current:me.into(), page, download,
            notes:rel["body"].as_str().unwrap_or("").into(), auto_install });
    }
    best
}

/// None means the repository answered successfully with no newer stable release.
/// Network/HTTP errors must reach the UI, not masquerade as "up to date".
pub async fn check(state: &AppState) -> Res<Option<LauncherUpdate>> {
    let me = current();
    let primary = releases(state, REPO).await?;
    if let Some(arr) = &primary {
        if !arr.is_empty() { return Ok(select_update(arr,&me)); }
    }
    let old = releases(state, REPO_OLD).await?;
    if primary.is_none() && old.is_none() { return crate::error::err("Репозиторий обновлений не найден"); }
    Ok(old.and_then(|arr|select_update(&arr,&me)))
}

/// Скачивает обновление в `<data>/updates/<version>/` и отдаёт путь к файлу.
/// Прогресс идёт событием `progress` с id `launcher-update`.
pub async fn download(
    state: &AppState,
    app: &tauri::AppHandle,
    upd: &LauncherUpdate,
) -> Res<PathBuf> {
    if !upd.auto_install { return crate::error::err("Для этого релиза доступна только ручная установка"); }
    crate::http::validate_url(&upd.download)?;
    let name = upd
        .download
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty() && s.len() <= 160)
        .unwrap_or("arbuz-update.exe")
        .to_string();
    let safe_version: String = upd
        .version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(40)
        .collect();
    let dir = crate::paths::updates_dir().join(if safe_version.is_empty() {
        "latest".to_string()
    } else {
        safe_version
    });
    tokio::fs::create_dir_all(&dir).await?;
    let dest = dir.join(name);
    // Размер заранее неизвестен: прогресс будет «дёргаться» по мере чтения.
    let dl = crate::http::Dl {
        url: upd.download.clone(),
        path: dest.clone(),
        sha1: None,
        sha256: None,
        size: 0,
    };
    crate::http::download_all(app, &state.http, "launcher-update", vec![dl], 0.0, 100.0).await?;
    Ok(dest)
}

/// Запускает установку скачанного обновления и завершает лаунчер.
/// На Windows создаётся cmd-скрипт, который ждёт выхода процесса, чтобы
/// заменить запущенный exe или тихо прогнать установщик.
pub fn install_and_restart(app: &tauri::AppHandle, update: &Path) -> Res<()> {
    let update = update.canonicalize()?;
    let root = crate::paths::updates_dir().canonicalize()?;
    if !update.starts_with(&root) || !update.is_file() {
        return crate::error::err("Файл обновления не найден");
    }
    let current = std::env::current_exe()?;
    let dir = crate::paths::updates_dir();
    std::fs::create_dir_all(&dir)?;
    let name = update
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("update.exe")
        .to_ascii_lowercase();

    if !auto_install_asset(&name, std::env::consts::OS, std::env::var_os("APPIMAGE").is_some()) {
        return crate::error::err("Этот формат обновления нужно установить вручную");
    }

    #[cfg(windows)]
    {
        let script = dir.join("apply-update.cmd");
        let is_setup = name.contains("setup") || name.contains("installer");
        let current_s = current.to_string_lossy().replace('%', "%%");
        let update_s = update.to_string_lossy().replace('%', "%%");
        let body = if is_setup {
            format!(
                "@echo off\r\n\
                 chcp 65001 >nul\r\n\
                 timeout /t 2 /nobreak >nul\r\n\
                 :wait\r\n\
                 tasklist /FI \"PID eq {pid}\" 2>nul | find \"{pid}\" >nul\r\n\
                 if not errorlevel 1 (timeout /t 1 /nobreak >nul & goto wait)\r\n\
                 start \"\" /wait \"{update}\" /S\r\n\
                 start \"\" \"{current}\"\r\n\
                 del \"%~f0\"\r\n",
                pid = std::process::id(),
                update = update_s,
                current = current_s,
            )
        } else {
            format!(
                "@echo off\r\n\
                 chcp 65001 >nul\r\n\
                 timeout /t 2 /nobreak >nul\r\n\
                 :wait\r\n\
                 tasklist /FI \"PID eq {pid}\" 2>nul | find \"{pid}\" >nul\r\n\
                 if not errorlevel 1 (timeout /t 1 /nobreak >nul & goto wait)\r\n\
                 copy /Y \"{update}\" \"{current}\" >nul || exit /b 1\r\n\
                 start \"\" \"{current}\"\r\n\
                 del \"%~f0\"\r\n",
                pid = std::process::id(),
                update = update_s,
                current = current_s,
            )
        };
        std::fs::write(&script, body)?;
        let mut cmd = std::process::Command::new("cmd");
        let script_s = script.to_string_lossy().to_string();
        cmd.args(["/C", script_s.as_str()]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.spawn()?;
        app.exit(0);
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
        if let Some(target) = appimage {
            let script = dir.join("apply-update.sh");
            let body = format!(
                "#!/bin/sh\nsleep 2\nwhile kill -0 {pid} 2>/dev/null; do sleep 1; done\ncp -f '{update}' '{target}' || exit 1\nchmod +x '{target}' || exit 1\n'{target}' &\nrm -f \"$0\"\n",
                pid = std::process::id(),
                update = update.to_string_lossy().replace('\'', "'\\''"),
                target = target.to_string_lossy().replace('\'', "'\\''"),
            );
            std::fs::write(&script, body)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755));
            }
            std::process::Command::new("sh").arg(&script).spawn()?;
            app.exit(0);
            return Ok(());
        }
        return crate::error::err(
            "Обновление скачано. Для deb/rpm установите его вручную — лаунчер не может заменить системный пакет.",
        );
    }

    #[cfg(target_os = "macos")]
    {
        return crate::error::err("Откройте образ DMG и установите обновление вручную.");
    }

    #[allow(unreachable_code)]
    {
        let _ = app;
        crate::error::err("Автообновление не поддерживается на этой платформе")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(newer("1.0.1", "1.0.0"));
        assert!(newer("v1.1.0", "1.0.9"));
        assert!(newer("1.0.10", "1.0.9"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("0.9.9", "1.0.0"));
        assert!(!newer("", "1.0.0"));
        assert!(newer("2", "1.9.9"));
    }

    #[test]
    fn picks_asset_for_each_os() {
        let names = [
            "Arbuz-Launcher-1.0.0-windows-x64-setup.exe",
            "Arbuz-Launcher-1.0.0-windows-x64-portable.exe",
            "Arbuz-Launcher-1.0.0-macos-universal.dmg",
            "Arbuz-Launcher-1.0.0-linux-x86_64.AppImage",
            "Arbuz-Launcher-1.0.0-linux-amd64.deb",
            "Arbuz-Launcher-1.0.0-linux-x86_64.rpm",
            "SHA256SUMS.txt",
        ];
        let pick = |os: &str, arch: &str| best_asset(&names, os, arch).map(|i| names[i]);
        assert_eq!(pick("windows", "x86_64"), Some(names[0]));
        assert_eq!(pick("macos", "aarch64"), Some(names[2]));
        assert_eq!(pick("macos", "x86_64"), Some(names[2]));
        assert_eq!(pick("linux", "x86_64"), Some(names[3]));
    }

    #[test]
    fn old_windows_release_still_matches() {
        assert_eq!(best_asset(&["Arbuz-Launcher-1.0.0-setup.exe"], "windows", "x86_64"), Some(0));
        assert_eq!(best_asset(&["Arbuz-Launcher-1.0.0.exe"], "windows", "x86_64"), Some(0));
    }

    #[test]
    fn linux_prefers_own_arch_and_appimage() {
        let names = ["x-linux-aarch64.deb", "x-linux-x86_64.rpm", "x-linux-x86_64.AppImage"];
        assert_eq!(best_asset(&names, "linux", "x86_64"), Some(2));
        let names = ["x-linux-aarch64.deb", "x-linux-x86_64.AppImage"];
        assert_eq!(best_asset(&names, "linux", "aarch64"), Some(0));
    }

    #[test]
    fn other_os_assets_are_not_offered() {
        assert_eq!(best_asset(&["x-windows-setup.exe"], "macos", "aarch64"), None);
        assert_eq!(best_asset(&["x-macos.dmg"], "linux", "x86_64"), None);
    }
    #[test]
    fn rejects_wrong_arch_and_manual_packages() {
        assert_eq!(best_asset(&["x-windows-arm64-setup.exe"], "windows", "x86_64"), None);
        assert_eq!(best_asset(&["x-linux-x86_64.AppImage"], "linux", "aarch64"), None);
        assert!(!auto_install_asset("x.msi", "windows", false));
        assert!(!auto_install_asset("x.deb", "linux", true));
        assert!(!auto_install_asset("x.AppImage", "linux", false));
        assert!(auto_install_asset("x.AppImage", "linux", true));
    }

    #[test]
    fn selects_highest_stable_release_not_first() {
        let arr = serde_json::json!([
            {"tag_name":"v1.0.11","html_url":"https://example.com/11"},
            {"tag_name":"v1.0.13","html_url":"https://example.com/13"},
            {"tag_name":"v1.0.12","html_url":"https://example.com/12"},
            {"tag_name":"v1.0.14","prerelease":true,"html_url":"https://example.com/14"}
        ]);
        let u = select_update(arr.as_array().unwrap(), "1.0.10").unwrap();
        assert_eq!(u.version, "1.0.13");
        assert!(!u.auto_install);
        assert_eq!(u.download,u.page);
        assert!(!newer("1.0.10a","1.0.10"));
        assert!(!newer("1.0.10-rc.1","1.0.10"));
    }

}
