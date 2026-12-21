use crate::error::*;
use crate::paths;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

type InstallLocks = tokio::sync::Mutex<HashMap<u8, Arc<tokio::sync::Mutex<()>>>>;
static INSTALL_LOCKS: once_cell::sync::Lazy<InstallLocks> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(HashMap::new()));
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct JavaInstall {
    pub major: u8,
    pub version: String,
    pub path: String,
}

#[cfg(windows)]
const JAVA_EXES: &[&str] = &["java.exe", "javaw.exe"];
#[cfg(not(windows))]
const JAVA_EXES: &[&str] = &["java"];

/// Для опроса версии годится только консольный java: `javaw.exe` не пишет в
/// stdout/stderr, а при ошибке запуска показывает модальное окно вместо вывода.
#[cfg(windows)]
const PROBE_EXES: &[&str] = &["java.exe"];
#[cfg(not(windows))]
const PROBE_EXES: &[&str] = &["java"];

/// Настоящая ли это установка Java: рядом с каталогом `bin` лежит `lib` или
/// `release`. Отсекает шимы `Common Files\Oracle\Java\javapath`, которые лишь
/// перенаправляют запуск по записи в реестре и падают, если та устарела.
fn is_java_home(exe: &Path) -> bool {
    let Some(home) = exe.parent().and_then(|p| p.parent()) else {
        return false;
    };
    home.join("lib").is_dir() || home.join("release").is_file()
}

/// Рекурсивный поиск `bin/java` (или `bin/javaw.exe`) внутри каталога-кандидата.
fn scan_root(root: &Path, out: &mut Vec<PathBuf>, exes: &[&str]) {
    if !root.is_dir() {
        return;
    }
    for e in WalkDir::new(root)
        .max_depth(5)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if !e.file_type().is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_lowercase();
        if !exes.iter().any(|x| *x == name.as_str()) {
            continue;
        }
        let in_bin = e
            .path()
            .parent()
            .and_then(|p| p.file_name())
            .map_or(false, |n| n.to_string_lossy().eq_ignore_ascii_case("bin"));
        if in_bin && is_java_home(e.path()) {
            out.push(e.path().to_path_buf());
        }
    }
}

/// Разбор major-версии из вывода `java -version` без регулярных выражений.
fn parse_major(text: &str) -> Option<u8> {
    let idx = text.find("version \"")?;
    let rest = &text[idx + "version \"".len()..];
    let mut num = String::new();
    for ch in rest.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
        } else {
            break;
        }
    }
    if num.is_empty() {
        return None;
    }
    let parts: Vec<&str> = num.split('.').collect();
    let first: u8 = parts.first()?.parse().ok()?;
    if first == 1 {
        parts.get(1)?.parse().ok()
    } else {
        Some(first)
    }
}

/// Запуск `java -version` и разбор результата. `None` — кандидат невалиден.
async fn probe(path: &Path) -> Option<(u8, String, String)> {
    // javaw has no console output; probe its sibling java.exe instead.
    #[cfg(windows)]
    let path = if path
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("javaw.exe"))
    {
        path.with_file_name("java.exe")
    } else {
        path.to_path_buf()
    };
    let mut cmd = tokio::process::Command::new(path);
    cmd.args(["-XshowSettings:properties", "-version"])
        .kill_on_drop(true);
    // GUI-процесс без этого флага показывает на Windows мигающее окно консоли.
    crate::winproc::hide_console(&mut cmd);
    let out = tokio::time::timeout(std::time::Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let version = text
        .lines()
        .map(|l| l.trim())
        .find(|l| parse_major(l).is_some())
        .unwrap_or("")
        .to_string();
    let major = parse_major(&text)?;
    let arch = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "os.arch")?
        .1
        .trim()
        .to_ascii_lowercase();
    Some((major, version, arch))
}

// Native rules and Java selection share the same target ABI. A successful Java
// process probe is also required: architecture labels alone do not prove Rosetta works.
fn compatible_arch(vm: &str, host: &str) -> bool {
    match host {
        "x86_64" => matches!(vm, "amd64" | "x86_64" | "x64"),
        "x86" => matches!(vm, "x86" | "i386" | "i486" | "i586" | "i686"),
        "aarch64" => matches!(vm, "aarch64" | "arm64"),
        other => vm == other,
    }
}

