//! Установка модовых загрузчиков (ТЗ §7.6).
//!
//! Fabric и Quilt отдают готовый `profile/json` с полем `inheritsFrom`; его
//! достаточно положить в `shared/versions/<id>/<id>.json`, а слияние с vanilla
//! сделает `mojang::versions::merged`.
//!
//! Forge и NeoForge ставятся своим installer'ом с флагом `--installClient`;
//! выходные файлы проверяются в staging и публикуются после успешной установки.

pub mod fabric;
pub mod forge;
pub mod neoforge;
pub mod quilt;

use crate::error::*;
use crate::models::{Instance, Loader};
use crate::state::AppState;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

static FORGE_INSTALL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Версия загрузчика. Поле `stable` есть только у Fabric.
#[derive(Clone)]
pub struct LoaderVersion {
    pub version: String,
    pub stable: bool,
}

/// Итог установки: id профиля в `shared/versions/` и выбранная версия загрузчика.
pub struct Installed {
    pub profile_id: String,
    pub loader_version: String,
}

/// Список версий загрузчика для пары (mc, loader), от новых к старым.
/// Для Vanilla — пустой список.
pub async fn versions(http: &reqwest::Client, loader: Loader, mc: &str) -> Res<Vec<LoaderVersion>> {
    match loader {
        Loader::Vanilla => Ok(Vec::new()),
        Loader::Fabric => fabric::versions(http, mc).await,
        Loader::Quilt => quilt::versions(http, mc).await,
        Loader::Forge => forge::versions(http, mc).await,
        Loader::Neoforge => neoforge::versions(http, mc).await,
    }
}

async fn cancellable<T>(
    kill: &mut oneshot::Receiver<()>,
    work: impl std::future::Future<Output = Res<T>>,
) -> Res<Option<T>> {
    tokio::select! {
        biased;
        _ = &mut *kill => Ok(None),
        value = work => value.map(Some),
    }
}

macro_rules! step {
    ($kill:expr, $work:expr) => {
        match cancellable($kill, $work).await? {
            Some(out) => out,
            None => return Ok(None),
        }
    };
}

/// Resolve a loader. A pinned version with a complete local profile does not
/// depend on the upstream version list (or that provider being online).
pub async fn install(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    inst: &Instance,
    java_major: u8,
    lo: f32,
    hi: f32,
    kill: &mut oneshot::Receiver<()>,
) -> Res<Option<Installed>> {
    let mc = inst.mc_version.as_str();
    let chosen = match inst
        .loader_version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(v) => v.to_string(),
        None => {
            let list = step!(kill, versions(&state.http, inst.loader, mc));
            list.iter()
                .find(|v| v.stable)
                .or_else(|| list.first())
                .map(|v| v.version.clone())
                .ok_or_else(|| {
                    AppError::Msg(format!("Для Minecraft {mc} нет {}", inst.loader.label()))
                })?
        }
    };
    if !crate::mojang::versions::valid_metadata_id(mc)
        || !crate::mojang::versions::valid_metadata_id(&chosen)
    {
        return err("Некорректная версия загрузчика");
    }

    let profile = match inst.loader {
        Loader::Fabric | Loader::Quilt => {
            let kind = if matches!(inst.loader, Loader::Fabric) {
                "fabric"
            } else {
                "quilt"
            };
            let known = format!("{kind}-loader-{chosen}-{mc}");
            if valid_cached_profile(
                &crate::paths::versions_dir(),
                &crate::paths::libraries_dir(),
                &known,
                mc,
            ) {
                Some(known)
            } else if matches!(inst.loader, Loader::Fabric) {
                cancellable(kill, fabric::install(&state.http, mc, &chosen)).await?
            } else {
                cancellable(kill, quilt::install(&state.http, mc, &chosen)).await?
            }
        }
        Loader::Forge => {
            forge::install(app, state, id, inst, &chosen, java_major, lo, hi, kill).await?
        }
        Loader::Neoforge => {
            neoforge::install(app, state, id, inst, &chosen, java_major, lo, hi, kill).await?
        }
        Loader::Vanilla => return err("У ванильного профиля нет загрузчика"),
    };
    Ok(profile.map(|profile_id| Installed {
        profile_id,
        loader_version: chosen,
    }))
}

