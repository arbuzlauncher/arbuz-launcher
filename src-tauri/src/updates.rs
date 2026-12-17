//! Release updates: compare SemVer, select the current distribution type, and
//! only auto-install an authenticated and verified artifact we can replace safely.
use crate::error::{err, Res};
use crate::state::AppState;
use semver::Version;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const REPO: &str = "arbuzlauncher/arbuz-launcher";
const REPO_OLD: &str = "arbuz-top/arbuz-launcher";

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LauncherUpdate {
    pub version: String,
    pub current: String,
    pub page: String,
    pub download: String,
    pub notes: String,
    pub auto_install: bool,
    pub manual_install_reason: Option<&'static str>,
    #[serde(skip)]
    asset: Option<ReleaseAsset>,
}

#[derive(Clone, Debug)]
struct ReleaseAsset {
    name: String,
    url: String,
    digest: Option<String>,
    size: u64,
    kind: AssetKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AssetKind {
    WindowsSetupV2,
    WindowsSetupLegacy,
    WindowsPortable,
    MacDmg,
    LinuxDeb,
    LinuxRpm,
    LinuxTar,
    LinuxAppImage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InstallMode {
    WindowsUser,
    WindowsMachine,
    WindowsUnknownSetup,
    WindowsPortable,
    LinuxAppImage,
    LinuxDeb,
    LinuxRpm,
    LinuxTar,
    LinuxUnknown,
    Mac,
}

pub fn current() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn parse_version(input: &str) -> Option<Version> {
    let v = input.trim();
    Version::parse(v.strip_prefix('v').unwrap_or(v)).ok()
}

fn package_mode() -> InstallMode {
    #[cfg(windows)]
    {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let Some(dir) = dir else {
            return InstallMode::WindowsUnknownSetup;
        };
        if !dir.join("uninstall.exe").is_file() {
            return InstallMode::WindowsPortable;
        }
        let marker = std::fs::read_to_string(dir.join("arbuz-install-scope")).unwrap_or_default();
        return match marker.trim() {
            "CurrentUser" => InstallMode::WindowsUser,
            "AllUsers" => InstallMode::WindowsMachine,
            _ => InstallMode::WindowsUnknownSetup,
        };
    }
    #[cfg(target_os = "linux")]
    {
        use tauri::utils::config::BundleType;
        match tauri::utils::platform::bundle_type() {
            Some(BundleType::AppImage) if appimage_target().is_some() => InstallMode::LinuxAppImage,
            Some(BundleType::Deb) => InstallMode::LinuxDeb,
            Some(BundleType::Rpm) => InstallMode::LinuxRpm,
            _ if std::env::current_exe().ok().is_some_and(|path| {
                path.parent().is_some_and(|dir| dir.join("python-runtime/lib").is_dir())
            }) => InstallMode::LinuxTar,
            _ => InstallMode::LinuxUnknown,
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        InstallMode::Mac
    }
}

#[cfg(target_os = "linux")]
fn appimage_target() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("APPIMAGE")?);
    if !path.is_absolute() || !path.is_file() || !path.extension()?.eq_ignore_ascii_case("appimage")
    {
        return None;
    }
    path.canonicalize().ok()
}

fn asset_kind(name: &str, arch: &str) -> Option<AssetKind> {
    let name = name.to_ascii_lowercase();
    let arm = ["aarch64", "arm64"].iter().any(|part| name.contains(part));
    let x86 = ["x86_64", "amd64", "x64"]
        .iter()
        .any(|part| name.contains(part));
    if (arm && arch != "aarch64") || (x86 && arch != "x86_64") {
        return None;
    }
    if name.ends_with("-setup-v2.exe") {
        Some(AssetKind::WindowsSetupV2)
    } else if name.ends_with("-setup.exe")
        || name.ends_with("-installer.exe")
        || name.ends_with(".msi")
    {
        Some(AssetKind::WindowsSetupLegacy)
    } else if name.ends_with("-portable.zip") && name.contains("windows") {
        Some(AssetKind::WindowsPortable)
    } else if name.ends_with(".dmg") {
        Some(AssetKind::MacDmg)
    } else if name.ends_with(".deb") {
        Some(AssetKind::LinuxDeb)
    } else if name.ends_with(".rpm") {
        Some(AssetKind::LinuxRpm)
    } else if name.ends_with(".tar.xz") && name.contains("linux") {
        Some(AssetKind::LinuxTar)
    } else if name.ends_with(".appimage") {
        Some(AssetKind::LinuxAppImage)
    } else {
        None
    }
}

fn asset_rank(mode: InstallMode, kind: AssetKind) -> Option<u8> {
    use AssetKind::*;
    use InstallMode::{
        LinuxAppImage as AppImage, LinuxDeb as Deb, LinuxRpm as Rpm, LinuxTar as Tar,
    };
    match (mode, kind) {
        (
            InstallMode::WindowsUser
            | InstallMode::WindowsMachine
            | InstallMode::WindowsUnknownSetup,
            WindowsSetupV2,
        ) => Some(0),
        (
            InstallMode::WindowsUser
            | InstallMode::WindowsMachine
            | InstallMode::WindowsUnknownSetup,
            WindowsSetupLegacy,
        ) => Some(1),
        (InstallMode::WindowsPortable, WindowsPortable) => Some(0),
        (InstallMode::Mac, MacDmg) => Some(0),
        (AppImage, LinuxAppImage) | (Deb, LinuxDeb) | (Rpm, LinuxRpm) | (Tar, LinuxTar) => Some(0),
        _ => None,
    }
}

fn pick_asset(
    rel: &serde_json::Value,
    repo: &str,
    mode: InstallMode,
    arch: &str,
) -> Option<ReleaseAsset> {
    let tag = rel["tag_name"].as_str()?;
    rel["assets"]
        .as_array()?
        .iter()
        .filter_map(|asset| {
            let name = asset["name"].as_str()?;
            if name.is_empty()
                || name.len() > 160
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return None;
            }
            let kind = asset_kind(name, arch)?;
            let rank = asset_rank(mode, kind)?;
            let url = asset["browser_download_url"].as_str()?;
            if url != format!("https://github.com/{repo}/releases/download/{tag}/{name}") {
                return None;
            }
            let digest = asset["digest"]
                .as_str()
                .and_then(|s| s.strip_prefix("sha256:"))
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_ascii_lowercase);
            Some((
                rank,
                ReleaseAsset {
                    name: name.into(),
                    url: url.into(),
                    digest,
                    size: asset["size"].as_u64().unwrap_or(0),
                    kind,
                },
            ))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, asset)| asset)
}