fn other_mac_abi(target: &str, vm: &str, os: &str, host: &str) -> bool {
    os == "macos" && host == "aarch64" && match target {
        "x86_64" => compatible_arch(vm, "aarch64"),
        "aarch64" => compatible_arch(vm, "x86_64"),
        _ => false,
    }
}
fn probe_failure(path: &Path, target: &str) -> AppError {
    let extra = if target == "x86_64" && cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        ". Для Intel-библиотек этой версии Minecraft нужны Rosetta 2 и Java x86_64"
    } else { "" };
    AppError::Msg(format!("Не удалось запустить Java по пути {}{extra}", path.display()))
}
fn arch_error(actual: &str, target: &str) -> AppError {
    let extra = if target == "x86_64" && cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        " Установите Rosetta 2 и выберите Intel Java (x86_64)."
    } else { " Выберите совместимую Java." };
    AppError::Msg(format!("Архитектура Java ({actual}) не подходит: клиентские библиотеки требуют {target}.{extra}"))
}

/// Поиск всех доступных установок Java.
pub async fn detect_javas() -> Res<Vec<JavaInstall>> {
    discover_javas(None).await
}
async fn discover_javas(target: Option<&str>) -> Res<Vec<JavaInstall>> {
    let mut direct: Vec<PathBuf> = Vec::new();
    let mut roots: Vec<PathBuf> = Vec::new();

    if let Ok(h) = std::env::var("JAVA_HOME") {
        let h = h.trim();
        if !h.is_empty() {
            direct.push(PathBuf::from(h).join("bin"));
        }
    }
    if let Ok(p) = std::env::var("PATH") {
        for d in std::env::split_paths(&p) {
            direct.push(d);
        }
    }

    #[cfg(windows)]
    {
        for base in [
            "C:\\Program Files\\Java",
            "C:\\Program Files\\Eclipse Adoptium",
            "C:\\Program Files\\Microsoft",
            "C:\\Program Files\\Zulu",
        ] {
            roots.push(PathBuf::from(base));
        }
    }
    #[cfg(not(windows))]
    {
        roots.push(PathBuf::from("/usr/lib/jvm"));
        roots.push(PathBuf::from("/Library/Java/JavaVirtualMachines"));
    }

    let rt = paths::runtimes_dir();
    if let Ok(rd) = std::fs::read_dir(&rt) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if n.starts_with("java") {
                roots.push(e.path());
            }
        }
    }

    let mut cands: Vec<PathBuf> = Vec::new();
    for d in &direct {
        for n in PROBE_EXES {
            let p = d.join(n);
            if p.is_file() {
                let canon = std::fs::canonicalize(&p).unwrap_or(p);
                if is_java_home(&canon) {
                    cands.push(canon);
                }
            }
        }
    }
    for r in &roots {
        scan_root(r, &mut cands, PROBE_EXES);
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<JavaInstall> = Vec::new();
    for cand in cands {
        let canon = std::fs::canonicalize(&cand).unwrap_or(cand);
        let key = canon.to_string_lossy().to_string();
        if !seen.insert(key) {
            continue;
        }
        if let Some((major, version, arch)) = probe(&canon).await {
            let matches = match target {
                Some(required) => compatible_arch(&arch, required),
                None => compatible_arch(&arch, std::env::consts::ARCH) ||
                    (cfg!(all(target_os = "macos", target_arch = "aarch64")) && compatible_arch(&arch, "x86_64")),
            };
            if !matches { continue; }
            out.push(JavaInstall {
                major,
                version,
                path: canon.to_string_lossy().to_string(),
            });
        }
    }

    out.sort_by_key(|j| j.major);
    Ok(out)
}

/// Validate an explicitly configured executable before downloading game assets.
pub async fn verify_java(path: &Path, required: u32, target: &str) -> Res<()> {
    verify_java_for(path, required, target, false).await
}