/// Сохраняет profile.json загрузчика атомарно.
pub(crate) async fn save_profile(text: &str) -> Res<String> {
    let value: serde_json::Value = serde_json::from_str(text)?;
    let profile: crate::mojang::versions::VersionJson = serde_json::from_value(value.clone())?;
    if !crate::mojang::versions::valid_metadata_id(&profile.id)
        || profile.main_class.as_deref().map_or(true, str::is_empty)
    {
        return err("Некорректный профиль загрузчика");
    }
    crate::store::write_json_atomic(&crate::paths::version_json(&profile.id), &value).await?;
    Ok(profile.id)
}

/// Vanilla client jar нужен installer'у до начала установки.
async fn ensure_client_jar(http: &reqwest::Client, mc: &str) -> Res<()> {
    let vj = crate::mojang::versions::fetch_json(http, mc).await?;
    let Some(c) = vj.downloads.as_ref().and_then(|d| d.client.as_ref()) else {
        return Ok(());
    };
    crate::http::download_file(
        http,
        &crate::http::Dl {
            url: c.url.clone(),
            path: crate::paths::version_jar(mc),
            sha1: c.sha1.clone(),
            sha256: None,
            size: c.size,
        },
    )
    .await
}

/// Java для установки загрузчика. Основной конвейер уже проверил явный путь.
async fn installer_java(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    inst: &Instance,
    java_major: u8,
    lo: f32,
    hi: f32,
) -> Res<PathBuf> {
    if let Some(p) = inst
        .java_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        return Ok(PathBuf::from(p));
    }
    crate::java::ensure_java(app, &state.http, id, java_major, lo, hi).await
}

/// Old Forge uses several names. Check both separators to avoid matching a
/// version suffix, and never identify NeoForge as Forge by substring alone.
fn matches_tag(dir: &str, tag: &str, word: &str) -> bool {
    let d = dir.to_ascii_lowercase();
    let t = tag.to_ascii_lowercase();
    if t.is_empty() || !d.contains(word) || (word == "forge" && d.contains("neoforge")) {
        return false;
    }
    d.match_indices(&t).any(|(i, _)| {
        // A legacy directory can say `Forge10.13.4.1614`.
        let prefix = &d[..i];
        (prefix.ends_with(word)
            || prefix
                .chars()
                .next_back()
                .map_or(true, |c| !c.is_ascii_alphanumeric()))
            && d[i + t.len()..]
                .chars()
                .next()
                .map_or(true, |c| !c.is_ascii_alphanumeric() && c != '.')
    })
}

fn valid_cached_profile(versions: &Path, libraries: &Path, id: &str, mc: &str) -> bool {
    use crate::mojang::{rules, versions as mojang};
    if id == mc || !mojang::valid_metadata_id(id) {
        return false;
    }
    let Ok(bytes) = std::fs::read(versions.join(id).join(format!("{id}.json"))) else {
        return false;
    };
    let Ok(profile) = serde_json::from_slice::<mojang::VersionJson>(&bytes) else {
        return false;
    };
    if profile.id != id
        || profile.inherits_from.as_deref() != Some(mc)
        || profile.main_class.as_deref().map_or(true, str::is_empty)
        || profile.libraries.is_empty()
    {
        return false;
    }
    profile
        .libraries
        .iter()
        .filter(|lib| rules::allowed(&lib.rules, &Default::default()))
        .all(|lib| {
            let Some(art) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) else {
                return true;
            };
            if !art.url.is_empty() {
                return true;
            }
            // Installer-produced libraries have no remote URL; validate them
            // locally before calling this profile an offline cache hit.
            let rel = if let Some(raw) = &art.path {
                crate::content::safe_rel(raw)
            } else {
                rules::maven_path(&lib.name).and_then(|raw| crate::content::safe_rel(&raw))
            };
            let Some(rel) = rel else {
                return false;
            };
            let path = libraries.join(rel);
            let Ok(meta) = path.metadata() else {
                return false;
            };
            if !meta.is_file() || meta.len() == 0 || (art.size > 0 && art.size != meta.len()) {
                return false;
            }
            if let Some(expected) = &art.sha1 {
                use sha1::Digest;
                use std::io::Read;
                let Ok(mut f) = std::fs::File::open(&path) else {
                    return false;
                };
                let mut h = sha1::Sha1::new();
                let mut buf = [0u8; 65536];
                loop {
                    match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => h.update(&buf[..n]),
                        Err(_) => return false,
                    }
                }
                return hex::encode(h.finalize()).eq_ignore_ascii_case(expected);
            }
            art.size > 0
        })
}