fn can_auto_install(mode: InstallMode, asset: &ReleaseAsset) -> bool {
    asset.digest.is_some()
        && asset.size != 0
        && matches!(
            (mode, asset.kind),
            (InstallMode::WindowsUser, AssetKind::WindowsSetupV2)
                | (InstallMode::LinuxAppImage, AssetKind::LinuxAppImage)
        )
}

async fn releases(state: &AppState, repo: &str) -> Res<Option<Vec<serde_json::Value>>> {
    let resp = state
        .http
        .get(format!(
            "https://api.github.com/repos/{repo}/releases?per_page=30"
        ))
        .header("User-Agent", "arbuz-launcher")
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    Ok(Some(resp.error_for_status()?.json().await?))
}

fn select_update(
    arr: &[serde_json::Value],
    me: &str,
    repo: &str,
    mode: InstallMode,
    arch: &str,
) -> Option<LauncherUpdate> {
    let installed = parse_version(me)?;
    let mut best: Option<(Version, LauncherUpdate)> = None;
    for rel in arr {
        if rel["draft"].as_bool() == Some(true) {
            continue;
        }
        let Some(version) = rel["tag_name"].as_str().and_then(parse_version) else {
            continue;
        };
        let prerelease = rel["prerelease"].as_bool() == Some(true) || !version.pre.is_empty();
        if (prerelease && installed.pre.is_empty())
            || !version.cmp_precedence(&installed).is_gt()
            || best
                .as_ref()
                .is_some_and(|(prev, _)| !version.cmp_precedence(prev).is_gt())
        {
            continue;
        }
        let page = rel["html_url"].as_str().unwrap_or("").to_string();
        let asset = pick_asset(rel, repo, mode, arch);
        let auto_install = asset
            .as_ref()
            .is_some_and(|asset| can_auto_install(mode, asset));
        let download = asset
            .as_ref()
            .map(|asset| asset.url.clone())
            .unwrap_or_else(|| page.clone());
        if download.is_empty() {
            continue;
        }
        let manual_install_reason = if auto_install {
            None
        } else {
            match mode {
                InstallMode::WindowsMachine => Some("elevated"),
                InstallMode::WindowsPortable => Some("portable"),
                InstallMode::WindowsUser | InstallMode::LinuxAppImage => Some("verified"),
                _ => None,
            }
        };
        let update = LauncherUpdate {
            version: version.to_string(),
            current: me.into(),
            page,
            download,
            notes: rel["body"].as_str().unwrap_or("").into(),
            auto_install,
            manual_install_reason,
            asset,
        };
        best = Some((version, update));
    }
    best.map(|(_, update)| update)
}