/// A loader installer is a separate Java program. It can run with a working
/// native or Rosetta JVM on Apple Silicon; it does not load the game's natives.
pub(crate) async fn verify_installer_java(path: &Path, required: u32) -> Res<()> {
    verify_java_for(path, required, std::env::consts::ARCH, true).await
}

async fn verify_java_for(path: &Path, required: u32, target: &str, installer: bool) -> Res<()> {
    let Some((major, _, arch)) = probe(path).await else {
        return Err(probe_failure(path, target));
    };
    if !compatible_arch(&arch, target) && !(installer &&
        other_mac_abi(target, &arch, std::env::consts::OS, std::env::consts::ARCH))
    {
        return Err(arch_error(&arch, target));
    }
    if u32::from(major) < required {
        return err(format!(
            "Выбранный файл Java имеет версию {major}; игре требуется Java {required} или новее"
        ));
    }
    Ok(())
}

/// Managed runtimes follow the actual merged metadata, even if a profile
/// persisted an older numeric runtime selection before switching versions.
pub(crate) fn required_major(configured: u8, required: u32) -> Res<u8> {
    u8::try_from(required)
        .map(|major| configured.max(major))
        .map_err(|_| AppError::Msg(format!("Лаунчер не поддерживает Java {required}")))
}

#[derive(Clone, Copy)]
pub(crate) struct RuntimePlan<'a> {
    pub major: u8,
    pub minimum: u32,
    pub arch: &'a str,
}

impl<'a> RuntimePlan<'a> {
    pub(crate) fn new(configured: u8, minimum: u32, arch: &'a str) -> Res<Self> {
        Ok(Self { major: required_major(configured, minimum)?, minimum, arch })
    }
}

/// A global Java preference picks a binary, not a way to override a game's
/// required major. Incompatible generations keep their own managed runtime.
pub async fn for_profile_arch(app: &tauri::AppHandle, state: &crate::state::AppState, id: &str,
                              major: u8, lo: f32, hi: f32, target: &str) -> Res<PathBuf> {
    let path = {
        let c = state.config.lock().await;
        (c.default_java == major)
            .then(|| c.default_java_path.clone())
            .flatten()
    };
    if let Some(path) = path.filter(|s| !s.trim().is_empty()) {
        let p = PathBuf::from(path);
        if !p.is_absolute()
            || !p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| JAVA_EXES.iter().any(|e| n.eq_ignore_ascii_case(e)))
            || !is_java_home(&p)
        {
            return err("Путь к выбранной Java больше не указывает на установленную среду");
        }
        let info = probe(&p).await;
        match info {
            Some((v, _, arch)) if v == major && compatible_arch(&arch, target) => return Ok(p),
            // A working global runtime for the other macOS ABI is not an explicit
            // override. Find the right binary rather than mixing native libraries.
            Some((v, _, arch)) if v == major && other_mac_abi(target, &arch,
                std::env::consts::OS, std::env::consts::ARCH) => {},
            _ => return err(format!("Выбранная по умолчанию Java {major} недоступна или несовместима: {}. Обновите выбор в настройках.", p.display())),
        }
    }
    ensure_for_arch(app, &state.http, id, major, lo, hi, target).await.map_err(|e| {
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) && target == "x86_64" {
            AppError::Msg(format!("Для этой версии Minecraft на Apple Silicon нужны Rosetta 2 и Intel Java {major} (x86_64). Не удалось подобрать среду: {e}"))
        } else { e }
    })
}

/// Скачивание и распаковка JRE Adoptium, если нужной версии нет локально.
pub async fn ensure_java(
    app: &tauri::AppHandle,
    http: &reqwest::Client,
    progress_id: &str,
    major: u8,
    lo: f32,
    hi: f32,
) -> Res<PathBuf> {
    ensure_for_arch(app,http,progress_id,major,lo,hi,std::env::consts::ARCH).await
}