fn find_exact(
    versions: &Path,
    libraries: &Path,
    mc: &str,
    tag: &str,
    word: &str,
) -> Res<Option<String>> {
    let entries = match std::fs::read_dir(versions) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().to_string();
        if matches_tag(&id, tag, word) && valid_cached_profile(versions, libraries, &id, mc) {
            ids.push(id);
        }
    }
    match ids.len() {
        0 => Ok(None),
        1 => Ok(ids.pop()),
        _ => err(format!(
            "Найдено несколько профилей {word} {tag} для Minecraft {mc}"
        )),
    }
}

fn publish_install(work: &Path, profile: &str) -> Res<()> {
    let artifacts = work.join("libraries");
    if artifacts.is_dir() {
        for entry in walkdir::WalkDir::new(&artifacts).min_depth(1) {
            let entry = entry.map_err(|e| AppError::Msg(e.to_string()))?;
            if entry.file_type().is_dir() {
                continue;
            }
            if !entry.file_type().is_file() {
                return err("Некорректный файл установленной библиотеки");
            }
            let rel = entry
                .path()
                .strip_prefix(&artifacts)
                .map_err(|e| AppError::Msg(e.to_string()))?;
            let dest = crate::paths::libraries_dir().join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(entry.path(), dest)?;
        }
    }
    let dest = crate::paths::version_dir(profile);
    let next = work.join("versions").join(profile);
    let previous = crate::paths::versions_dir()
        .join(format!(".arbuz-previous-{}", uuid::Uuid::new_v4().simple()));
    // Existing partial profiles must not mask a successful reinstall.
    let backed_up = match std::fs::rename(&dest, &previous) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if let Err(e) = std::fs::rename(&next, &dest) {
        if backed_up && std::fs::rename(&previous, &dest).is_err() {
            return err(format!(
                "{e}. Прежний профиль загрузчика сохранён в {}",
                previous.display()
            ));
        }
        return Err(e.into());
    }
    if backed_up {
        let _ = std::fs::remove_dir_all(&previous);
    }
    Ok(())
}

fn installer_error(log: &Path, fallback: String) -> String {
    use std::io::{Read, Seek};
    let Ok(f) = std::fs::File::open(log) else {
        return fallback;
    };
    let mut r = std::io::BufReader::new(f);
    if let Ok(n) = r.seek(std::io::SeekFrom::End(0)) {
        let _ = r.seek(std::io::SeekFrom::Start(n.saturating_sub(8192)));
    }
    let mut buf = Vec::new();
    let _ = r.take(8192).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .next_back()
        .map(str::to_string)
        .unwrap_or(fallback)
}

async fn wait_installer(
    child: &mut tokio::process::Child,
    kill: &mut oneshot::Receiver<()>,
) -> Res<Option<std::process::ExitStatus>> {
    let status = tokio::select! {
        biased;
        _ = &mut *kill => None,
        status = child.wait() => Some(status?),
    };
    if status.is_none() {
        let stopped = child.start_kill();
        // If it exited in the meantime, wait still succeeds. The install guard
        // stays held until the child is actually reaped, regardless of Stop.
        if let Err(wait_error) = child.wait().await {
            stopped?;
            return Err(wait_error.into());
        }
    }
    Ok(status)
}