pub async fn check(state: &AppState) -> Res<Option<LauncherUpdate>> {
    let me = current();
    let arch = std::env::consts::ARCH;
    let mode = package_mode();
    let primary = releases(state, REPO).await?;
    if let Some(arr) = &primary {
        if !arr.is_empty() {
            return Ok(select_update(arr, &me, REPO, mode, arch));
        }
    }
    let old = releases(state, REPO_OLD).await?;
    if primary.is_none() && old.is_none() {
        return err("Репозиторий обновлений не найден");
    }
    Ok(old.and_then(|arr| select_update(&arr, &me, REPO_OLD, mode, arch)))
}

struct PreparedUpdate {
    path: PathBuf,
    digest: String,
    size: u64,
    mode: InstallMode,
}
static PREPARED: OnceLock<Mutex<Option<PreparedUpdate>>> = OnceLock::new();
fn prepared() -> &'static Mutex<Option<PreparedUpdate>> {
    PREPARED.get_or_init(|| Mutex::new(None))
}

pub async fn download(
    state: &AppState,
    app: &tauri::AppHandle,
    upd: &LauncherUpdate,
) -> Res<PathBuf> {
    let mode = package_mode();
    let Some(asset) = upd
        .asset
        .as_ref()
        .filter(|asset| can_auto_install(mode, asset))
    else {
        return err("Для этого релиза доступна только ручная установка");
    };
    let digest = asset.digest.clone().expect("checked above");
    let dir = crate::paths::updates_dir().join(uuid::Uuid::new_v4().simple().to_string());
    tokio::fs::create_dir_all(&dir).await?;
    let dest = dir.join(&asset.name);
    let dl = crate::http::Dl {
        url: asset.url.clone(),
        path: dest.clone(),
        sha1: None,
        sha256: Some(digest.clone()),
        size: asset.size,
    };
    if let Err(error) =
        crate::http::download_all(app, &state.http, "launcher-update", vec![dl], 0.0, 100.0).await
    {
        let _ = tokio::fs::remove_dir_all(&dir).await;
        return Err(error);
    }
    let path = dest.canonicalize()?;
    let old = prepared()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(PreparedUpdate {
            path: path.clone(),
            digest,
            size: asset.size,
            mode,
        });
    if let Some(old) = old {
        if let Some(dir) = old.path.parent() {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
    }
    Ok(path)
}

fn verify(path: &Path, digest: &str, size: u64) -> Res<()> {
    let mut file = std::fs::File::open(path)?;
    if file.metadata()?.len() != size {
        return err("Размер файла обновления не совпал");
    }
    let mut sha = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        sha.update(&buf[..read]);
    }
    if hex::encode(sha.finalize()) == digest {
        Ok(())
    } else {
        err("Контрольная сумма обновления не совпала")
    }
}