fn runtime_destination(major: u8, arch: &str, host: &str) -> PathBuf {
    if arch == host { paths::java_dir(major) }
    else { paths::runtimes_dir().join(format!("java{major}-{arch}")) }
}
async fn ensure_for_arch(app: &tauri::AppHandle, http: &reqwest::Client, progress_id: &str,
                         major: u8, lo: f32, hi: f32, target: &str) -> Res<PathBuf> {
    let lock = {
        let mut locks = INSTALL_LOCKS.lock().await;
        Arc::clone(locks.entry(major).or_default())
    };
    let _operation = lock.lock().await;
    if let Some(j) = discover_javas(Some(target)).await?.into_iter().find(|j| j.major == major) {
        return Ok(PathBuf::from(j.path));
    }

    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    };
    let arch = match target {
        "aarch64" => "aarch64",
        "x86_64" => "x64",
        "x86" => "x32",
        _ => return err("Автоустановка Java для этой архитектуры не поддерживается"),
    };

    // Сборку берём через assets API: он отдаёт ссылку вместе с sha256 и размером.
    #[derive(serde::Deserialize)]
    struct Asset {
        binary: AssetBinary,
    }
    #[derive(serde::Deserialize)]
    struct AssetBinary {
        package: AssetPackage,
    }
    #[derive(serde::Deserialize)]
    struct AssetPackage {
        link: String,
        checksum: String,
        size: u64,
    }

    let api = format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?os={os}&architecture={arch}&image_type=jre"
    );
    let assets: Vec<Asset> = http
        .get(&api)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let Some(pkg) = assets.into_iter().next().map(|a| a.binary.package) else {
        return err("Adoptium не отдал сборку JRE");
    };
    if pkg.checksum.len() != 64 || !pkg.checksum.bytes().all(|b| b.is_ascii_hexdigit()) {
        return err("Adoptium не отдал контрольную сумму JRE");
    }
    let ext = if pkg.link.ends_with(".tar.gz") {
        "tar.gz"
    } else {
        "zip"
    };

    let stage = Arc::new(paths::TempDir::new_in(&paths::runtimes_dir(), "jre")?);
    crate::http::mark_jre_stage(stage.path())?;
    let tmp = stage.path().join(format!("java{major}.{ext}"));
    crate::http::download_all(
        app,
        http,
        progress_id,
        vec![crate::http::Dl {
            url: pkg.link,
            path: tmp.clone(),
            sha1: None,
            sha256: Some(pkg.checksum.to_ascii_lowercase()),
            size: pkg.size,
        }],
        lo,
        hi,
    )
    .await?;

    let unpacked = stage.path().join("unpacked");
    tokio::fs::create_dir(&unpacked).await?;
    let unpacked_for_worker = unpacked.clone();
    let staging_for_worker = Arc::clone(&stage);
    let found = tokio::task::spawn_blocking(move || -> Res<Option<PathBuf>> {
        // If the launch is cancelled, keep this private staging directory
        // alive until the blocking extractor finishes; it cannot publish.
        let _keep_stage = staging_for_worker;
        unpack(&tmp, &unpacked_for_worker)?;
        Ok(find_java(&unpacked_for_worker))
    })
    .await??;

    let candidate =
        found.ok_or_else(|| AppError::Msg("Не удалось найти java после распаковки".into()))?;
    let Some((actual, _, arch)) = probe(&candidate).await else {
        return Err(probe_failure(&candidate, target));
    };
    if !compatible_arch(&arch, target) {
        return Err(arch_error(&arch, target));
    }
    if actual != major {
        return err(format!("Нужна Java {major}, но найдена {actual}"));
    }
    let rel = candidate
        .strip_prefix(&unpacked)
        .map_err(|_| AppError::Msg("Некорректный путь установленной Java".into()))?;
    let dest = runtime_destination(major, target, std::env::consts::ARCH);
    let previous = stage.path().join("previous");
    // No await inside this commit step: cancellation never strands the old
    // runtime between the backup and publish renames.
    let backup = match std::fs::rename(&dest, &previous) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if let Err(e) = std::fs::rename(&unpacked, &dest) {
        if backup && std::fs::rename(&previous, &dest).is_err() {
            let recovery = stage.path().to_path_buf();
            std::mem::forget(stage);
            return err(format!(
                "{e}. Прежняя Java сохранена в {}",
                recovery.display()
            ));
        }
        return Err(e.into());
    }
    Ok(dest.join(rel))
}

