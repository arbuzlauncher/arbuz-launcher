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
mod installed_files;
mod publish;
pub mod quilt;

use crate::error::*;
use crate::java::RuntimePlan;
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
    type Cache =
        std::collections::BTreeMap<(String, String), (std::time::Instant, Vec<LoaderVersion>)>;
    static LISTS: once_cell::sync::Lazy<tokio::sync::Mutex<Cache>> =
        once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(Cache::new()));
    let key = (loader.label().to_owned(), mc.to_owned());
    if let Some((at, list)) = LISTS.lock().await.get(&key) {
        if at.elapsed() < std::time::Duration::from_secs(3600) {
            return Ok(list.clone());
        }
    }
    let list = match loader {
        Loader::Vanilla => Ok(Vec::new()),
        Loader::Fabric => fabric::versions(http, mc).await,
        Loader::Quilt => quilt::versions(http, mc).await,
        Loader::Forge => forge::versions(http, mc).await,
        Loader::Neoforge => neoforge::versions(http, mc).await,
    }?;
    let mut saved = LISTS.lock().await;
    if saved.len() >= 64 && !saved.contains_key(&key) {
        if let Some(k) = saved
            .iter()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(k, _)| k.clone())
        {
            saved.remove(&k);
        }
    }
    saved.insert(key, (std::time::Instant::now(), list.clone()));
    Ok(list)
}

pub(crate) fn pin_matches(loader: Loader, mc: &str, pin: &str, choices: &[LoaderVersion]) -> bool {
    choices.iter().any(|v| {
        v.version == pin
            || ((loader == Loader::Forge || (loader == Loader::Neoforge && mc == "1.20.1"))
                && v.version.strip_prefix(&format!("{mc}-")) == Some(pin))
    })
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
    runtime: RuntimePlan<'_>,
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
                .or_else(|| if matches!(inst.loader, Loader::Neoforge) { None } else { list.first() })
                .map(|v| v.version.clone())
                .ok_or_else(|| {
                    if !list.is_empty() {
                        AppError::Msg(format!("Для Minecraft {mc} есть только предварительные версии {}; выберите одну в настройках профиля", inst.loader.label()))
                    } else { AppError::Msg(format!("Для Minecraft {mc} нет {}", inst.loader.label())) }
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
                runtime.arch,
            ) {
                Some(known)
            } else if matches!(inst.loader, Loader::Fabric) {
                cancellable(kill, fabric::install(&state.http, mc, &chosen)).await?
            } else {
                cancellable(kill, quilt::install(&state.http, mc, &chosen)).await?
            }
        }
        Loader::Forge => {
            forge::install(app, state, id, inst, &chosen, runtime, lo, hi, kill).await?
        }
        Loader::Neoforge => {
            neoforge::install(app, state, id, inst, &chosen, runtime, lo, hi, kill).await?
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
            path: crate::mojang::versions::location(http, mc).await?.jar(),
            sha1: c.sha1.clone(),
            sha256: None,
            size: c.size,
        },
    )
    .await
}

/// Java для установщика выбирается, только если нужного профиля ещё нет.
async fn installer_java(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    inst: &Instance,
    runtime: RuntimePlan<'_>,
    lo: f32,
    hi: f32,
) -> Res<PathBuf> {
    if let Some(p) = inst
        .java_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let path = PathBuf::from(p);
        crate::java::verify_installer_java(&path, runtime.minimum).await?;
        return Ok(path);
    }
    crate::java::for_profile_arch(app, state, id, runtime.major, lo, hi, runtime.arch).await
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

fn valid_cached_profile(versions: &Path, libraries: &Path, id: &str, mc: &str, game_arch: &str) -> bool {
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
        .filter(|lib| rules::allowed_for(&lib.rules, &Default::default(), game_arch) && rules::native_classifier_for(&lib.name, game_arch))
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

// The LaunchWrapper-era Forge installations (through 1.12.x) publish the
// runtime in the version/profile classpath; they have no modern client receipt.
fn needs_processor_receipt(is_neo: bool, mc: &str) -> bool {
    is_neo || !matches!(mc.strip_prefix("1.").and_then(|v|v.split('.').next()).and_then(|v|v.parse::<u32>().ok()), Some(0..=12))
}

fn find_exact(
    versions: &Path,
    libraries: &Path,
    mc: &str,
    tag: &str,
    word: &str,
    processor_installer: Option<&Path>,
    game_arch: &str,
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
        if !matches_tag(&id, tag, word) || !valid_cached_profile(versions, libraries, &id, mc, game_arch) { continue; }
        if let Some(installer) = processor_installer {
            if !installed_files::cache_ok(&versions.join(&id), libraries, installer) { continue; }
        }
        ids.push(id);
    }
    match ids.len() {
        0 => Ok(None),
        1 => Ok(ids.pop()),
        _ => err(format!(
            "Найдено несколько профилей {word} {tag} для Minecraft {mc}"
        )),
    }
}