pub async fn install_and_restart(app: &tauri::AppHandle, path: &Path) -> Res<()> {
    let path = path.canonicalize()?;
    let record = {
        let mut slot = prepared().lock().unwrap_or_else(|e| e.into_inner());
        if !slot
            .as_ref()
            .is_some_and(|record| record.path == path && record.mode == package_mode())
        {
            return err("Сначала скачайте проверенное обновление для текущей установки");
        }
        slot.take().expect("checked above")
    };
    let record = tokio::task::spawn_blocking(move || -> Res<PreparedUpdate> {
        verify(&record.path, &record.digest, record.size)?;
        Ok(record)
    })
    .await??;
    let log = crate::paths::updates_dir().join("last-apply-error.txt");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if record.mode != InstallMode::WindowsUser {
            return err("Общую установку обновите вручную с правами администратора");
        }
        let current = std::env::current_exe()?;
        let install_dir = current
            .parent()
            .ok_or_else(|| crate::error::AppError::Msg("Папка установки не найдена".into()))?;
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(|| {
            crate::error::AppError::Msg("Системная папка Windows не найдена".into())
        })?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        // Arguments and paths are data in the environment, never interpolated into a script.
        std::process::Command::new(powershell)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("update-windows.ps1"),
            ])
            .env("ARBUZ_UPDATE_PID", std::process::id().to_string())
            .env("ARBUZ_UPDATE_SETUP", record.path)
            .env("ARBUZ_UPDATE_INSTALL_DIR", install_dir)
            .env("ARBUZ_UPDATE_CURRENT", &current)
            .env("ARBUZ_UPDATE_SHA256", record.digest)
            .env("ARBUZ_UPDATE_LOG", log)
            .creation_flags(0x08000000)
            .spawn()?;
        app.exit(0);
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        if record.mode != InstallMode::LinuxAppImage {
            return err("Для установленного пакета доступно только ручное обновление");
        }
        let target = appimage_target().ok_or_else(|| {
            crate::error::AppError::Msg("AppImage для обновления не найден".into())
        })?;
        // Reserve a unique temporary file beside the old AppImage before exit.
        let stage =
            target.with_file_name(format!(".arbuz-update-{}", uuid::Uuid::new_v4().simple()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)?;
        let helper = std::process::Command::new("sh")
            .args(["-c", include_str!("update-appimage.sh"), "arbuz-update"])
            .arg(std::process::id().to_string())
            .arg(record.path)
            .arg(target)
            .arg(record.digest)
            .arg(&stage)
            .arg(log)
            .spawn();
        if let Err(error) = helper {
            let _ = std::fs::remove_file(stage);
            return Err(error.into());
        }
        app.exit(0);
        return Ok(());
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (app, record, log);
        err("Автообновление не поддерживается на этой платформе")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stable_skips_prereleases_but_rc_can_upgrade_to_stable() {
        let arr = json!([
            {"tag_name":"v1.0.10","html_url":"https://example.com/10"},
            {"tag_name":"v1.0.11-rc.2","html_url":"https://example.com/11","prerelease":true},
            {"tag_name":"v1.0.12-rc.1","html_url":"https://example.com/12"}
        ]);
        let pick = |current| {
            select_update(
                arr.as_array().unwrap(),
                current,
                REPO,
                InstallMode::Mac,
                "aarch64",
            )
        };
        assert!(pick("1.0.10").is_none());
        assert_eq!(pick("1.0.10-rc.3").unwrap().version, "1.0.12-rc.1");
        assert_eq!(
            select_update(
                &arr.as_array().unwrap()[..1],
                "1.0.10-rc.3",
                REPO,
                InstallMode::Mac,
                "aarch64"
            )
            .unwrap()
            .version,
            "1.0.10"
        );
        assert!(pick("1.0").is_none());
    }

    #[test]
    fn resolves_only_the_asset_for_the_current_package_and_arch() {
        let names = [
            "Arbuz-Launcher-1.0.11-windows-x64-setup.exe",
            "Arbuz-Launcher-1.0.11-windows-x64-setup-v2.exe",
            "Arbuz-Launcher-1.0.11-windows-x64-portable.zip",
            "Arbuz-Launcher-1.0.11-windows-arm64-setup-v2.exe",
            "Arbuz-Launcher-1.0.11-linux-amd64.deb",
            "Arbuz-Launcher-1.0.11-linux-x86_64.AppImage",
            "Arbuz-Launcher-1.0.11-linux-x86_64.rpm",
        ];
        let asset = |name| {
            json!({"name": name, "size": 20,
            "digest":format!("sha256:{}", "a".repeat(64)),
            "browser_download_url":format!("https://github.com/{REPO}/releases/download/v1.0.11/{name}")})
        };
        let rel = json!({"tag_name":"v1.0.11", "assets": names.into_iter().map(asset).collect::<Vec<_>>()});
        let pick = |mode| pick_asset(&rel, REPO, mode, "x86_64").unwrap();
        assert_eq!(pick(InstallMode::WindowsUser).name, names[1]);
        assert!(can_auto_install(
            InstallMode::WindowsUser,
            &pick(InstallMode::WindowsUser)
        ));
        assert!(!can_auto_install(
            InstallMode::WindowsMachine,
            &pick(InstallMode::WindowsMachine)
        ));
        assert_eq!(pick(InstallMode::WindowsPortable).name, names[2]);
        assert_eq!(pick(InstallMode::LinuxDeb).name, names[4]);
        assert_eq!(pick(InstallMode::LinuxAppImage).name, names[5]);
        assert_eq!(pick(InstallMode::LinuxRpm).name, names[6]);
        let bad = json!({"tag_name":"v1.0.11", "assets":[{"name":names[1],
            "browser_download_url":"https://example.com/setup.exe","size":20}]});
        assert!(pick_asset(&bad, REPO, InstallMode::WindowsUser, "x86_64").is_none());
        let mut old = pick(InstallMode::WindowsUser);
        old.digest = None;
        assert!(!can_auto_install(InstallMode::WindowsUser, &old));
    }

    #[test]
    fn verifies_size_and_checksum() {
        let path = std::env::temp_dir().join(format!(
            "arbuz-update-fixture-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&path, "fixture").unwrap();
        let digest = hex::encode(Sha256::digest(b"fixture"));
        assert!(verify(&path, &digest, 7).is_ok());
        assert!(verify(&path, &digest, 6).is_err());
        assert!(verify(&path, &"0".repeat(64), 7).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