/// Prepare an isolated launcher directory, await the exact installer process,
/// and publish only verified output for this MC+loader pair.
pub(crate) async fn install_with_installer(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    inst: &Instance,
    url: String,
    jar_name: String,
    tag: String,
    label: &str,
    java_major: u8,
    lo: f32,
    hi: f32,
    kill: &mut oneshot::Receiver<()>,
) -> Res<Option<String>> {
    use std::process::Stdio;
    let word = label.to_ascii_lowercase();
    let mc = inst.mc_version.as_str();
    let _operation = tokio::select! {
        biased;
        _ = &mut *kill => return Ok(None),
        operation = FORGE_INSTALL_LOCK.lock() => operation,
    };
    if let Some(name) = find_exact(
        &crate::paths::versions_dir(),
        &crate::paths::libraries_dir(),
        mc,
        &tag,
        &word,
    )? {
        return Ok(Some(name));
    }

    step!(kill, ensure_client_jar(&state.http, mc));
    let java = step!(
        kill,
        installer_java(app, state, id, inst, java_major, lo, hi)
    );
    let jar = crate::paths::installers_dir().join(&jar_name);
    let sha1 = step!(kill, async {
        crate::http::fetch_sha1(&state.http, &url)
            .await
            .ok_or_else(|| {
                AppError::Msg("Не удалось получить контрольную сумму установщика".into())
            })
    });
    step!(
        kill,
        crate::http::download_file(
            &state.http,
            &crate::http::Dl {
                url,
                path: jar.clone(),
                sha1: Some(sha1),
                sha256: None,
                size: 0,
            }
        )
    );

    let stage = crate::paths::TempDir::new_in(&crate::paths::shared_dir(), "installer")?;
    let work = stage.path();
    let base = work.join("versions").join(mc);
    tokio::fs::create_dir_all(&base).await?;
    tokio::fs::write(work.join("launcher_profiles.json"), b"{\"profiles\":{}}").await?;
    tokio::fs::copy(
        crate::paths::version_json(mc),
        base.join(format!("{mc}.json")),
    )
    .await?;
    tokio::fs::copy(
        crate::paths::version_jar(mc),
        base.join(format!("{mc}.jar")),
    )
    .await?;

    if !matches!(kill.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(None);
    }
    let log_path = work.join("installer.log");
    let log = std::fs::File::create(&log_path)?;
    let mut cmd = tokio::process::Command::new(&java);
    cmd.arg("-jar")
        .arg(&jar)
        .arg("--installClient")
        .arg(work)
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .kill_on_drop(true);
    crate::winproc::hide_console(&mut cmd);
    let mut child = cmd.spawn()?;
    let Some(status) = wait_installer(&mut child, kill).await? else {
        return Ok(None);
    };
    if !status.success() {
        return err(format!(
            "Установщик {label} завершился с ошибкой: {}",
            installer_error(&log_path, status.to_string())
        ));
    }
    let Some(profile) = find_exact(
        &work.join("versions"),
        &work.join("libraries"),
        mc,
        &tag,
        &word,
    )?
    else {
        return err(format!(
            "Установщик {label} не создал проверенный профиль {tag} для Minecraft {mc}"
        ));
    };
    if crate::mojang::versions::custom_ids()
        .await
        .iter()
        .any(|id| id == &profile)
    {
        return err("Профиль загрузчика совпадает по имени с пользовательской версией Minecraft");
    }
    if !matches!(kill.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(None);
    }
    publish_install(work, &profile)?;
    let _ = app.emit(
        "progress",
        crate::http::Progress {
            id: id.to_string(),
            pct: hi,
        },
    );
    Ok(Some(profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_reaps_installer_child() {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (stop, mut kill) = oneshot::channel();
        stop.send(()).unwrap();
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            wait_installer(&mut child, &mut kill),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(status.is_none());
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn installer_id_matches_exact_loader_and_numeric_token() {
        assert!(matches_tag(
            "1.7.10-Forge10.13.4.1614",
            "10.13.4.1614",
            "forge"
        ));
        assert!(matches_tag("1.20.1-forge-47.2.0", "47.2.0", "forge"));
        assert!(!matches_tag("1.20.1-forge-147.2.0", "47.2.0", "forge"));
        assert!(!matches_tag("1.20.1-forge-47.2.0.1", "47.2.0", "forge"));
        assert!(!matches_tag("neoforge-47.2.0", "47.2.0", "forge"));
    }
}