fn namespace_legacy_neo(versions: &Path, orig: &str, tag: &str) -> Res<String> {
    let name = format!("neoforge-{tag}");
    if !crate::mojang::versions::valid_metadata_id(&name) { return err("Некорректная версия NeoForge"); }
    let old = versions.join(orig);
    let old_json = old.join(format!("{orig}.json"));
    let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&old_json)?)?;
    json["id"] = name.clone().into();
    std::fs::write(old.join(format!("{name}.json")), serde_json::to_vec(&json)?)?;
    std::fs::remove_file(old_json)?;
    let old_jar = old.join(format!("{orig}.jar"));
    if old_jar.is_file() { std::fs::rename(old_jar, old.join(format!("{name}.jar")))?; }
    std::fs::rename(old, versions.join(&name))?;
    Ok(name)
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
    runtime: RuntimePlan<'_>,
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
    let jar = crate::paths::installers_dir().join(&jar_name);
    let is_neo = inst.loader == Loader::Neoforge;
    let legacy_neo = is_neo && mc == "1.20.1";
    let want_receipt = needs_processor_receipt(is_neo,mc);
    if let Some(name) = find_exact(
        &crate::paths::versions_dir(),
        &crate::paths::libraries_dir(),
        mc,
        &tag,
        &word,
        want_receipt.then_some(jar.as_path()),
        runtime.arch,
    )? {
        return Ok(Some(name));
    }

    let java = step!(
        kill,
        installer_java(app, state, id, inst, runtime, lo, hi)
    );
    step!(kill, ensure_client_jar(&state.http, mc));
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
    let base_loc = step!(kill, crate::mojang::versions::location(&state.http, mc));
    tokio::fs::copy(base_loc.json(), base.join(format!("{mc}.json"))).await?;
    tokio::fs::copy(base_loc.jar(), base.join(format!("{mc}.jar"))).await?;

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
        if legacy_neo { tag.strip_prefix("1.20.1-").unwrap_or(&tag) } else { &tag },
        if legacy_neo { "forge" } else { &word },
        None, // newly completed installer in an initially empty staging directory
        runtime.arch,
    )?
    else {
        return err(format!(
            "Установщик {label} не создал проверенный профиль {tag} для Minecraft {mc}"
        ));
    };
    // The 1.20.1 fork writes a Forge-branded profile. Use a distinct local ID so
    // vanilla Forge and NeoForge with the same loader number can coexist.
    let profile = if legacy_neo {
        namespace_legacy_neo(&work.join("versions"), &profile, &tag)?
    } else { profile };
    if want_receipt {
        installed_files::write_receipt(&work.join("versions").join(&profile), &work.join("libraries"), &jar)?;
    }
    if crate::mojang::versions::custom_ids()
        .await
        .iter()
        .any(|id| id.strip_prefix("local~").unwrap_or(id) == profile)
    {
        return err("Профиль загрузчика совпадает по имени с пользовательской версией Minecraft");
    }
    if !matches!(kill.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(None);
    }
    publish::install(work, &profile, &crate::paths::versions_dir(), &crate::paths::libraries_dir())?;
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
    fn foreign_pin_rejected_but_legacy_forge_spelling_accepted() {
        let available = [LoaderVersion {
            version: "1.21.1-52.0.8".into(),
            stable: true,
        }];
        assert!(pin_matches(Loader::Forge, "1.21.1", "52.0.8", &available));
        assert!(pin_matches(
            Loader::Forge,
            "1.21.1",
            "1.21.1-52.0.8",
            &available
        ));
        assert!(!pin_matches(Loader::Forge, "1.21.1", "0.16.14", &available));
        assert!(!pin_matches(Loader::Fabric, "1.21.1", "52.0.8", &available));
    }
    #[test]
    fn old_neoforge_profile_stays_separate_from_forge() {
        let temp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "neo-namespace").unwrap();
        let versions = temp.path(); let orig = "1.20.1-forge-47.1.106"; let full = "1.20.1-47.1.106";
        let v = versions.join(orig); std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join(format!("{orig}.json")), format!(r#"{{"id":"{orig}","inheritsFrom":"1.20.1"}}"#)).unwrap();
        assert!(matches_tag(orig, "47.1.106", "forge"));
        let new_id=namespace_legacy_neo(versions,orig,full).unwrap();
        assert!(matches_tag(&new_id,full,"neoforge"));
        assert!(!matches_tag(&new_id,"47.1.106","forge"));
        let new_json:serde_json::Value=serde_json::from_slice(&std::fs::read(versions.join(&new_id).join(format!("{new_id}.json"))).unwrap()).unwrap();
        assert_eq!(new_json["id"],new_id); assert_eq!(new_json["inheritsFrom"],"1.20.1");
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