/// Распаковка архива по расширению: `.zip` или `.tar.gz`.
fn unpack(archive: &Path, dest: &Path) -> Res<()> {
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name.ends_with(".zip") {
        unpack_zip(archive, dest)
    } else {
        unpack_targz(archive, dest)
    }
}

fn unpack_zip(archive: &Path, dest: &Path) -> Res<()> {
    let f = std::fs::File::open(archive)?;
    let mut z = zip::ZipArchive::new(f)?;
    for i in 0..z.len() {
        let mut e = z.by_index(i)?;
        // enclosed_name защищает от выхода за пределы dest (в том числе через `..`).
        let Some(rel) = e.enclosed_name() else {
            continue;
        };
        let out = dest.join(rel);
        if e.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut w = std::fs::File::create(&out)?;
            std::io::copy(&mut e, &mut w)?;
        }
    }
    Ok(())
}

fn unpack_targz(archive: &Path, dest: &Path) -> Res<()> {
    let f = std::fs::File::open(archive)?;
    let gz = flate2::read::GzDecoder::new(f);
    let mut ar = tar::Archive::new(gz);
    ar.unpack(dest)?;
    Ok(())
}

/// Первый `bin/java` или `bin/javaw.exe` внутри распакованного JRE.
fn find_java(root: &Path) -> Option<PathBuf> {
    let mut fallback: Option<PathBuf> = None;
    for e in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        if !e.file_type().is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_lowercase();
        if !JAVA_EXES.iter().any(|x| *x == name.as_str()) {
            continue;
        }
        let in_bin = e
            .path()
            .parent()
            .and_then(|p| p.file_name())
            .map_or(false, |n| n.to_string_lossy().eq_ignore_ascii_case("bin"));
        if !in_bin {
            continue;
        }
        // Предпочитаем консольный java, javaw — запасной вариант.
        if name != "javaw.exe" {
            return Some(e.path().to_path_buf());
        }
        if fallback.is_none() {
            fallback = Some(e.path().to_path_buf());
        }
    }
    fallback
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    #[test]
    fn version_strings() {
        assert_eq!(parse_major("java version \"1.8.0_312\""), Some(8));
        assert_eq!(parse_major("openjdk version \"21.0.6\""), Some(21));
        assert_eq!(parse_major("openjdk version \"25-ea\""), Some(25));
        assert_eq!(parse_major("not java"), None);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn probe_checks_status_and_both_streams() {
        use std::os::unix::fs::PermissionsExt;
        let p = std::env::temp_dir().join(format!("arbuz-probe-test-{}", std::process::id()));
        std::fs::write(
            &p,
            "#!/bin/sh\necho '    os.arch = amd64' >&2\necho 'openjdk version \"21.0.6\"'\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(probe(&p).await.unwrap().0, 21);
        assert!(verify_java(&p,17,"x86_64").await.is_ok());
        assert!(verify_java(&p,17,"aarch64").await.is_err());
        assert!(verify_java(&p,25,"x86_64").await.is_err());
        std::fs::write(&p, "#!/bin/sh\necho 'openjdk version \"21.0.6\"'\nexit 1\n").unwrap();
        assert!(probe(&p).await.is_none());
        assert!(verify_java(&p,17,"x86_64").await.is_err());
        std::fs::remove_file(p).unwrap();
    }
}

#[cfg(test)]
mod arch_tests {
    #[test]
    fn jvm_arch_is_not_assumed_from_executable_name() {
        assert!(super::compatible_arch("amd64", "x86_64"));
        assert!(!super::compatible_arch("x86_64", "aarch64"));
        assert!(super::compatible_arch("arm64", "aarch64"));
        assert!(!super::compatible_arch("x86", "x86_64"));
        assert!(super::other_mac_abi("aarch64","amd64","macos","aarch64"));
        assert!(super::other_mac_abi("x86_64","arm64","macos","aarch64"));
        assert!(!super::other_mac_abi("x86_64","arm64","linux","aarch64"));
        assert!(!super::other_mac_abi("aarch64","i686","macos","aarch64"));
        assert_ne!(super::runtime_destination(17,"x86_64","aarch64"),
                   super::runtime_destination(17,"aarch64","aarch64"));
    }
}
