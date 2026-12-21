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
    WindowsSetupV3,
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
    LinuxReadOnlyAppImage,
    LinuxUnverifiedAppImage,
    Mac,
}

pub fn current() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn parse_version(input: &str) -> Option<Version> {
    let v = input.trim();
    Version::parse(v.strip_prefix('v').unwrap_or(v)).ok()
}

// Keep the published spelling in links and labels, but compare legacy
// "dev.rc10" on a numeric boundary, the same as canonical "dev.rc.10".
fn precedence(mut v: Version) -> Version {
    let labels: Vec<_> = v.pre.as_str().split('.').collect();
    if let [prefix @ .., last] = labels.as_slice() {
        if let Some(n) = last.strip_prefix("rc").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
            let digits = n.trim_start_matches('0');
            let suffix = format!("rc.{}", if digits.is_empty() { "0" } else { digits });
            let normalized = if prefix.is_empty() { suffix } else { format!("{}.{}", prefix.join("."), suffix) };
            if let Ok(pre) = semver::Prerelease::new(&normalized) {
                v.pre = pre;
            }
        }
    }
    v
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
        let root = crate::paths::windows_program_root(&dir);
        if root != dir && !matches!((dir.file_name().and_then(|n| n.to_str()),
            std::fs::read(root.join("arbuz-active-slot")).ok().as_deref()),
            (Some("arbuz-slot-a"), Some(b"a")) | (Some("arbuz-slot-b"), Some(b"b"))) {
            return InstallMode::WindowsUnknownSetup;
        }
        let rollback_available = dir != root;
        let dir = root;
        if !dir.join("uninstall.exe").is_file() {
            return InstallMode::WindowsPortable;
        }
        let marker = std::fs::read_to_string(dir.join("arbuz-install-scope")).unwrap_or_default();
        return match marker.trim() {
            "CurrentUser" if rollback_available => InstallMode::WindowsUser,
            "AllUsers" => InstallMode::WindowsMachine,
            _ => InstallMode::WindowsUnknownSetup,
        };
    }
    #[cfg(target_os = "linux")]
    {
        use tauri::utils::config::BundleType;
        match tauri::utils::platform::bundle_type() {
            Some(BundleType::AppImage) => match appimage_target() {
                Some(path) if appimage_writable(&path) => InstallMode::LinuxAppImage,
                Some(_) => InstallMode::LinuxReadOnlyAppImage,
                None => InstallMode::LinuxUnverifiedAppImage,
            },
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
fn validated_image(path: &Path) -> Option<(PathBuf, (u64, u64))> {
    use std::os::unix::fs::MetadataExt;
    if !path.is_absolute() { return None; }
    let path = path.canonicalize().ok()?;
    if !path.is_file() { return None; }
    let mut image = std::fs::File::open(&path).ok()?;
    let metadata = image.metadata().ok()?;
    let mut header = [0; 11];
    image.read_exact(&mut header).ok()?;
    // AppImage runtimes embed the type marker in ELF's e_ident padding.
    // The extension is not part of that identity; ordinary ELFs are rejected.
    if !metadata.is_file() || &header[..4] != b"\x7fELF" || &header[8..10] != b"AI"
        || !matches!(header[10], 1 | 2) { return None; }
    Some((path, (metadata.dev(), metadata.ino())))
}

#[cfg(target_os = "linux")]
fn staged_target(running: &Path, canonical: &Path, identity: Option<(u64, u64)>) -> Option<PathBuf> {
    if running.parent()? != canonical.parent()? { return None; }
    let (path, actual) = validated_image(canonical)?;
    (Some(actual) == identity).then_some(path)
}

// The runtime's APPIMAGE still names the stage after it has been atomically
// renamed. Capture its inode before acknowledging readiness, and resolve the
// canonical path only once it really is that exact running image. Do not
// install a nested update onto a temporary file before promotion.
#[cfg(target_os = "linux")]
fn appimage_target() -> Option<PathBuf> {
    static STAGED: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    let running = PathBuf::from(std::env::var_os("APPIMAGE")?);
    if let Some(to) = std::env::var_os("ARBUZ_UPDATE_TARGET").map(PathBuf::from) {
        if to != running && std::env::var_os("ARBUZ_UPDATE_CONFIRM").is_some() {
            let identity = STAGED.get_or_init(|| validated_image(&running).map(|(_, id)| id));
            return staged_target(&running, &to, *identity);
        }
    }
    validated_image(&running).map(|(path, _)| path)
}

#[cfg(target_os = "linux")]
fn appimage_writable(target: &Path) -> bool {
    // metadata().permissions() cannot account for ownership, ACLs or a RO
    // mount. Real staging uses the containing directory on the same volume.
    let probe = target.with_file_name(format!(".arbuz-probe-{}", uuid::Uuid::new_v4().simple()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => { drop(file); std::fs::remove_file(probe).is_ok() }
        Err(_) => false,
    }
}

/// Acknowledge the first usable rendered window. The helper owns an empty,
/// single-use marker in the updates directory; no path comes from the WebView.
#[cfg(target_os = "linux")]
pub(crate) fn confirm_appimage_ready() -> Res<()> {
    let Ok(token) = std::env::var("ARBUZ_UPDATE_CONFIRM") else { return Ok(()) };
    if !matches!(tauri::utils::platform::bundle_type(), Some(tauri::utils::config::BundleType::AppImage)) {
        return Ok(());
    }
    let Some(running) = std::env::var_os("APPIMAGE") else { return Ok(()) };
    if validated_image(Path::new(&running)).is_none() { return Ok(()); }
    // Set the staged identity before the helper receives permission to rename.
    let _ = appimage_target();
    write_readiness(&crate::paths::updates_dir(), &token)
}

#[cfg(windows)]
pub(crate) fn confirm_windows_ready() -> Res<()> {
    let Ok(token) = std::env::var("ARBUZ_WINDOWS_READY") else { return Ok(()) };
    let exe = std::env::current_exe()?;
    let Some(slot) = exe.parent() else { return Ok(()) };
    let root = crate::paths::windows_program_root(slot);
    if root == slot || std::fs::read(root.join("arbuz-install-scope")).ok().as_deref() != Some(b"CurrentUser")
        || std::fs::read(slot.join(".arbuz-update-ticket")).ok().as_deref() != Some(token.as_bytes()) {
        return Ok(());
    }
    write_readiness(slot, &token)
}

#[cfg(any(windows, target_os = "linux"))]
fn write_readiness(updates: &Path, token: &str) -> Res<()> {
    use std::io::Write;
    let Ok(id) = uuid::Uuid::parse_str(token) else { return Ok(()) };
    if id.simple().to_string() != token { return Ok(()) }
    let marker = updates.join(format!(".ready-{token}"));
    match std::fs::OpenOptions::new().write(true).open(marker) {
        Ok(mut f) => Ok(f.write_all(token.as_bytes())?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn last_error(dir: &Path) -> Res<Option<String>> {
    match std::fs::File::open(dir.join("last-apply-error.txt")) {
        Ok(f) => {
            let mut buf = vec![];
            f.take(4096).read_to_end(&mut buf)?;
            Ok(Some(String::from_utf8_lossy(&buf).trim_matches('\u{feff}').trim().to_owned()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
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
    if name.ends_with("-setup-v3.exe") {
        Some(AssetKind::WindowsSetupV3)
    } else if name.ends_with("-setup-v2.exe") || name.ends_with("-setup.exe")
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
            WindowsSetupV3,
        ) => Some(0),
        (
            InstallMode::WindowsUser
            | InstallMode::WindowsMachine
            | InstallMode::WindowsUnknownSetup,
            WindowsSetupLegacy,
        ) => Some(1),
        (InstallMode::WindowsPortable, WindowsPortable) => Some(0),
        (InstallMode::Mac, MacDmg) => Some(0),
        (InstallMode::LinuxReadOnlyAppImage | InstallMode::LinuxUnverifiedAppImage | AppImage, LinuxAppImage) | (Deb, LinuxDeb) | (Rpm, LinuxRpm) | (Tar, LinuxTar) => Some(0),
        _ => None,
    }
}

// The publisher embeds the exact public tag spelling in all current filenames.
// Bind before ranking, so a misplaced old binary cannot beat a valid file in
// the same release. Unknown/untagged assets remain on the manual release page.
fn release_asset_kind(name: &str, tag: &str, arch: &str) -> Option<AssetKind> {
    let v = tag.strip_prefix('v').unwrap_or(tag);
    parse_version(v)?;
    let suffix = name.strip_prefix(&format!("Arbuz-Launcher-{v}-"))?;
    let (win_arch, deb_arch) = match arch {
        "x86_64" => ("x64", "amd64"),
        "aarch64" => ("arm64", "arm64"),
        _ => return None,
    };
    let kind = match suffix {
        "macos-universal.dmg" => AssetKind::MacDmg,
        s if s == format!("windows-{win_arch}-setup-v3.exe") => AssetKind::WindowsSetupV3,
        s if s == format!("windows-{win_arch}-setup.exe") || s == format!("windows-{win_arch}-setup-v2.exe") => AssetKind::WindowsSetupLegacy,
        s if s == format!("windows-{win_arch}-portable.zip") => AssetKind::WindowsPortable,
        s if s == format!("linux-{arch}.AppImage") => AssetKind::LinuxAppImage,
        s if s == format!("linux-{arch}.rpm") => AssetKind::LinuxRpm,
        s if s == format!("linux-{arch}.tar.xz") => AssetKind::LinuxTar,
        s if s == format!("linux-{deb_arch}.deb") => AssetKind::LinuxDeb,
        _ => return None,
    };
    Some(kind)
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
            let size = asset["size"].as_u64()?;
            if size == 0 || asset["state"].as_str().is_some_and(|state| state != "uploaded") {
                return None;
            }
            if name.is_empty()
                || name.len() > 160
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return None;
            }
            let kind = release_asset_kind(name, tag, arch)?;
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
                    size,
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
            (InstallMode::WindowsUser, AssetKind::WindowsSetupV3)
                | (InstallMode::LinuxAppImage, AssetKind::LinuxAppImage)
        )
}

// Walk the full release history. GitHub sorts by publication, not SemVer;
// no fixed page prefix guarantees it contains the newest stable release.
async fn release_list(http: &reqwest::Client, endpoint: &str) -> Res<Option<Vec<serde_json::Value>>> {
    let mut releases = Vec::new();
    for page in 1..=100 {
        let resp = http.get(endpoint)
            .query(&[("per_page", 100_u32), ("page", page)])
            .header("User-Agent", "arbuz-launcher")
            .header("Accept", "application/vnd.github+json")
            .timeout(std::time::Duration::from_secs(15))
            .send().await?;
        if page == 1 && resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp.error_for_status()?;
        let next = resp.headers().get_all(reqwest::header::LINK).iter().filter_map(|h| h.to_str().ok())
            .flat_map(|h| h.split(',')).any(|entry| entry.split(';').skip(1).any(|p| p.trim() == "rel=\"next\""));
        let mut batch: Vec<serde_json::Value> = resp.json().await?;
        releases.append(&mut batch);
        if !next { return Ok(Some(releases)); }
    }
    err("Не удалось получить полный список релизов")
}

async fn releases(state: &AppState, repo: &str) -> Res<Option<Vec<serde_json::Value>>> {
    release_list(&state.http, &format!("https://api.github.com/repos/{repo}/releases")).await
}

fn select_update(
    arr: &[serde_json::Value],
    me: &str,
    repo: &str,
    mode: InstallMode,
    arch: &str,
) -> Option<LauncherUpdate> {
    let installed = precedence(parse_version(me)?);
    let mut best: Option<(Version, LauncherUpdate)> = None;
    for rel in arr {
        if rel["draft"].as_bool() == Some(true) {
            continue;
        }
        let Some(version) = rel["tag_name"].as_str().and_then(parse_version) else {
            continue;
        };
        let prerelease = rel["prerelease"].as_bool() == Some(true) || !version.pre.is_empty();
        let order = precedence(version.clone());
        if (prerelease && installed.pre.is_empty()) || !order.cmp_precedence(&installed).is_gt() {
            continue;
        }
        let page = rel["html_url"].as_str().unwrap_or("").to_string();
        let asset = pick_asset(rel, repo, mode, arch);
        // Prefer a usable download over any source-only/wrong-platform page.
        // Within each group, keep the same channel and SemVer ordering.
        if best.as_ref().is_some_and(|(prev, update)| {
            asset.is_some().cmp(&update.asset.is_some()).then_with(|| order.cmp_precedence(prev)).is_le()
        }) { continue; }
        let auto_install = asset
            .as_ref()
            .is_some_and(|asset| can_auto_install(mode, asset));
        let download = asset
            .as_ref()
            .map(|asset| asset.url.clone())
            .unwrap_or_default();
        if download.is_empty() && page.is_empty() {
            continue;
        }
        let manual_install_reason = if asset.is_none() {
            Some("noAsset")
        } else if auto_install {
            None
        } else {
            match mode {
                InstallMode::LinuxReadOnlyAppImage => Some("readOnly"),
                InstallMode::LinuxUnverifiedAppImage => Some("imagePath"),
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
        best = Some((order, update));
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
    #[cfg(windows)]
    version: String,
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
            #[cfg(windows)]
            version: upd.version.clone(),
        });
    if let Some(old) = old {
        if let Some(dir) = old.path.parent() {
            let _ = tokio::fs::remove_file(&old.path).await;
            let _ = tokio::fs::remove_dir(dir).await;
        }
    }
    Ok(path)
}

/// Remove interrupted/old downloads, never recursively delete an unknown
/// tree. Recent directories can belong to a live helper or another instance.
pub(crate) fn prune_stale_downloads(root: &Path) {
    use std::time::{Duration, SystemTime};
    const AGE: Duration = Duration::from_secs(7 * 24 * 3600);
    let Ok(items) = std::fs::read_dir(root) else { return };
    for dir in items.flatten() {
        let name = dir.file_name();
        let name = name.to_string_lossy();
        if name.len() != 32 || !name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) { continue }
        if !dir.file_type().is_ok_and(|t| t.is_dir()) { continue }
        let older = dir.metadata().and_then(|m| m.modified()).ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok()).is_some_and(|d| d >= AGE);
        if !older { continue }
        if let Ok(files) = std::fs::read_dir(dir.path()) {
            for file in files.flatten() {
                let item = file.file_name();
                let item = item.to_string_lossy();
                let valid_asset = |s: &str| s.starts_with("Arbuz-Launcher-")
                    && asset_kind(s, std::env::consts::ARCH).is_some();
                // Match the exact name emitted by http::PartialFile; don't
                // reap a live long-running download just because its directory is old.
                let partial = item.strip_prefix('.').and_then(|s| s.strip_suffix(".part"))
                    .and_then(|s| {
                        let (s, seq) = s.rsplit_once('.')?;
                        let (asset, pid) = s.rsplit_once('.')?;
                        (seq.bytes().all(|b| b.is_ascii_digit()) && seq.parse::<u64>().is_ok()
                            && pid.bytes().all(|b| b.is_ascii_digit()) && pid.parse::<u32>().is_ok()
                            && valid_asset(asset)).then_some(())
                    }).is_some();
                let file_old = file.metadata().and_then(|m| m.modified()).ok()
                    .and_then(|m| SystemTime::now().duration_since(m).ok()).is_some_and(|d| d >= AGE);
                if file.file_type().is_ok_and(|t| t.is_file()) && file_old
                    && (valid_asset(&item) || partial) {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
        let _ = std::fs::remove_dir(dir.path());
    }
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
struct AppImageAttemptRecord {
    schema: u8,
    target: Vec<u8>,
    device: u64,
    inode: u64,
}

#[cfg(target_os = "linux")]
const APPIMAGE_ATTEMPT_PREFIX: &str = ".arbuz-appimage-attempt-v1-";

#[cfg(target_os = "linux")]
fn appimage_stage(target: &Path, token: &str) -> PathBuf {
    target.with_file_name(format!(".arbuz-update-{token}.AppImage"))
}

#[cfg(target_os = "linux")]
fn record_appimage_attempt(
    journal: &Path, target: &Path, stage: &std::fs::File,
) -> Res<std::fs::File> {
    use std::{io::Write, os::unix::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}}};
    let metadata = stage.metadata()?;
    let record = AppImageAttemptRecord {
        schema: 1,
        target: target.as_os_str().as_bytes().to_vec(),
        device: metadata.dev(),
        inode: metadata.ino(),
    };
    let mut file = std::fs::OpenOptions::new().read(true).write(true)
        .mode(0o600).create_new(true).open(journal)?;
    let result = (|| -> Res<()> {
        file.lock_shared()?;
        let bytes = serde_json::to_vec(&record)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        if let Some(dir) = journal.parent() { std::fs::File::open(dir)?.sync_all()?; }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(journal);
        return Err(error);
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn discard_appimage_record_if_complete(journal: &Path, stage: &Path, ready: &Path) {
    if [stage, ready].iter().all(|path|
        path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
    {
        let _ = std::fs::remove_file(journal);
    }
}

/// Each valid journal owns one exact staging inode and readiness nonce for
/// this AppImage path. Old attempts without a record are not inferred by name.
/// The launcher and shell helper hold shared flock leases; a candidate which
/// inherited its helper's lock also prevents collection until it exits.
#[cfg(target_os = "linux")]
fn prune_appimage_attempts(root: &Path, target: &Path) {
    use std::{fs, os::unix::{ffi::OsStrExt, fs::MetadataExt}, time::{Duration, SystemTime}};
    const AGE: Duration = Duration::from_secs(7 * 24 * 3600);
    let expired = |m: &fs::Metadata| m.modified().ok()
        .and_then(|time| SystemTime::now().duration_since(time).ok()).is_some_and(|age| age >= AGE);
    let Ok(items) = fs::read_dir(root) else { return };
    for entry in items.flatten() {
        let name = entry.file_name();
        let Some(token) = name.to_str().and_then(|name| name.strip_prefix(APPIMAGE_ATTEMPT_PREFIX)) else { continue };
        if !uuid::Uuid::parse_str(token).is_ok_and(|id| id.simple().to_string() == token) { continue; }
        let journal = entry.path();
        let Ok(on_disk) = journal.symlink_metadata() else { continue };
        if !on_disk.is_file() || !expired(&on_disk) || on_disk.len() > 32768 { continue; }
        let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(&journal) else { continue };
        if file.try_lock().is_err() { continue; }
        let same_identity = |a: &fs::Metadata, b: &fs::Metadata|
            a.dev() == b.dev() && a.ino() == b.ino();
        if !file.metadata().is_ok_and(|m| same_identity(&m, &on_disk))
            || !journal.symlink_metadata().is_ok_and(|m| m.is_file() && same_identity(&m, &on_disk))
        { continue; }
        let Ok(record) = serde_json::from_reader::<_, AppImageAttemptRecord>((&file).take(32768)) else { continue };
        if record.schema != 1 || record.target != target.as_os_str().as_bytes() { continue; }
        let stage = appimage_stage(target, token);
        let ready = root.join(format!(".ready-{token}"));
        let stage_exists = match stage.symlink_metadata() {
            Ok(m) if m.is_file() && m.dev() == record.device && m.ino() == record.inode && expired(&m) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            _ => continue,
        };
        let ready_exists = match ready.symlink_metadata() {
            Ok(m) if m.is_file() && m.len() <= 32 && expired(&m) => {
                if !fs::read(&ready).is_ok_and(|v| v.is_empty() || v == token.as_bytes()) { continue; }
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            _ => continue,
        };
        if stage_exists && (stage == target || fs::remove_file(&stage).is_err()) { continue; }
        if ready_exists && fs::remove_file(&ready).is_err() { continue; }
        discard_appimage_record_if_complete(&journal, &stage, &ready);
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn prune_stale_appimage_attempts(root: &Path) {
    if let Some(target) = appimage_target() {
        prune_appimage_attempts(root, &target);
    }
}

// Constructed only from a successfully prepared download created by us.
#[cfg(any(windows, target_os = "linux"))]
struct DownloadLease(Option<PathBuf>);
#[cfg(any(windows, target_os = "linux"))]
impl Drop for DownloadLease {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::remove_dir(dir); // never remove sibling files
            }
        }
    }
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
    // If preflight/verification fails before handing off to the helper, the
    // consumed record has no future owner. Release just its cache entry.
    #[cfg(any(windows, target_os = "linux"))]
    let mut lease = DownloadLease(Some(record.path.clone()));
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
            .map(crate::paths::windows_program_root)
            .ok_or_else(|| crate::error::AppError::Msg("Папка установки не найдена".into()))?;
        let entry = install_dir.join("arbuz-launcher.exe");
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
            .env("ARBUZ_UPDATE_CURRENT", &entry)
            .env("ARBUZ_UPDATE_VERSION", record.version)
            .env("ARBUZ_UPDATE_TICKET", uuid::Uuid::new_v4().simple().to_string())
            .env("ARBUZ_UPDATE_SHA256", record.digest)
            .env("ARBUZ_UPDATE_LOG", log)
            .creation_flags(0x08000000)
            .spawn()?;
        // The helper now has sole responsibility, including on failure.
        lease.0.take();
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
        // A shared lease covers staging and hand-off. A stale-collection
        // process may remove the exact journaled pair only under an exclusive lock.
        let token = uuid::Uuid::new_v4().simple().to_string();
        let stage = appimage_stage(&target, &token);
        let updates = crate::paths::updates_dir();
        let journal = updates.join(format!("{APPIMAGE_ATTEMPT_PREFIX}{token}"));
        let ready = updates.join(format!(".ready-{token}"));
        use std::os::unix::fs::OpenOptionsExt;
        let stage_file = std::fs::OpenOptions::new().mode(0o600)
            .write(true).create_new(true).open(&stage)?;
        let _attempt_lease = match record_appimage_attempt(&journal, &target, &stage_file) {
            Ok(lock) => lock,
            Err(error) => { let _ = std::fs::remove_file(&stage); return Err(error); }
        };
        drop(stage_file);
        let make_command = |mode: &str, target_stamp: Option<&str>| {
            let mut cmd = std::process::Command::new("flock");
            cmd.args(["--shared", "--no-fork", "--"]).arg(&journal).arg("sh")
                .args(["-c", include_str!("update-appimage.sh"), "arbuz-update", mode])
                .arg(std::process::id().to_string()).arg(&record.path).arg(&target)
                .arg(&record.digest).arg(&stage).arg(&log).arg(&token).arg(&journal);
            if let Some(stamp) = target_stamp { cmd.arg(stamp); }
            cmd
        };
        let discard = || {
            let _ = std::fs::remove_file(&stage);
            let _ = std::fs::remove_file(&ready);
            discard_appimage_record_if_complete(&journal, &stage, &ready);
        };
        // Run staging and the isolated renderer preflight BEFORE exit. If
        // flock isn't available the existing launcher remains running.
        let mut prepare = make_command("prepare", None);
        let output = tokio::task::spawn_blocking(move || prepare.output()).await;
        let output = match output {
            Ok(Ok(output)) => output,
            Ok(Err(error)) => { discard(); return Err(error.into()); }
            Err(error) => { discard(); return Err(error.into()); }
        };
        if !output.status.success() {
            discard();
            return err(&format!("Не удалось подготовить обновление: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        let stdout = std::str::from_utf8(&output.stdout).ok();
        let Some(stamp) = stdout.and_then(|out| out.strip_suffix('\n'))
            .filter(|line| !line.is_empty() && line.len() <= 256 && !line.contains(['\n', '\r', '\0']))
        else {
            discard();
            return err("Не удалось подтвердить исходный AppImage для обновления");
        };
        if let Err(error) = make_command("apply", Some(stamp)).spawn() {
            discard();
            return Err(error.into());
        }
        lease.0 = None; // the detached helper now owns the verified download.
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

    #[tokio::test]
    async fn stable_is_not_hidden_behind_release_candidate_pages() {
        use std::{io::{BufRead, BufReader, Write}, net::TcpListener};
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let endpoint = format!("http://{addr}/releases");
        let worker = std::thread::spawn(move || {
            server.set_nonblocking(true).unwrap();
            for page in 1..=2 {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
                let mut socket = loop {
                    match server.accept() {
                        Ok((socket, _)) => break socket,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < until =>
                            std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(e) => panic!("missing expected release page {page}: {e}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                let mut input = BufReader::new(&socket);
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                assert!(line.starts_with(&format!("GET /releases?per_page=100&page={page} ")));
                loop {
                    line.clear(); input.read_line(&mut line).unwrap();
                    if line.trim().is_empty() { break; }
                }
                let body = if page == 1 {
                    (1..=100).map(|n| json!({"tag_name":format!("v1.0.13-dev.rc.{n}"), "html_url":"https://example.com/rc"})).collect::<Vec<_>>()
                } else { vec![json!({"tag_name":"v1.0.12","html_url":"https://example.com/stable"})] };
                let body = serde_json::to_string(&body).unwrap();
                let link = if page == 1 { "Link: </releases?page=2>; rel=\"next\"\r\n" } else { "" };
                write!(socket, "HTTP/1.1 200 OK\r\nConnection: close\r\n{link}Content-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let arr = release_list(&http, &endpoint).await.unwrap().unwrap();
        worker.join().unwrap();
        assert_eq!(select_update(&arr, "1.0.11", REPO, InstallMode::Mac, "aarch64").unwrap().version, "1.0.12");
    }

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
    fn historical_and_dotted_rc_versions_compare_numerically_without_rewriting_tag() {
        let arr = json!([{"tag_name":"v1.0.11-dev.rc10","html_url":"https://example.com/10"}]);
        let pick = |current| select_update(arr.as_array().unwrap(), current, REPO, InstallMode::Mac, "aarch64");
        assert_eq!(pick("1.0.11-dev.rc9").unwrap().version, "1.0.11-dev.rc10");
        assert_eq!(pick("1.0.11-dev.rc.9").unwrap().version, "1.0.11-dev.rc10");
        assert!(pick("1.0.11-dev.rc.10").is_none());
        assert!(pick("1.0.11").is_none());
    }

    #[test]
    fn release_identity_matches_the_publishers_shared_vectors() {
        let cases: Vec<(String, String, bool)> = serde_json::from_str(include_str!(
            "../../scripts/fixtures/release-rc-identity.json"
        )).unwrap();
        for (a, b, same) in cases {
            assert_eq!(precedence(parse_version(&a).unwrap()).cmp_precedence(
                &precedence(parse_version(&b).unwrap())).is_eq(), same, "{a} / {b}");
        }
    }

    #[test]
    fn platform_download_beats_newer_unusable_releases_without_weakening_channel_or_digest() {
        let rel = |tag: &str, name: &str, size: usize, state: &str| {
            json!({"tag_name": tag, "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
                "assets":[{"name":name, "size":size, "state": state, "digest":format!("sha256:{}", "a".repeat(64)),
                    "browser_download_url":format!("https://github.com/{REPO}/releases/download/{tag}/{name}")}]})
        };
        let bin = "Arbuz-Launcher-1.0.12-windows-x64-setup-v3.exe";
        let sources = json!({"tag_name":"v1.0.15", "html_url":"https://example.com/15"});
        let mut releases = vec![sources.clone(), rel("v1.0.14", "Arbuz-mac.dmg", 40, "uploaded"),
            rel("v1.0.13", bin, 0, "new"), rel("v1.0.16-rc.1", bin, 40, "uploaded"), rel("v1.0.12", bin, 40, "uploaded")];
        let pick = |list: &[serde_json::Value]| select_update(list, "1.0.11", REPO, InstallMode::WindowsUser, "x86_64").unwrap();
        let good = pick(&releases);
        assert!(good.auto_install && good.download.ends_with(bin));
        assert_eq!(good.version, "1.0.12");
        releases.reverse();
        assert_eq!(pick(&releases).version, "1.0.12");
        releases[0]["assets"][0]["digest"] = serde_json::Value::Null;
        let manual = pick(&releases);
        assert_eq!(manual.version, "1.0.12");
        assert!(!manual.auto_install && manual.download.ends_with(bin));
        let info = pick(&[sources]);
        assert_eq!(info.version, "1.0.15");
        assert_eq!(info.manual_install_reason, Some("noAsset"));
        assert!(!info.page.is_empty() && info.download.is_empty() && !info.auto_install);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn renamed_appimage_identification_and_committed_running_inode() {
        let tmp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "appimage-identity").unwrap();
        let other = tmp.path().join("not-an-image.AppImage");
        std::fs::write(&other, b"\x7fELF\x02\x01\x01\x00GNU").unwrap();
        assert!(validated_image(&other).is_none());
        let target = tmp.path().join("user-chosen-name");
        let stage = tmp.path().join(".stage.AppImage");
        std::fs::write(&stage, b"\x7fELF\x02\x01\x01\x00AI\x02candidate").unwrap();
        std::fs::write(&target, b"\x7fELF\x02\x01\x01\x00AI\x02current").unwrap();
        let (_, id) = validated_image(&stage).unwrap();
        assert!(validated_image(&target).is_some());
        assert!(staged_target(&stage, &target, Some(id)).is_none());
        std::fs::rename(&stage, &target).unwrap();
        assert_eq!(staged_target(&stage, &target, Some(id)), Some(target.clone()));
        std::fs::rename(&other, &target).unwrap();
        assert!(staged_target(&stage, &target, Some(id)).is_none());
    }

    #[test]
    fn bounded_previous_failure_survives_offline_restart() {
        let temp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "update-error").unwrap();
        let log = temp.path().join("last-apply-error.txt");
        assert!(last_error(temp.path()).unwrap().is_none());
        std::fs::write(&log, "\u{feff}Previous version restored\r\n").unwrap();
        assert_eq!(last_error(temp.path()).unwrap().as_deref(), Some("Previous version restored"));
        std::fs::write(&log, vec![b'x'; 8000]).unwrap();
        assert_eq!(last_error(temp.path()).unwrap().unwrap().len(), 4096);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_preserves_recent_unknown_and_symlinks() {
        use std::{fs, time::SystemTime};
        let tmp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "update-cleanup").unwrap();
        let archived = "Arbuz-Launcher-1.0.11.AppImage";
        let old = tmp.path().join("a".repeat(32));
        let current = tmp.path().join("b".repeat(32));
        let non_uuid = tmp.path().join("keep-download");
        for dir in [&old, &current, &non_uuid] {
            fs::create_dir(dir).unwrap();
            fs::write(dir.join(archived), b"dummy").unwrap();
        }
        let symlink = old.join("Arbuz-Launcher-link.AppImage");
        fs::write(old.join("notes.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(current.join(archived), &symlink).unwrap();
        let partial = format!(".{archived}.1234.5.part");
        let live = format!(".{archived}.1234.6.part");
        let malformed = format!(".{archived}.foo.5.part");
        for name in [&partial, &live, &malformed] {
            fs::write(old.join(name), b"dummy").unwrap();
        }
        for f in [old.join(archived), old.join(&partial), old.join(&malformed)] {
            fs::File::open(f).unwrap().set_times(fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH)).unwrap();
        }
        for dir in [&old, &non_uuid] {
            fs::File::open(dir).unwrap().set_times(fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH)).unwrap();
        }
        prune_stale_downloads(tmp.path());
        assert!(!old.join(archived).exists());
        assert!(!old.join(partial).exists());
        assert!(old.join(live).exists());
        assert!(old.join(malformed).exists());
        assert!(old.join("notes.txt").exists());
        assert!(symlink.symlink_metadata().unwrap().is_symlink());
        assert!(current.join(archived).exists() && non_uuid.join(archived).exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_cleanup_only_reaps_exact_old_unlocked_attempts() {
        use std::{fs, io::Write, os::unix::fs::symlink, time::SystemTime};
        let temp = tempfile::tempdir().unwrap();
        let updates = temp.path().join("updates");
        let folder = temp.path().join("folder with image");
        fs::create_dir(&updates).unwrap();
        fs::create_dir(&folder).unwrap();
        let target = folder.join("Arbuz.AppImage");
        fs::write(&target, b"working launcher").unwrap();
        let olden = |path: &Path| fs::File::open(path).unwrap().set_times(
            fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH)).unwrap();
        let make = |n: u32, owns: &Path| {
            let token = format!("{n:032x}");
            let stage = appimage_stage(&target, &token);
            let path = updates.join(format!("{APPIMAGE_ATTEMPT_PREFIX}{token}"));
            let ready = updates.join(format!(".ready-{token}"));
            let mut file = fs::File::create(&stage).unwrap();
            let lease = record_appimage_attempt(&path, owns, &file).unwrap();
            file.write_all(b"staged").unwrap();
            fs::write(&ready, &token).unwrap();
            for entry in [&stage, &path, &ready] { olden(entry); }
            (path, stage, ready, lease)
        };
        let (old, stage, ready, expired) = make(1, &target);
        drop(expired);
        let (live, live_stage, live_ready, live_lease) = make(2, &target);
        // util-linux and Rust must see the same locks at the hand-off.
        match std::process::Command::new("flock").args(["--exclusive", "--nonblock"])
            .arg(&live).arg("true").status() {
            Ok(status) => assert_eq!(status.code(), Some(1)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("could not test helper lock: {error}"),
        }
        let (changed, changed_stage, changed_ready, changed_lease) = make(3, &target);
        drop(changed_lease);
        // Keep the former inode alive elsewhere so the replacement cannot reuse it.
        fs::rename(&changed_stage, folder.join("archived-stage")).unwrap();
        fs::write(&changed_stage, b"unrelated replacement").unwrap();
        olden(&changed_stage);
        let (wrong, wrong_stage, wrong_ready, wrong_lease) = make(4, &folder.join("other.AppImage"));
        drop(wrong_lease);
        let (fresh, fresh_stage, fresh_ready, fresh_lease) = make(5, &target);
        drop(fresh_lease);
        fs::write(&fresh, fs::read(&fresh).unwrap()).unwrap();
        let (replaced, replaced_stage, replaced_ready, replaced_lease) = make(6, &target);
        drop(replaced_lease);
        fs::remove_file(&replaced_stage).unwrap();
        symlink(&target, &replaced_stage).unwrap();
        let (handled, handled_stage, handled_ready, handled_lease) = make(7, &target);
        drop(handled_lease);
        fs::remove_file(&handled_stage).unwrap();  // renamed or already removed by the helper
        let unowned = appimage_stage(&target, &format!("{:032x}",8));
        fs::write(&unowned, b"unjournaled former stage").unwrap();
        olden(&unowned);

        prune_appimage_attempts(&updates, &target);
        assert!(!old.exists() && !stage.exists() && !ready.exists());
        assert!(!handled.exists() && !handled_ready.exists());
        for path in [&live,&live_stage,&live_ready,&changed,&changed_stage,&changed_ready,
            &wrong,&wrong_stage,&wrong_ready,&fresh,&fresh_stage,&fresh_ready,&replaced,&replaced_stage,
            &replaced_ready,&unowned] { assert!(path.exists(), "preserve {}", path.display()); }
        assert_eq!(fs::read(&target).unwrap(), b"working launcher");
        drop(live_lease);
        prune_appimage_attempts(&updates, &target);
        assert!(!live.exists() && !live_stage.exists() && !live_ready.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_pending_confirmation_for_this_nonce_is_acknowledged() {
        let tmp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "update-ready").unwrap();
        let token = "1234567890abcdef1234567890abcdef";
        let marker = tmp.path().join(format!(".ready-{token}"));
        write_readiness(tmp.path(), token).unwrap();
        assert!(!marker.exists());
        std::fs::write(&marker, "").unwrap();
        write_readiness(tmp.path(), "../ignored").unwrap();
        assert!(std::fs::read(&marker).unwrap().is_empty());
        write_readiness(tmp.path(), token).unwrap();
        assert_eq!(std::fs::read_to_string(marker).unwrap(), token);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn staging_probe_checks_parent_and_leaves_no_files() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let tmp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "appimage-probe").unwrap();
        let file = tmp.path().join("launcher.AppImage");
        fs::write(&file, b"fixture").unwrap();
        assert!(appimage_writable(&file));
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
        let mode = fs::metadata(tmp.path()).unwrap().permissions().mode();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o555)).unwrap();
        // Privileged test runners bypass mode bits. Compare with the real
        // directory capability, not a mode bit interpretation.
        let control = tmp.path().join("control");
        let writable = fs::File::create(&control).is_ok();
        assert_eq!(appimage_writable(&file), writable);
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(mode)).unwrap();
        if writable { fs::remove_file(control).unwrap(); }
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn readonly_appimage_keeps_manual_asset_only() {
        let n = "Arbuz-Launcher-1.0.12-linux-x86_64.AppImage";
        let arr = json!([{"tag_name":"v1.0.12","html_url":"https://example.com/12",
            "assets":[{"name":n,"size":12,"digest": format!("sha256:{}", "a".repeat(64)),
                "browser_download_url":format!("https://github.com/{REPO}/releases/download/v1.0.12/{n}")}]}]);
        let update = select_update(arr.as_array().unwrap(), "1.0.11", REPO, InstallMode::LinuxReadOnlyAppImage, "x86_64").unwrap();
        assert!(!update.auto_install);
        assert_eq!(update.manual_install_reason, Some("readOnly"));
        assert!(update.download.ends_with(n));
    }

    #[test]
    fn resolves_only_the_asset_for_the_current_package_and_arch() {
        let names = [
            "Arbuz-Launcher-1.0.11-windows-x64-setup.exe",
            "Arbuz-Launcher-1.0.11-windows-x64-setup-v3.exe",
            "Arbuz-Launcher-1.0.11-windows-x64-portable.zip",
            "Arbuz-Launcher-1.0.11-windows-arm64-setup-v3.exe",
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
        assert!(!can_auto_install(
            InstallMode::WindowsUnknownSetup,
            &pick(InstallMode::WindowsUnknownSetup)
        ));
        let legacy = "Arbuz-Launcher-1.0.11-windows-x64-setup-v2.exe";
        let rel = json!({"tag_name":"v1.0.11", "assets":[asset(legacy)]});
        let manual = pick_asset(&rel, REPO, InstallMode::WindowsUser, "x86_64").unwrap();
        assert_eq!(manual.name, legacy);
        assert!(!can_auto_install(InstallMode::WindowsUser, &manual));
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
    fn exact_asset_identity_is_required_for_release_and_rc_updates() {
        for (tag, installed) in [("v1.0.13", "1.0.12"), ("v1.0.13-dev.rc2", "1.0.13-dev.rc1")] {
            let v = &tag[1..];
            for (mode, suffix) in [(InstallMode::WindowsUser,"windows-x64-setup-v3.exe"),
                                  (InstallMode::LinuxAppImage,"linux-x86_64.AppImage")] {
                let item = |v: &str| {
                    let name = format!("Arbuz-Launcher-{v}-{suffix}");
                    json!({"size":40,"name":name,"digest":format!("sha256:{}","a".repeat(64)),
                        "browser_download_url":format!("https://github.com/{REPO}/releases/download/{tag}/{name}")})
                };
                let pick = |items| select_update(&[json!({"tag_name":tag,"html_url":"https://example.invalid/release",
                    "assets":items})],installed,REPO,mode,"x86_64").unwrap();
                for wrong in ["1.0.10","1.0.13-dev.rc.2"] {
                    let missing = pick(vec![item(wrong)]);
                    assert!(!missing.auto_install && missing.download.is_empty());
                    assert!(pick(vec![item(wrong),item(v)]).auto_install);
                }
            }
        }
        assert!(release_asset_kind("Arbuz-Launcher-windows-x64-setup-v3.exe","v1.0.12","x86_64").is_none());
    }

    #[test]
    fn windows_slots_keep_user_data_and_install_registration_at_the_legacy_root() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let slot = root.join("arbuz-slot-a");
        std::fs::create_dir(&slot).unwrap();
        assert_eq!(crate::paths::windows_program_root(&slot), slot);
        std::fs::write(slot.join(".arbuz-managed-slot-v1"), b"unrelated").unwrap();
        assert_eq!(crate::paths::windows_program_root(&slot), slot);
        std::fs::write(slot.join(".arbuz-managed-slot-v1"), b"ArbuzLauncher/slot/1").unwrap();
        assert_eq!(crate::paths::windows_program_root(&slot), root);
        assert_eq!(crate::paths::windows_program_root(root), root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn consumed_download_is_freed_on_early_error_but_owned_by_successful_handoff() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("d".repeat(32));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("Arbuz-Launcher-1.0.13-linux-x86_64.AppImage");
        std::fs::write(&path, "fixture").unwrap();
        let sibling = dir.join("player-note.txt");
        std::fs::write(&sibling, "keep").unwrap();
        drop(DownloadLease(Some(path.clone())));
        assert!(!path.exists() && sibling.is_file());
        std::fs::write(&path, "fixture").unwrap();
        let mut lease = DownloadLease(Some(path.clone()));
        lease.0 = None;
        drop(lease);
        assert!(path.exists());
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
