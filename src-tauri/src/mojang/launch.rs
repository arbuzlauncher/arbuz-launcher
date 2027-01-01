use crate::error::{err, AppError, Res};
use crate::http::{download_all, Dl, Progress};
use crate::models::{Account, AccountKind, Instance, Loader};
use crate::state::AppState;
use crate::{paths, store};
use futures_util::{stream, StreamExt, TryStreamExt};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tauri::{AppHandle, Emitter};

#[derive(Clone, serde::Serialize)]
pub struct GameLog {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<u64>,
    pub line: String,
}

#[derive(Clone, serde::Serialize)]
struct GameLogBatch<'a> {
    id: &'a str,
    session: u64,
    lines: &'a [String],
}

/// Процесс игры запущен. Отдельное событие: кнопка «Остановить» не должна
/// зависеть от того, успела ли игра что-то написать в stdout.
#[derive(Clone, serde::Serialize)]
pub struct GameStart {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<u64>,
}

#[derive(Clone, serde::Serialize)]
pub struct GameExit {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<u64>,
    pub code: Option<i32>,
}

#[cfg(test)]
mod session_event_tests {
    use super::*;
    use serde_json::{json, to_value};

    #[test]
    fn lifecycle_events_echo_the_request_session_without_changing_legacy_payloads() {
        let session = Some(42);
        assert_eq!(
            to_value(GameStart { id: "profile".into(), session }).unwrap(),
            json!({"id":"profile", "session":42}),
        );
        assert_eq!(
            to_value(GameLog { id: "profile".into(), session, line: "fixture".into() }).unwrap(),
            json!({"id":"profile", "session":42, "line":"fixture"}),
        );
        assert_eq!(
            to_value(GameLogBatch { id: "profile", session: 42, lines: &["one".into(), "two".into()] }).unwrap(),
            json!({"id":"profile", "session":42, "lines":["one", "two"]}),
        );
        assert_eq!(
            to_value(GameExit { id: "profile".into(), session, code: Some(0) }).unwrap(),
            json!({"id":"profile", "session":42, "code":0}),
        );
        assert_eq!(
            to_value(GameExit { id: "profile".into(), session: None, code: None }).unwrap(),
            json!({"id":"profile", "code":null}),
        );
    }
}

/// Результат конвейера запуска: игра завершилась либо пользователь нажал «Остановить».
enum Outcome {
    Done(Option<i32>),
    Cancelled,
}

fn natural_exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    // A natural Unix signal exit isn't a Stop request. Keep the existing
    // numeric IPC contract and use the conventional shell status (128 + signal).
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

async fn wait_for_game(
    child: &mut tokio::process::Child,
    kill_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Option<std::io::Result<std::process::ExitStatus>> {
    tokio::select! {
        biased;
        result = child.wait() => Some(result),
        // A Stop arriving after natural termination cannot undo the exit.
        // Check once more if the child exited between polling the two arms.
        _ = &mut *kill_rx => child.try_wait().transpose(),
    }
}

/// Обёртка шага конвейера: ждём либо результат, либо сигнал остановки.
async fn step<T>(
    fut: impl std::future::Future<Output = Res<T>>,
    kill_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Option<Res<T>> {
    tokio::select! {
        biased;
        _ = &mut *kill_rx => None,
        r = fut => Some(r),
    }
}

/// Выполняет шаг; при остановке возвращает `Outcome::Cancelled` из конвейера.
macro_rules! step_or_cancel {
    ($kill:expr, $fut:expr) => {
        match step($fut, $kill).await {
            Some(r) => r?,
            None => return Ok(Outcome::Cancelled),
        }
    };
}

/// Ключ дедупликации classpath: `group:artifact[:classifier]`.
fn cp_key(name: &str) -> String {
    let (coord, ext) = name.split_once('@').unwrap_or((name, "jar"));
    let p: Vec<&str> = coord.split(':').collect();
    let mut key = if p.len() >= 4 {
        format!("{}:{}:{}", p[0], p[1], p[3])
    } else if p.len() >= 2 {
        format!("{}:{}", p[0], p[1])
    } else {
        return name.to_string();
    };
    if ext != "jar" { key.push('@'); key.push_str(ext); }
    key
}

struct LegacyNative {
    item: Dl,
    repo_checksum: bool,
    excludes: Vec<String>,
}

// Mojang's "natives" map and the Maven-coordinate-only variant both select
// classifier JARs to extract (not classpath entries). Child metadata comes
// first. An entry not applicable to this OS must not shadow a parent's entry.
fn legacy_native_plan(
    libs: &[super::versions::Library], root: &Path, os: &str, arch: &str,
    allowed: impl Fn(&super::versions::Library) -> bool,
) -> Res<Vec<LegacyNative>> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for lib in libs {
        let Some(template) = lib.natives.as_ref().and_then(|n| n.get(os)) else { continue; };
        if !allowed(lib) || seen.contains(&cp_key(&lib.name)) { continue; }
        let classifier = template.replace("${arch}", match arch { "x86" => "32", "aarch64" => "arm64", _ => "64" });
        let (base, ext) = lib.name.split_once('@').unwrap_or((&lib.name, "jar"));
        if base.split(':').count() != 3 || ext != "jar" { return err("Некорректное имя нативной библиотеки"); }
        let qualified = format!("{base}:{classifier}");
        let (path, url, sha1, size, repo_checksum) =
            if let Some(classes) = lib.downloads.as_ref().and_then(|d| d.classifiers.as_ref()) {
                let Some(art) = classes.get(&classifier) else { continue; };
                let rel = lib_rel(art.path.as_ref(), &qualified).ok_or_else(||
                    AppError::Msg("Некорректный путь нативной библиотеки".into()))?;
                (root.join(rel), art.url.clone(), art.sha1.clone(), art.size, false)
            } else {
                let rel = lib_rel(None, &qualified).ok_or_else(|| AppError::Msg("Некорректный classifier нативной библиотеки".into()))?;
                let url = legacy_maven_url(&qualified, &rel, lib.url.as_deref())?;
                (root.join(rel), url, None, 0, true)
            };
        seen.insert(cp_key(&lib.name));
        result.push(LegacyNative {
            item: Dl { path, url, sha1, sha256: None, size }, repo_checksum,
            excludes: lib.extract.as_ref().map(|e| e.exclude.clone()).unwrap_or_default(),
        });
    }
    Ok(result)
}

// The merger puts child rows first. Select *ordinary* artifacts once for
// both downloading and the JVM; never resolve a superseded parent's checksum.
fn ordinary_library_plan(
    libs: &[super::versions::Library], root: &Path, arch: &str,
    allowed: impl Fn(&super::versions::Library) -> bool,
) -> Res<Vec<(Dl, bool)>> {
    let mut seen = HashSet::new();
    let mut plan = Vec::new();
    for lib in libs {
        if !allowed(lib) || !super::rules::native_classifier_for(&lib.name, arch) { continue; }
        let artifact = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref());
        // A native-only/inapplicable child must not suppress a parent's main artifact.
        if artifact.is_none() && (lib.natives.is_some() || (lib.downloads.is_some() && lib.url.is_none())) {
            continue;
        }
        if !seen.insert(cp_key(&lib.name)) { continue; }
        let rel = lib_rel(artifact.and_then(|a| a.path.as_ref()), &lib.name)
            .ok_or_else(|| AppError::Msg("Некорректный путь библиотеки в профиле версии".into()))?;
        let (url, sha1, size, repo_checksum) = match artifact {
            Some(art) => (art.url.clone(), art.sha1.clone(), art.size, false),
            None => (legacy_maven_url(&lib.name, &rel, lib.url.as_deref())?, None, 0, true),
        };
        plan.push((Dl { url, path: root.join(rel), sha1, sha256: None, size }, repo_checksum));
    }
    Ok(plan)
}

/// Разбивает строку JVM-аргументов по пробелам, учитывая двойные кавычки.
pub(super) fn split_args(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut has = false;
    for c in s.chars() {
        match c {
            '"' => {
                in_quote = !in_quote;
                has = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

fn version_game_args(vj: &super::versions::VersionJson, feats: &HashMap<&str,bool>, vars: &HashMap<&str,String>, arch: &str) -> Vec<String> {
    let list = if let Some(a) = vj.arguments.as_ref().filter(|a| !a.game.is_empty()) {
        super::rules::flat_for(&a.game, feats, arch)
    } else { vj.minecraft_arguments.as_deref().map(split_args).unwrap_or_default() };
    list.iter().map(|arg| super::rules::subst(arg, vars)).collect()
}

fn version_jvm_args(vj: &super::versions::VersionJson, feats: &HashMap<&str,bool>, vars: &HashMap<&str,String>, arch: &str) -> Vec<String> {
    let mut list = vj.arguments.as_ref().map(|a| super::rules::flat_for(&a.jvm, feats, arch)).unwrap_or_default();
    if !list.iter().any(|a| a.starts_with("-Djava.library.path=")) {
        list.push("-Djava.library.path=${natives_directory}".into());
    }
    if !list.iter().any(|a| matches!(a.as_str(), "-cp" | "-classpath" | "--class-path") || a.starts_with("--class-path=")) {
        list.extend(["-cp".into(), "${classpath}".into()]);
    }
    list.iter().map(|arg| super::rules::subst(arg, vars)).collect()
}

/// Forward complete lines from each pipe read together. Never wait for more
/// bytes to fill a batch: sparse output and the last lines before exit matter.
async fn consume_game_lines<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R, mut on_batch: impl FnMut(&mut [String]),
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    const MAX_LINE: usize = 128 * 1024;
    const MAX_BATCH: usize = 128;
    let mut buf = vec![0; 8192];
    let mut line = Vec::new();
    let mut truncated = false;
    let mut batch = Vec::new();
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            if !line.is_empty() || truncated {
                on_batch(&mut [display_game_line(&line, truncated)]);
            }
            return Ok(());
        }
        for part in buf[..n].split_inclusive(|&byte| byte == b'\n') {
            let ends = part.last() == Some(&b'\n');
            let bytes = &part[..part.len() - usize::from(ends)];
            if ends && line.is_empty() {
                batch.push(display_game_line(bytes, false));
            } else {
                let keep = bytes.len().min(MAX_LINE - line.len());
                line.extend_from_slice(&bytes[..keep]);
                truncated |= keep < bytes.len();
                if ends {
                    batch.push(display_game_line(&line, truncated));
                    line.clear();
                    truncated = false;
                }
            }
            if batch.len() == MAX_BATCH {
                on_batch(&mut batch);
                batch.clear();
            }
        }
        if !batch.is_empty() {
            on_batch(&mut batch);
            batch.clear();
        }
    }
}

fn display_game_line(bytes: &[u8], truncated: bool) -> String {
    let mut s = String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(bytes)).into_owned();
    if truncated { s.push('…'); }
    s
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QuickPlay { Menu, World, Server }

impl QuickPlay {
    fn features(self) -> HashMap<&'static str, bool> {
        HashMap::from([
            ("has_custom_resolution", false),
            ("is_demo_user", false),
            ("has_quick_plays_support", self != Self::Menu),
            ("is_quick_play_singleplayer", self == Self::World),
            ("is_quick_play_multiplayer", self == Self::Server),
        ])
    }
}

/// Decide using the actual argv for this OS and ABI, not a feature mentioned
/// by an inapplicable or later overridden rule.
fn plan_quick_play(
    version: &super::versions::VersionJson,
    world: Option<&str>, server: Option<&str>, arch: &str,
) -> Res<QuickPlay> {
    let (mode, key, option, requested) = if let Some(world) = world {
        (QuickPlay::World, "quickPlaySingleplayer", "--quickPlaySingleplayer", world)
    } else if let Some(server) = server {
        (QuickPlay::Server, "quickPlayMultiplayer", "--quickPlayMultiplayer", server)
    } else {
        return Ok(QuickPlay::Menu);
    };
    let args = version_game_args(version, &mode.features(),
        &HashMap::from([(key, requested.to_owned())]), arch);
    let assigned = args.windows(2).any(|p| p[0] == option && p[1] == requested) ||
        args.iter().any(|a| a.strip_prefix(option).and_then(|suffix| suffix.strip_prefix('=')) == Some(requested));
    if assigned {
        Ok(mode)
    } else if mode == QuickPlay::World {
        err("Эта версия Minecraft не поддерживает прямой вход в мир. Запустите игру и выберите мир в меню.")
    } else {
        Ok(QuickPlay::Menu) // retain legacy multiplayer arguments
    }
}

fn legacy_server_address(server: &str) -> (&str, &str) {
    if let Some(bracketed) = server.strip_prefix('[') {
        if let Some((host, port)) = bracketed.split_once(']') {
            return (
                host,
                port.strip_prefix(':')
                    .filter(|p| p.parse::<u16>().is_ok())
                    .unwrap_or("25565"),
            );
        }
    }
    match server.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && port.parse::<u16>().is_ok() => (host, port),
        _ => (server, "25565"),
    }
}

/// Keep checksum provenance for each repository using the same Maven path.
/// Bytes still pass the normal downloader check against the requested source.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum MavenReceipts {
    Current(std::collections::BTreeMap<String, String>),
    Legacy((String, String)),
}

async fn maven_receipts(path: &Path) -> std::collections::BTreeMap<String, String> {
    let mut saved = match crate::store::read_json(path).await.unwrap_or_default() {
        Some(MavenReceipts::Current(items)) => items,
        Some(MavenReceipts::Legacy(pair)) => std::collections::BTreeMap::from([pair]),
        None => std::collections::BTreeMap::new(),
    };
    saved.retain(|_, sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()));
    saved
}

async fn maven_sha1_from(
    url: &str,
    local: &Path,
    published: impl std::future::Future<Output = Option<String>>,
) -> Res<String> {
    let name = local.file_name().unwrap_or_default().to_string_lossy();
    let cache = local.with_file_name(format!("{name}.arbuz-checksum.json"));
    if let Some(sha) = maven_receipts(&cache).await.remove(url) {
        return Ok(sha);
    }
    let sha = published.await
        .ok_or_else(|| AppError::Msg(format!("Нет проверенной контрольной суммы библиотеки {name}; подключитесь к сети для установки или восстановления.")))?;
    // Different profiles may validate different sources concurrently. Merge
    // after acquiring the write guard, without holding it during a request.
    static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _write = WRITES.lock().await;
    let mut saved = maven_receipts(&cache).await;
    saved.insert(url.to_owned(), sha.clone());
    crate::store::write_json_atomic(&cache, &saved).await?;
    Ok(sha)
}

async fn maven_sha1(http: &reqwest::Client, url: &str, local: &Path) -> Res<String> {
    maven_sha1_from(url, local, crate::http::fetch_sha1(http, url)).await
}

async fn resolve_library_checksums(
    http: &reqwest::Client,
    items: Vec<(Dl, bool)>,
) -> Res<Vec<Dl>> {
    // Keep an ordered, bounded queue. Dropping it on Stop cancels
    // unresolved requests without spawning background download tasks.
    stream::iter(items)
        .map(|(mut item, repo_checksum)| async move {
            if repo_checksum {
                item.sha1 = Some(maven_sha1(http, &item.url, &item.path).await?);
            }
            Ok(item)
        })
        .buffered(8)
        .try_collect()
        .await
}

/// A Mojang logging entry is data, never an arbitrary JVM argument. Accept
/// only the official template and an object URL bound to the declared SHA-1.
fn logging_download(c: &crate::mojang::versions::ClientLogging) -> Res<Dl> {
    let f = &c.file;
    let url = reqwest::Url::parse(&f.url)
        .map_err(|_| AppError::Msg("Некорректная ссылка конфигурации журнала".into()))?;
    if c.kind != "log4j2-xml"
        || c.argument != "-Dlog4j.configurationFile=${path}"
        || !crate::mojang::versions::valid_custom_id(&f.id)
        || !f.id.ends_with(".xml")
        || f.sha1.len() != 40
        || !f.sha1.bytes().all(|c| c.is_ascii_hexdigit())
        || f.size == 0
        || f.size > 2 * 1024 * 1024
        || url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("launcher.mojang.com" | "piston-data.mojang.com")
        )
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != format!("/v1/objects/{}/{}", f.sha1, f.id)
    {
        return err("Неподдерживаемая конфигурация журнала Minecraft");
    }
    Ok(Dl {
        url: f.url.clone(),
        sha1: Some(f.sha1.clone()),
        sha256: None,
        size: f.size,
        path: paths::assets_dir()
            .join("log_configs")
            .join(&f.sha1)
            .join(&f.id),
    })
}

/// Cold/offline installations may have version JSON from before Mojang's
/// December 2021 fix, including an obsolete (but originally official) XML.
/// For these exact client library generations, use the fixed object from
/// the official 1.7.10 / 1.12.2 / 1.17.1 version manifests even then.
fn effective_logging<'a>(
    mut libraries: impl Iterator<Item = &'a str>,
    declared: Option<&crate::mojang::versions::ClientLogging>,
) -> Res<Option<Dl>> {
    let core = libraries.find_map(|name| {
        name.strip_prefix("org.apache.logging.log4j:log4j-core:")
            .filter(|v| !v.contains(':'))
    });
    let known = match core {
        Some("2.0-beta9") => Some((
            "client-1.7.xml",
            "50c9cc4af6d853d9fc137c84bcd153e2bd3a9a82",
            966,
            "launcher.mojang.com",
        )),
        Some("2.8.1" | "2.14.1") => Some((
            "client-1.12.xml",
            "bd65e7d2e3c237be76cfbef4c2405033d7f91521",
            888,
            "piston-data.mojang.com",
        )),
        _ => None,
    };
    if let Some((id, sha1, size, host)) = known {
        let config = crate::mojang::versions::ClientLogging {
            kind: "log4j2-xml".into(),
            argument: "-Dlog4j.configurationFile=${path}".into(),
            file: crate::mojang::versions::LoggingFile {
                id: id.into(),
                sha1: sha1.into(),
                size,
                url: format!("https://{host}/v1/objects/{sha1}/{id}"),
            },
        };
        return logging_download(&config).map(Some);
    }
    declared.map(logging_download).transpose()
}

fn legacy_maven_url(name: &str, rel: &str, base: Option<&str>) -> Res<String> {
    // No downloads block was required in old Forge/Mojang profiles.
    // These built-in Maven mirrors have an HTTPS successor.
    let default = if name.starts_with("net.minecraftforge:forge:") {
        "https://maven.minecraftforge.net"
    } else {
        "https://libraries.minecraft.net"
    };
    let base = match base
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .unwrap_or(default)
        .trim_end_matches('/')
    {
        "http://files.minecraftforge.net/maven"
        | "https://files.minecraftforge.net/maven"
        | "http://maven.minecraftforge.net" => "https://maven.minecraftforge.net",
        "http://libraries.minecraft.net" => "https://libraries.minecraft.net",
        s => s,
    };
    let url = if name.starts_with("net.minecraftforge:forge:")
        && name.split(':').count() == 3
        && rel.ends_with(".jar")
    {
        format!("{base}/{}-universal.jar", rel.trim_end_matches(".jar"))
    } else {
        format!("{base}/{rel}")
    };
    crate::http::validate_url(&url)?;
    Ok(url)
}

fn class_on_path(files: &[PathBuf], entry: &str) -> bool {
    files.iter().any(|f| {
        crate::archive::open(f).is_ok_and(|z| z.index_for_name(entry).is_some())
    })
}

/// Распаковка нативных jar-ов: пропускаем `META-INF/` и пути из `exclude`,
/// защищаемся от выхода за пределы каталога (включая `C:` и UNC-пути).
fn extract_natives(jar: &Path, out: &Path, excludes: &[String]) -> Res<()> {
    let mut z = crate::archive::open(jar)?;
    for i in 0..z.len() {
        let mut entry = z.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let raw = entry.name().replace('\\', "/");
        if raw.starts_with("META-INF/") {
            continue;
        }
        if excludes.iter().any(|ex| raw.starts_with(ex.as_str())) {
            continue;
        }
        let Some(rel) = crate::content::safe_rel(&raw) else {
            continue;
        };
        let out_path = out.join(&rel);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut w = std::fs::File::create(&out_path)?;
        std::io::copy(&mut entry, &mut w)?;
    }
    Ok(())
}

/// Относительный путь библиотеки внутри `shared/libraries`: берётся из
/// `downloads.artifact.path` либо вычисляется из maven-имени. `None`, если
/// путь пустой или может вывести за пределы каталога библиотек.
fn lib_rel(path: Option<&String>, name: &str) -> Option<String> {
    let rel = match path {
        Some(p) => p.clone(),
        None => crate::mojang::rules::maven_path(name)?,
    };
    crate::content::safe_rel(&rel).map(|_| rel)
}

fn require_game_directory(dir: &Path, inst: &Instance) -> Res<()> {
    crate::gamedir::require_bound_game_directory(dir, inst.game_dir.as_deref(), inst.game_dir_binding.as_deref())
}

async fn game_runtime_plan<'a>(
    version: &super::versions::VersionJson,
    configured: u8,
    inherited_min: u32,
    arch: &'a str,
    explicit: Option<&Path>,
) -> Res<crate::java::RuntimePlan<'a>> {
    let minimum = version.java_version.as_ref().map(|j| j.major_version).unwrap_or(inherited_min);
    let runtime = crate::java::RuntimePlan::new(configured, minimum, arch)?;
    if let Some(path) = explicit {
        crate::java::verify_java(path, runtime.minimum, runtime.arch).await?;
    }
    Ok(runtime)
}

/// Запуск игры. Возвращает `Ok(())` и тогда, когда запуск отменён пользователем.
pub async fn launch(
    app: AppHandle,
    state: &AppState,
    id: String,
    world: Option<String>,
    server: Option<String>,
    scan_override: bool,
    session: Option<u64>,
) -> Res<()> {
    // Reserve the profile before account/launcher work so the frontend can
    // deliver a cancellation as soon as the backend accepts the launch.
    let (kill_tx, mut kill_rx) = tokio::sync::oneshot::channel::<()>();
    let inst = {
        let _operation = state.lock_profile_operation(&id).await;
        let mut running = state.running.lock().await;
        if state.update_gate.exiting() {
            crate::benchmark::cancel_if_pending(&id);
            return err("Лаунчер перезапускается после обновления");
        }
        if running.contains_key(&id) {
            return err("Профиль уже запущен");
        }
        let inst = match store::read_instance(&id).await {
            Ok(inst) => inst,
            Err(e) => {
                crate::benchmark::cancel_if_pending(&id);
                return Err(e);
            }
        };
        let game_dir = paths::instance_minecraft_dir(&id);
        if let Err(e) = require_game_directory(&game_dir, &inst)
            .and_then(|_| crate::content::transaction::require_ready(&game_dir))
        {
            crate::benchmark::cancel_if_pending(&id);
            return Err(e);
        }
        running.insert(id.clone(), Some(kill_tx));
        inst
    };
    let _ = app.emit("launch-ready", GameStart { id: id.clone(), session });

    let result = match step(crate::accounts::active(), &mut kill_rx).await {
        None => Ok(Outcome::Cancelled),
        Some(Ok(Some(acc))) => {
            run(
                &app,
                state,
                &id,
                &inst,
                &acc,
                world,
                server,
                scan_override,
                &mut kill_rx,
                session,
            )
            .await
        }
        Some(Ok(None)) => err("Выберите аккаунт"),
        Some(Err(e)) => Err(e),
    };
    let started = state.game_monitors.lock().await.remove(&id).is_some();

    if !started {
        crate::benchmark::cancel_if_pending(&id);
    } else if crate::benchmark::is_running(&id) {
        let mods = std::fs::read_dir(paths::instance_minecraft_dir(&id).join("mods"))
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        e.path().is_file()
                            && e.path()
                                .extension()
                                .is_some_and(|x| x.eq_ignore_ascii_case("jar"))
                    })
                    .count() as u32
            })
            .unwrap_or(0);
        match crate::benchmark::finish(&id, &inst.mc_version, inst.loader.label(), mods) {
            Ok(Some(run)) => { let _ = app.emit("bench-done", run); }
            Ok(None) => {}
            Err(e) => {
                let message = format!("Не удалось сохранить бенчмарк: {e}");
                let _ = app.emit("game-log", GameLog { id: id.clone(), session, line: message.clone() });
                let _ = app.emit("bench-save-error", message);
            }
        }
    }

    if started {
        let exit_code = match &result {
            Ok(Outcome::Done(code)) => *code,
            _ => None,
        };
        if let Err(e) = crate::logs::journal_finish(&id, exit_code).await {
            let _ = app.emit("game-log", GameLog {
                id: id.clone(), session, line: format!("Не удалось сохранить запись журнала запусков: {e}"),
            });
        }
        let _ = crate::plugins::call_hook(
            "game.exit",
            &serde_json::json!({ "instanceId": id, "code": exit_code }),
        );
        if matches!(exit_code, Some(code) if code != 0) {
            let _ = crate::plugins::call_hook(
                "game.crash",
                &serde_json::json!({ "instanceId": id, "code": exit_code }),
            );
        }
        let _ = crate::plugins::call_hook(
            "game.exit.after",
            &serde_json::json!({ "instanceId": id, "code": exit_code }),
        );

    }

    // Keep the reservation until all old-process bookkeeping is complete.
    state.running.lock().await.remove(&id);
    match result {
        Ok(Outcome::Done(code)) => {
            let _ = app.emit(
                "game-exit",
                GameExit {
                    id: id.clone(),
                    session,
                    code,
                },
            );
            Ok(())
        }
        // The originating launch command settles its UI reservation in finally.
        // Never announce an exit (or focus the window) for a JVM that did not start.
        Ok(Outcome::Cancelled) if !started => Ok(()),
        Ok(Outcome::Cancelled) => {
            let _ = app.emit(
                "game-exit",
                GameExit {
                    id: id.clone(),
                    session,
                    code: None,
                },
            );
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Конвейер: сканер, файлы, библиотеки, ассеты, Java, аргументы, процесс, учёт времени.
async fn run(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    inst: &Instance,
    acc: &Account,
    world: Option<String>,
    server: Option<String>,
    scan_override: bool,
    kill_rx: &mut tokio::sync::oneshot::Receiver<()>,
    session: Option<u64>,
) -> Res<Outcome> {
    // E. Начало.
    let _ = app.emit(
        "progress",
        Progress {
            id: id.to_string(),
            pct: 0.0,
        },
    );

    // Плагины могут отменить запуск (например, свой родительский контроль).
    let hook = crate::plugins::call_hook(
        "instance.launch.before",
        &serde_json::json!({
            "instanceId": id,
            "name": inst.name,
            "mcVersion": inst.mc_version,
            "loader": inst.loader.label(),
        }),
    );
    if let Some(cancel) = hook.iter().rev().find_map(|r| {
        r.result
            .get("cancel")
            .and_then(|v| v.as_bool())
            .filter(|v| *v)
            .map(|_| r.result.clone())
    }) {
        let msg = cancel
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("Запуск отменён плагином");
        return err(msg.to_string());
    }

    // D. Защита Fractureiser работает всегда, даже если обычный сканер
    // выключен или пользователь подтвердил «запустить всё равно».
    if state.config.lock().await.fractureiser_guard {
        step_or_cancel!(kill_rx, crate::scanner::fractureiser::enforce_instance(id));
    }

    // D1. Сканер модов: до скачивания чего-либо. Пользователь мог явно
    // подтвердить «запустить всё равно» — тогда гейт пропускается.
    step_or_cancel!(
        kill_rx,
        crate::scanner::launch_gate(state, id, scan_override)
    );

    // D2. Синхронизация настроек: подмешать выбранные ключи options.txt
    // и servers.dat из главного профиля до старта игры.
    require_game_directory(&paths::instance_minecraft_dir(id), inst)?;
    if let Some(sync) = state.config.lock().await.sync.clone() {
        crate::sync::apply_before_launch(id, &sync).await?;
    }

    // F. Resolve the real base before selecting Java/loader and keep the client
    // source attached to the hierarchy node that owns it.
    use crate::mojang::versions;
    let base = step_or_cancel!(kill_rx, versions::merged(&state.http, &inst.mc_version));
    let required = base
        .java_version
        .as_ref()
        .map(|j| j.major_version)
        .unwrap_or(0);
    let explicit_java = inst
        .java_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let (vj, jar_lo) = if matches!(inst.loader, Loader::Vanilla) {
        (base, 0.0)
    } else {
        let base_runtime = crate::java::RuntimePlan::new(
            inst.java_major, required, super::rules::game_arch(&base.libraries))?;
        // The installer directly observes cancellation, terminates the child,
        // and waits for it before dropping the shared install guard.
        let installed =
            match crate::loaders::install(app, state, id, inst, base_runtime, 0.0, 10.0, kill_rx)
                .await?
            {
                Some(installed) => installed,
                None => return Ok(Outcome::Cancelled),
            };
        if inst.loader_version.as_deref() != Some(installed.loader_version.as_str()) {
            let _operation = state.lock_profile_operation(id).await;
            let mut fresh = store::read_instance(id).await?;
            // Do not overwrite another loader choice saved during this launch.
            if fresh.mc_version == inst.mc_version
                && fresh.loader.label() == inst.loader.label()
                && fresh.loader_version == inst.loader_version
            {
                fresh.loader_version = Some(installed.loader_version);
                store::write_instance(&fresh).await?;
            }
        }
        (
            step_or_cancel!(
                kill_rx,
                versions::merged(&state.http, &installed.profile_id)
            ),
            10.0,
        )
    };

    let game_arch = super::rules::game_arch(&vj.libraries);
    let game_runtime = step_or_cancel!(kill_rx, game_runtime_plan(
        &vj, inst.java_major, required, game_arch, explicit_java.map(Path::new)));
    let server = server.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let quick_play = plan_quick_play(&vj, world.as_deref(), server, game_arch)?;
    let feats = quick_play.features();

    let client = vj
        .client
        .as_ref()
        .ok_or_else(|| AppError::Msg("У версии Minecraft нет клиентского JAR".into()))?;
    if let Some(download) = &client.download {
        step_or_cancel!(
            kill_rx,
            download_all(
                app,
                &state.http,
                id,
                vec![Dl {
                    url: download.url.clone(),
                    path: client.path.clone(),
                    sha1: download.sha1.clone(),
                    sha256: None,
                    size: download.size,
                }],
                jar_lo,
                30.0
            )
        );
    } else if !client.path.is_file() {
        return err("Импортированный клиентский JAR больше не найден");
    }

    // G. (30 → 65) библиотеки и нативы.
    let mut lib_items = Vec::new();
    let mut cp = Vec::new();
    let mut native_jars: Vec<(PathBuf, Vec<String>)> = Vec::new();

    for n in legacy_native_plan(&vj.libraries, &paths::libraries_dir(), super::rules::OS_NAME,
        game_arch, |lib| super::rules::allowed_for(&lib.rules, &feats, game_arch))? {
        native_jars.push((n.item.path.clone(), n.excludes));
        lib_items.push((n.item, n.repo_checksum));
    }

    for (item, repo_checksum) in ordinary_library_plan(&vj.libraries, &paths::libraries_dir(),
        game_arch, |lib| super::rules::allowed_for(&lib.rules, &feats, game_arch))? {
        cp.push(item.path.clone());
        lib_items.push((item, repo_checksum));
    }

    let lib_items = step_or_cancel!(kill_rx, resolve_library_checksums(&state.http, lib_items));

    step_or_cancel!(
        kill_rx,
        download_all(app, &state.http, id, lib_items, 30.0, 65.0)
    );

    // H. Classpath follows the effective download plan, with the client JAR last.
    cp.push(client.path.clone());
    if vj.main_class.as_deref() == Some("net.minecraft.launchwrapper.Launch") {
        let jars = cp.clone();
        let found = tokio::task::spawn_blocking(move || {
            class_on_path(&jars, "net/minecraft/launchwrapper/Launch.class")
        })
        .await?;
        if !found {
            return err("В библиотеках профиля не найден Forge LaunchWrapper. Проверьте установку загрузчика.");
        }
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let classpath = cp
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    // I. Распаковка нативов.
    // Loading against a fresh owned directory prevents leftover parent-library
    // names from an earlier overlay/ABI being discovered by the game JVM.
    let native_stage = paths::TempDir::new_in(&paths::instance_natives_dir(id).join(game_arch), "launch")?;
    let natives_dir = native_stage.path().to_path_buf();
    let jars = native_jars;
    let natives_out = natives_dir.clone();
    tokio::task::spawn_blocking(move || -> Res<()> {
        std::fs::create_dir_all(&natives_out)?;
        for (jar, excludes) in &jars {
            extract_natives(jar, &natives_out, excludes)?;
        }
        Ok(())
    })
    .await??;

    // J. (65 → 90) assets, including named views for old clients.
    let mut game_assets = paths::assets_dir();
    if let Some(ai) = &vj.asset_index {
        let mut plan = step_or_cancel!(
            kill_rx,
            crate::mojang::assets::plan(app, &state.http, id, ai, 65.0)
        );
        let jobs = std::mem::take(&mut plan.downloads);
        step_or_cancel!(
            kill_rx,
            download_all(app, &state.http, id, jobs, 66.0, 90.0)
        );
        game_assets = plan.game_assets();
        // Wait for this scoped filesystem operation before releasing the
        // profile, even if Stop arrives during the final copy.
        require_game_directory(&paths::instance_minecraft_dir(id), inst)?;
        tokio::task::spawn_blocking(move || plan.materialize_legacy()).await??;
    }

    // K. (90 → 95) Java.
    let java: PathBuf = match explicit_java {
        Some(p) => PathBuf::from(p),
        None => step_or_cancel!(
            kill_rx,
            crate::java::for_profile_arch(app, state, id, game_runtime.major, 90.0, 95.0, game_runtime.arch)
        ),
    };

    // L. Токен.
    let token: String = match acc.kind {
        AccountKind::Offline => "0".to_string(),
        AccountKind::Elyby => {
            step_or_cancel!(kill_rx, crate::accounts::elyby::token(&state.http, acc))
        }
        AccountKind::Littleskin => step_or_cancel!(
            kill_rx,
            crate::accounts::littleskin::token(&state.http, acc)
        ),
        AccountKind::Microsoft => {
            step_or_cancel!(kill_rx, crate::accounts::microsoft::token(&state.http, acc))
        }
        AccountKind::Plugin => {
            let binding = crate::accounts::plugin_binding(&acc.id)?;
            let (owner, provider) = binding;
            let results = crate::plugins::manager::call_owner(
                &owner,
                "auth.token",
                &serde_json::json!({
                    "accountId": acc.id,
                    "provider": provider,
                    "name": acc.name,
                }),
            );
            let token = results.iter().rev().find_map(|r| {
                r.result
                    .get("token")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            });
            match token.or_else(|| crate::accounts::plugin_token(&acc.id)) {
                Some(t) => t,
                None => return err("Плагин не выдал токен для этого аккаунта"),
            }
        }
    };

    let injector_url: Option<&str> = match acc.kind {
        AccountKind::Elyby => Some("ely.by"),
        AccountKind::Littleskin => Some(crate::accounts::littleskin::INJECTOR_URL),
        _ => None,
    };
    let authlib: Option<(&str, PathBuf)> = match injector_url {
        Some(url) => Some((
            url,
            step_or_cancel!(kill_rx, crate::accounts::elyby::injector(&state.http)),
        )),
        None => None,
    };

    // M. Аргументы.
    let mut subst: HashMap<&str, String> = HashMap::new();
    subst.insert("auth_player_name", acc.name.clone());
    subst.insert("version_name", vj.id.clone());
    subst.insert(
        "game_directory",
        paths::instance_minecraft_dir(id)
            .to_string_lossy()
            .to_string(),
    );
    subst.insert(
        "assets_root",
        paths::assets_dir().to_string_lossy().to_string(),
    );
    subst.insert(
        "assets_index_name",
        vj.asset_index
            .as_ref()
            .map(|a| a.id.clone())
            .unwrap_or_default(),
    );
    subst.insert("auth_uuid", acc.game_uuid().to_owned());
    subst.insert("auth_access_token", token.clone());
    subst.insert(
        "auth_session",
        if matches!(acc.kind, AccountKind::Offline) {
            token.clone()
        } else {
            format!("token:{}:{}", token, acc.game_uuid().replace('-', ""))
        },
    );
    subst.insert("game_assets", game_assets.to_string_lossy().into_owned());
    subst.insert(
        "quickPlayPath",
        paths::instance_minecraft_dir(id)
            .join("arbuz-quick-play.json")
            .to_string_lossy()
            .into_owned(),
    );
    subst.insert("quickPlaySingleplayer", world.clone().unwrap_or_default());
    subst.insert(
        "quickPlayMultiplayer",
        server.unwrap_or_default().to_string(),
    );
    subst.insert("clientid", "arbuz-launcher".to_string());
    subst.insert("auth_xuid", "0".to_string());
    subst.insert(
        "user_type",
        if matches!(acc.kind, AccountKind::Microsoft) {
            "msa"
        } else {
            "mojang"
        }
        .to_string(),
    );
    subst.insert("version_type", "release".to_string());
    subst.insert("resolution_width", inst.width.to_string());
    subst.insert("resolution_height", inst.height.to_string());
    subst.insert(
        "natives_directory",
        natives_dir.to_string_lossy().to_string(),
    );
    subst.insert("launcher_name", "Arbuz Launcher".to_string());
    subst.insert("launcher_version", env!("CARGO_PKG_VERSION").to_string());
    subst.insert("classpath", classpath.clone());
    subst.insert("classpath_separator", sep.to_string());
    subst.insert(
        "library_directory",
        paths::libraries_dir().to_string_lossy().to_string(),
    );
    subst.insert("user_properties", "{}".to_string());

    let mut args: Vec<String> = Vec::new();
    // 1. Память.
    args.push(format!("-Xms{}M", inst.ram_min_mb));
    args.push(format!("-Xmx{}M", inst.ram_max_mb));
    // 2. authlib-injector для Ely.by/LittleSkin.
    if let Some((url, jar)) = &authlib {
        args.push(format!("-javaagent:{}={}", jar.to_string_lossy(), url));
    }
    // 3. JVM-аргументы профиля.
    args.extend(split_args(&inst.jvm_args));
    // 4. JVM-аргументы версии.
    args.extend(version_jvm_args(&vj, &feats, &subst, game_arch));
    let active_libraries = vj
        .libraries
        .iter()
        .filter(|l| {
            crate::mojang::rules::allowed_for(&l.rules, &feats, game_arch)
                && crate::mojang::rules::native_classifier_for(&l.name, game_arch)
        })
        .map(|l| l.name.as_str());
    if let Some(item) = effective_logging(
        active_libraries,
        vj.logging.as_ref().and_then(|l| l.client.as_ref()),
    )? {
        step_or_cancel!(kill_rx, crate::http::download_file(&state.http, &item));
        args.push(format!("-Dlog4j.configurationFile={}", item.path.display()));
    }
    #[cfg(windows)]
    let (guard, clipboard) = {
        let (on, lvl, clipboard) = {
            let c = state.config.lock().await;
            (
                c.mod_isolation_enabled,
                c.mod_isolation_level.clone(),
                c.mod_isolation_clipboard,
            )
        };
        let has_isolated = !crate::content::load_meta(id).await.isolated.is_empty();
        (crate::sandbox::level_of(on, &lvl, has_isolated), clipboard)
    };
    #[cfg(windows)]
    let sandbox_temp = if guard != crate::sandbox::OFF {
        let cbox = paths::instance_dir(id).join("container");
        let ctemp = cbox.join("temp");
        tokio::fs::create_dir_all(&ctemp).await?;
        // These are VM options. Keep them ahead of the Java main class.
        args.push(format!("-Djava.io.tmpdir={}", ctemp.display()));
        args.push("-XX:-UsePerfData".into());
        if guard == crate::sandbox::STRICT {
            for d in ["home", "appdata", "local"] {
                tokio::fs::create_dir_all(cbox.join(d)).await?;
            }
            args.push(format!("-Duser.home={}", cbox.join("home").display()));
        }
        Some(ctemp)
    } else {
        None
    };

    // 5. Главный класс.
    let main_class = match &vj.main_class {
        Some(m) => m.clone(),
        None => return err("В версии нет mainClass"),
    };
    args.push(main_class);
    // 6. Игровые аргументы.
    args.extend(version_game_args(&vj, &feats, &subst, game_arch));
    // 7. Окно.
    if inst.fullscreen {
        args.push("--fullscreen".to_string());
    } else {
        args.push("--width".to_string());
        args.push(inst.width.to_string());
        args.push("--height".to_string());
        args.push(inst.height.to_string());
    }
    // Legacy multiplayer argument syntax only when Quick Play is absent.
    if quick_play == QuickPlay::Menu {
        if let Some(server) = server {
            let (host, port) = legacy_server_address(server);
            args.extend([
                "--server".to_string(),
                host.to_string(),
                "--port".to_string(),
                port.to_string(),
            ]);
        }
    }

    // Keep replacements of sensitive launcher files protected while Java runs.
    #[cfg(windows)]
    let _protection = if guard != crate::sandbox::OFF {
        let _files = crate::sandbox::PROTECTED_FILES_GATE.lock().await;
        let active = crate::sandbox::ProtectedSession::begin();
        let profile_id = id.to_string();
        tokio::task::spawn_blocking(move || crate::sandbox::prepare(guard, &profile_id)).await??;
        Some(active)
    } else {
        None
    };

    // O. Процесс.
    let mut cmd = tokio::process::Command::new(&java);
    cmd.args(&args)
        .current_dir(paths::instance_minecraft_dir(id))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(t) = &sandbox_temp {
        cmd.env("TEMP", t).env("TMP", t);
    }
    #[cfg(windows)]
    if guard == crate::sandbox::STRICT {
        let cbox = paths::instance_dir(id).join("container");
        cmd.env("HOME", cbox.join("home"))
            .env("USERPROFILE", cbox.join("home"))
            .env("APPDATA", cbox.join("appdata"))
            .env("LOCALAPPDATA", cbox.join("local"));
    }
    #[cfg(windows)]
    cmd.creation_flags(
        crate::sandbox::CREATE_NO_WINDOW
            | if guard == crate::sandbox::OFF {
                0
            } else {
                crate::sandbox::CREATE_SUSPENDED
            },
    );
    // A stop request during argument/sandbox preparation must not start Java.
    match kill_rx.try_recv() {
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
        _ => return Ok(Outcome::Cancelled),
    }
    require_game_directory(&paths::instance_minecraft_dir(id), inst)?;
    let mut child = cmd.spawn()?;

    #[cfg(windows)]
    let _isolation_job = if guard != crate::sandbox::OFF {
        let result = match (child.raw_handle(), child.id()) {
            (Some(handle), Some(pid)) => {
                crate::sandbox::apply_and_resume(handle, pid, guard, clipboard)
            }
            _ => err("Не удалось получить остановленный процесс Java для изоляции"),
        };
        match result {
            Ok(job) => Some(job),
            Err(e) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(e);
            }
        }
    } else {
        None
    };
    let pid = child.id().unwrap_or(0);
    state
        .game_monitors
        .lock()
        .await
        .insert(id.to_string(), crate::benchmark::ProcessMonitor::new(pid));
    let lan_session = crate::net::game_started(id);
    let lan_generation = lan_session.generation;
    crate::benchmark::on_pid(id, pid);
    crate::logs::journal_start(id);
    let _ = app.emit("game-start", GameStart { id: id.to_string(), session });
    let _ = crate::plugins::call_hook(
        "game.start",
        &serde_json::json!({ "instanceId": id, "name": inst.name, "mcVersion": inst.mc_version }),
    );

    // O. Чтение логов (токен маскируем, если он длиннее 8 символов).
    let mask = if token.len() > 8 {
        token.clone()
    } else {
        String::new()
    };

    let mut readers: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    macro_rules! read_pipe {
        ($pipe:expr) => {
            if let Some(pipe) = $pipe {
                let app = app.clone();
                let id = id.to_owned();
                let secret = mask.clone();
                readers.push(tokio::spawn(async move {
                    let _ = consume_game_lines(pipe, |lines| {
                        crate::benchmark::on_logs(&id, lines);
                        for line in lines.iter_mut() {
                            crate::net::game_line(&id, lan_generation, line);
                            if !secret.is_empty() && line.contains(&secret) {
                                *line = line.replace(&secret, "***");
                            }
                        }
                        if let Some(session) = session {
                            let _ = app.emit("game-log", GameLogBatch { id: &id, session, lines });
                        } else {
                            // Keep the original payload for legacy sessionless launchers.
                            for line in lines {
                                let _ = app.emit("game-log", GameLog {
                                    id: id.clone(), session, line: std::mem::take(line),
                                });
                            }
                        }
                    }).await;
                }));
            }
        };
    }
    read_pipe!(child.stdout.take());
    read_pipe!(child.stderr.take());

    // P. Готово к игре.
    let _ = app.emit(
        "progress",
        Progress {
            id: id.to_string(),
            pct: 100.0,
        },
    );

    // Q. Ожидание завершения.
    let start = std::time::Instant::now();
    let waiting = wait_for_game(&mut child, kill_rx).await;
    if waiting.as_ref().is_none_or(|result| result.is_err()) {
        // On Stop or a failed wait, clean up the child before releasing profile
        // bookkeeping. A wait error is still a failure, even if cleanup succeeds.
        let _ = child.kill().await;
    }
    let outcome = match waiting {
        None => Outcome::Cancelled,
        Some(Ok(status)) => Outcome::Done(Some(natural_exit_code(status))),
        Some(Err(e)) => {
            let _ = app.emit(
                "game-log",
                GameLog {
                    id: id.to_string(),
                    session,
                    line: format!("Не удалось получить статус процесса игры: {e}"),
                },
            );
            Outcome::Done(Some(1))
        }
    };

    drop(lan_session);
    // R. Учёт времени игры.
    let elapsed = start.elapsed().as_secs();
    // Дожидаемся задач-читателей: иначе последние строки лога придут во фронтенд
    // уже после game-exit и снова «оживят» завершённый профиль.
    for mut h in readers {
        // Descendant processes can inherit stdout/stderr and keep the pipes open.
        if tokio::time::timeout(std::time::Duration::from_secs(2), &mut h)
            .await
            .is_err()
        {
            h.abort();
            let _ = h.await;
        }
    }
    // A stats write failure is not a game crash. Always deliver the actual exit
    // and restore the launcher window even if the instance has disappeared.
    let stats: Res<()> = async {
        let _operation = state.lock_profile_operation(id).await;
        let mut fresh = store::read_instance(id).await?;
        fresh.playtime_sec = fresh.playtime_sec.saturating_add(elapsed);
        let key = chrono::Local::now().format("%Y-%m-%d").to_string();
        let today = fresh.playtime_days.entry(key).or_insert(0);
        *today = today.saturating_add(elapsed);
        fresh.last_played = Some(chrono::Utc::now().timestamp());
        store::write_instance(&fresh).await
    }
    .await;
    if let Err(e) = stats {
        let _ = app.emit(
            "game-log",
            GameLog {
                id: id.to_string(),
                session,
                line: format!("Не удалось сохранить время игры: {e}"),
            },
        );
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn natural_posix_signal_exit_is_not_a_normal_exit_or_stop() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(natural_exit_code(std::process::ExitStatus::from_raw(0)), 0);
        assert_eq!(natural_exit_code(std::process::ExitStatus::from_raw(23 << 8)), 23);
        assert_eq!(natural_exit_code(std::process::ExitStatus::from_raw(15)), 143);
        assert_eq!(natural_exit_code(std::process::ExitStatus::from_raw(9)), 137);
    }


    #[tokio::test]
    async fn maven_keeps_each_source_receipt_and_migrates_the_legacy_form() {
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("fixture.jar");
        let receipts = temp.path().join("fixture.jar.arbuz-checksum.json");
        let a = "https://a.invalid/demo.jar";
        let b = "https://b.invalid/demo.jar";
        let c = "https://c.invalid/demo.jar";
        let a_digest = "a".repeat(40);
        let b_digest = "b".repeat(40);
        crate::store::write_json_atomic(&receipts, &(a, &a_digest)).await.unwrap();
        let must_not_fetch = || async { panic!("source has a verified receipt") };
        assert_eq!(maven_sha1_from(a, &local, must_not_fetch()).await.unwrap(),a_digest);
        let results = tokio::join!(
            maven_sha1_from(b, &local, async { Some(b_digest.clone()) }),
            maven_sha1_from(c, &local, async { Some(a_digest.clone()) })
        );
        assert_eq!(results.0.unwrap(),b_digest);
        assert_eq!(results.1.unwrap(),a_digest);
        assert_eq!(maven_sha1_from(a, &local, must_not_fetch()).await.unwrap(),a_digest);
        assert_eq!(maven_sha1_from(b, &local, must_not_fetch()).await.unwrap(),b_digest);
        assert_eq!(maven_sha1_from(c, &local, must_not_fetch()).await.unwrap(),a_digest);
        assert!(maven_sha1_from("https://unused.invalid/demo.jar", &local, async { None }).await.is_err());
    }

    #[test]
    fn ordinary_selection_keeps_main_native_classifiers_and_extension_boundaries() {
        let v: super::super::versions::VersionJson = serde_json::from_value(serde_json::json!({
            "id":"fixture", "libraries":[
                {"name":"demo:main:os-ineligible","url":"https://repo.invalid"},
                {"name":"demo:main:native-only","natives":{"linux":"natives-linux"},"url":"https://repo.invalid"},
                {"name":"demo:main:child", "natives":{"linux":"natives-linux"}, "downloads":{
                    "artifact":{"url":"https://repo.invalid/main.jar","size":1},
                    "classifiers":{"natives-linux":{"url":"https://repo.invalid/native.jar","size":1}}}},
                {"name":"demo:main:parent","url":"https://repo.invalid"},
                {"name":"demo:main:3:extra@jar","url":"https://repo.invalid"},
                {"name":"demo:main:3:extra@zip","url":"https://repo.invalid"},
                {"name":"demo:main:2:extra","url":"https://repo.invalid"}
            ]})).unwrap();
        let allowed = |l: &super::super::versions::Library| !l.name.contains("ineligible");
        let p = ordinary_library_plan(&v.libraries, Path::new("root"), "x86_64", allowed).unwrap();
        let names: Vec<_> = p.iter().map(|(d,_)|d.path.file_name().unwrap().to_string_lossy()).collect();
        assert_eq!(names, ["main-child.jar", "main-3-extra.jar", "main-3-extra.zip"]);
        // Native extraction is a separate plan; the presence of a classpath
        // main for this module must not discard the applicable classifier.
        assert!(!legacy_native_plan(&v.libraries, Path::new("root"), "linux", "x86_64", allowed).unwrap().is_empty());
    }

    #[tokio::test]
    async fn shadowed_parent_never_contacts_repository_but_missing_active_library_still_fails() {
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        // Only this loopback HTTP proxy is reachable by the test client.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let http = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{addr}")).unwrap())
            .timeout(std::time::Duration::from_secs(3)).build().unwrap();
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let job = tokio::spawn(async move {
            while let Ok((mut stream,_)) = listener.accept().await {
                let mut buf = [0; 1024];
                let n = stream.read(&mut buf).await.unwrap();
                seen.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string());
                let _ = stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let libs: Vec<super::super::versions::Library> = serde_json::from_value(serde_json::json!([
            {"name":"org.lwjgl.lwjgl:lwjgl:2.9.4+legacyfabric.18","url":"https://selected.example.invalid/"},
            {"name":"org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209","url":"https://parent.example.invalid/"}
        ])).unwrap();
        let plan = ordinary_library_plan(&libs,tmp.path(),"x86_64", |_|true).unwrap();
        assert_eq!(plan.len(), 1);
        let (mut item, repo) = plan.into_iter().next().unwrap();
        assert!(repo);
        let file = item.path.file_name().unwrap().to_string_lossy();
        std::fs::create_dir_all(item.path.parent().unwrap()).unwrap();
        std::fs::write(&item.path,b"abc").unwrap();
        let sidecar = item.path.with_file_name(format!("{file}.arbuz-checksum.json"));
        crate::store::write_json_atomic(&sidecar,&(&item.url, "a9993e364706816aba3e25717850c26c9cd0d89d")).await.unwrap();
        item.sha1 = Some(maven_sha1(&http,&item.url,&item.path).await.unwrap());
        crate::http::download_file(&http,&item).await.unwrap();
        assert!(requests.lock().unwrap().is_empty(), "offline ready: no upstream required");
        std::fs::remove_file(&item.path).unwrap();
        assert!(crate::http::download_file(&http,&item).await.is_err());
        let recorded = requests.lock().unwrap();
        assert!(!recorded.is_empty());
        assert!(recorded.iter().all(|line| line.starts_with("CONNECT selected.example.invalid:443 ")));
        job.abort();
    }

    #[test]
    fn legacyfabric_natives_override_the_same_module_but_keep_other_platform_entries() {
        use super::super::{rules, versions::VersionJson};
        let base: VersionJson = serde_json::from_str(include_str!("fixtures/legacy-natives-1.8.9.json")).unwrap();
        let overlay: VersionJson = serde_json::from_str(include_str!("fixtures/legacyfabric-natives-1.8.9.json")).unwrap();
        let mut merged = overlay.libraries;
        merged.extend(base.libraries.iter().cloned());
        assert_eq!(rules::game_arch_on(&base.libraries,"osx","aarch64"),"x86_64");
        assert_eq!(rules::game_arch_on(&merged,"osx","aarch64"),"aarch64");
        for (os,abi,classifier) in [("linux","x86_64","natives-linux"),("osx","aarch64","natives-osx"),
            ("windows","x86_64","natives-windows")] {
            let plan = legacy_native_plan(&merged,Path::new("libs"),os,abi,
                |l| rules::allowed_on(&l.rules,&Default::default(),os,None,abi)).unwrap();
            let lwjgl = plan.iter().filter(|n| n.item.path.to_string_lossy().contains("lwjgl-platform")).collect::<Vec<_>>();
            assert_eq!(lwjgl.len(),1);
            let name = format!("lwjgl-platform-2.9.4+legacyfabric.18-{classifier}.jar");
            assert!(lwjgl[0].item.path.ends_with(&name)); assert!(lwjgl[0].repo_checksum);
            assert_eq!(lwjgl[0].item.url,format!("https://maven.legacyfabric.net/org/lwjgl/lwjgl/lwjgl-platform/2.9.4+legacyfabric.18/{name}"));
            assert!(lwjgl[0].excludes.iter().any(|e|e=="META-INF/"));
            assert!(plan.iter().any(|n|n.item.url.contains("jinput-platform") && n.item.sha1.is_some() && !n.repo_checksum));
            if os=="windows" { assert!(plan.iter().any(|n|n.item.url.ends_with("natives-windows-64.jar"))); }
        }
        let base_plan = legacy_native_plan(&base.libraries,Path::new("libs"),"osx","x86_64",
            |l| rules::allowed_on(&l.rules,&Default::default(),"osx",None,"x86_64")).unwrap();
        assert!(base_plan.iter().any(|r| r.item.sha1.as_deref()==Some("79f5ce2fea02e77fe47a3c745219167a542121d7")));
        // Explicit classifier metadata without a path must synthesize the
        // *classifier* filename, never overwrite a main JAR.
        let l: super::super::versions::Library=serde_json::from_value(serde_json::json!({
            "name":"demo:native:1","natives":{"linux":"natives-linux"},"downloads":{"classifiers":{
                "natives-linux":{"url":"https://example.invalid/n.jar","size":3}}}})).unwrap();
        let chosen=legacy_native_plan(&[l],Path::new("lib"),"linux","x86_64",|_|true).unwrap();
        assert!(chosen[0].item.path.ends_with("native-1-natives-linux.jar"));
    }

    #[test]
    fn quick_play_uses_effective_os_rules_and_final_target() {
        use super::super::{rules, versions::VersionJson};
        let arch = std::env::consts::ARCH;
        let here = rules::OS_NAME;
        let another = if here == "linux" { "windows" } else { "linux" };
        let version = |rules: serde_json::Value| serde_json::from_value::<VersionJson>(serde_json::json!({
            "id": "26.2",
            "arguments": {"game": [{
                "rules": rules,
                "value": ["--quickPlaySingleplayer", "${quickPlaySingleplayer}"]
            },{
                "rules": [{"action": "allow", "os":{"name":another},
                           "features":{"is_quick_play_multiplayer":true}}],
                "value": ["--quickPlayMultiplayer=${quickPlayMultiplayer}"]
            }]},
            "javaVersion": {"majorVersion": 25}
        })).unwrap();
        let allow = |os: &str| serde_json::json!({"action":"allow", "os":{"name":os},
                                                      "features":{"is_quick_play_singleplayer":true}});
        let foreign = version(serde_json::json!([allow(another)]));
        assert!(plan_quick_play(&foreign, Some("My World"), None, arch).is_err());
        let denied = version(serde_json::json!([allow(here), {"action":"disallow", "os":{"name":here},
              "features":{"is_quick_play_singleplayer":true}}]));
        assert!(plan_quick_play(&denied, Some("My World"), None, arch).is_err());
        let matching = version(serde_json::json!([allow(here)]));
        let mode = plan_quick_play(&matching, Some("My World"), None, arch).unwrap();
        assert_eq!(mode, QuickPlay::World);
        assert_eq!(version_game_args(&matching, &mode.features(), &HashMap::from([
            ("quickPlaySingleplayer", "My World".into())]), arch), ["--quickPlaySingleplayer", "My World"]);
        let legacy = plan_quick_play(&matching, None, Some("example.invalid:25565"), arch).unwrap();
        assert_eq!(legacy, QuickPlay::Menu);
        assert!(!legacy.features()["has_quick_plays_support"]);

        let inline: VersionJson = serde_json::from_value(serde_json::json!({"id":"fixture",
            "arguments":{"game":[{"rules":[{"action":"allow","features":{"is_quick_play_multiplayer":true}}],
                                   "value":"--quickPlayMultiplayer=${quickPlayMultiplayer}"}]}
        })).unwrap();
        assert_eq!(plan_quick_play(&inline, None, Some("host.invalid:25565"), arch).unwrap(), QuickPlay::Server);
        assert_eq!(crate::java::required_major(21, matching.java_version.unwrap().major_version).unwrap(), 25);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn manual_java_matches_the_loaded_overlay_not_its_vanilla_parent() {
        use super::super::{rules, versions::VersionJson};
        use std::os::unix::fs::PermissionsExt;
        let base: VersionJson = serde_json::from_str(include_str!("fixtures/legacy-natives-1.8.9.json")).unwrap();
        let mut overlay: VersionJson = serde_json::from_str(include_str!("fixtures/legacyfabric-natives-1.8.9.json")).unwrap();
        let base_arch = rules::game_arch_on(&base.libraries, "osx", "aarch64");
        overlay.libraries.extend(base.libraries.iter().cloned());
        let game_arch = rules::game_arch_on(&overlay.libraries, "osx", "aarch64");
        assert_eq!((base_arch, game_arch), ("x86_64", "aarch64"));
        let tmp = tempfile::tempdir().unwrap();
        let jvm = |abi: &str| {
            let path = tmp.path().join(abi);
            std::fs::write(&path, format!("#!/bin/sh\necho 'os.arch = {abi}' >&2\necho 'openjdk version \"1.8.0_312\"' >&2\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let arm = jvm("aarch64");
        let intel = jvm("amd64");
        assert!(game_runtime_plan(&base, 8, 8, base_arch, Some(&arm)).await.is_err());
        assert!(game_runtime_plan(&base, 8, 8, base_arch, Some(&intel)).await.is_ok());
        let runtime = game_runtime_plan(&overlay, 8, 8, game_arch, Some(&arm)).await.unwrap();
        assert_eq!((runtime.major, runtime.arch), (8, "aarch64"));
        assert!(game_runtime_plan(&overlay, 8, 8, game_arch, Some(&intel)).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn natural_exit_survives_late_stop_and_a_live_game_still_stops() {
        let (stop, mut kill) = tokio::sync::oneshot::channel();
        let mut done = tokio::process::Command::new("/bin/sh").args(["-c", "exit 23"]).spawn().unwrap();
        assert_eq!(done.wait().await.unwrap().code(), Some(23));
        stop.send(()).unwrap();
        assert_eq!(wait_for_game(&mut done, &mut kill).await.unwrap().unwrap().code(), Some(23));

        let (stop, mut kill) = tokio::sync::oneshot::channel();
        let mut live = tokio::process::Command::new("sleep").arg("30").kill_on_drop(true).spawn().unwrap();
        stop.send(()).unwrap();
        assert!(tokio::time::timeout(std::time::Duration::from_secs(2), wait_for_game(&mut live, &mut kill))
            .await.unwrap().is_none());
        live.kill().await.unwrap();
        assert!(live.try_wait().unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn disconnected_external_game_folder_is_actionable_without_touching_binding() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("external drive");
        let link = temp.path().join("profile-game");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("options.txt"), b"fixture").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(crate::gamedir::require_bound_game_directory(&link, target.to_str(), None).is_ok());
        std::fs::rename(&target, temp.path().join("detached")).unwrap();
        let error = crate::gamedir::require_bound_game_directory(&link, target.to_str(), None).unwrap_err().to_string();
        assert!(error.contains("Внешняя папка") && error.contains("external drive"));
        assert_eq!(std::fs::read_link(&link).unwrap(), target);
        assert!(!target.exists());
        assert!(crate::gamedir::require_bound_game_directory(&temp.path().join("absent local"), None, None).is_err());
        std::fs::rename(temp.path().join("detached"), &target).unwrap();
        assert!(crate::gamedir::require_bound_game_directory(&link, target.to_str(), None).is_ok());
    }

    #[test]
    fn legacy_join_understands_ipv6() {
        assert_eq!(
            legacy_server_address("example.invalid:25566"),
            ("example.invalid", "25566")
        );
        assert_eq!(
            legacy_server_address("2001:db8::1"),
            ("2001:db8::1", "25565")
        );
        assert_eq!(
            legacy_server_address("[2001:db8::1]:25566"),
            ("2001:db8::1", "25566")
        );
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    #[test]
    fn classpath_key_normalizes_default_extension_but_not_other_artifacts() {
        assert_eq!(cp_key("g:a:1:natives@jar"), cp_key("g:a:2:natives"));
        assert_ne!(cp_key("g:a:1:natives@zip"), cp_key("g:a:1:natives@jar"));
    }
    #[test]
    fn jvm_and_game_fallbacks_are_independent() {
        let version: super::super::versions::VersionJson = serde_json::from_value(serde_json::json!({
            "id":"old-with-overlay", "minecraftArguments":"--username ${auth_player_name}",
            "arguments":{"jvm":["-Xfoo"]}
        })).unwrap();
        let vars = HashMap::from([("classpath","a.jar:b.jar".to_owned()),("natives_directory","natives".to_owned()),
            ("auth_player_name","Fixture".to_owned())]);
        let features = Default::default();
        assert_eq!(version_game_args(&version,&features,&vars,std::env::consts::ARCH), ["--username","Fixture"]);
        assert_eq!(version_jvm_args(&version,&features,&vars,std::env::consts::ARCH), ["-Xfoo","-Djava.library.path=natives","-cp","a.jar:b.jar"]);
    }
    #[tokio::test]
    async fn pipe_batches_keep_blank_lines_boundaries_and_partial_utf8_in_order() {
        let long = "x".repeat(8191);
        let mut input = format!("{long}🍉\r\n\n");
        let mut expected = vec![format!("{long}🍉"), String::new()];
        for i in 0..2500 {
            expected.push(i.to_string());
            input.push_str(&format!("{i}\n"));
        }
        input.push_str("last");
        expected.push("last".into());
        let mut actual = Vec::new();
        let mut batches = 0;
        consume_game_lines(input.as_bytes(), |batch| {
            assert!((1..=128).contains(&batch.len()));
            batches += 1;
            actual.extend_from_slice(batch);
        }).await.unwrap();
        assert_eq!(actual, expected);
        assert!(batches < 30, "got {batches} batches");
    }

    #[tokio::test]
    async fn pipe_sends_a_single_complete_line_before_waiting_for_more_output() {
        use tokio::io::AsyncWriteExt;
        let (mut writer, reader) = tokio::io::duplex(64);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            consume_game_lines(reader, |batch| tx.send(batch.to_vec()).unwrap()).await.unwrap();
        });
        writer.write_all(b"first\npartial").await.unwrap();
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap();
        assert_eq!(first.unwrap(), ["first"]);
        drop(writer);
        task.await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), ["partial"]);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn malformed_jvm_text_does_not_close_the_console() {
        let data = b"startup\r\n\xd2\xe5\xf1\xf2\n[LATER] Out of memory\n";
        let mut lines = Vec::new();
        consume_game_lines(data.as_slice(), |batch| lines.extend_from_slice(batch)).await.unwrap();
        assert_eq!(lines.len(),3);
        assert_eq!(lines[0], "startup");
        assert!(lines[1].contains('�'));
        assert_eq!(lines[2], "[LATER] Out of memory");
        let mut long = vec![b'x'; 200_000]; long.extend_from_slice(b"\ntail");
        lines.clear(); consume_game_lines(long.as_slice(), |batch| lines.extend_from_slice(batch)).await.unwrap();
        assert_eq!(lines.len(),2); assert!(lines[0].ends_with('…')); assert_eq!(lines[1],"tail");
    }
    #[test]
    fn legacy_classpath_without_current_metadata_still_gets_the_fixed_official_file() {
        let old = ["org.apache.logging.log4j:log4j-core:2.0-beta9"];
        let item = effective_logging(old.into_iter(), None).unwrap().unwrap();
        assert_eq!(
            item.sha1.as_deref(),
            Some("50c9cc4af6d853d9fc137c84bcd153e2bd3a9a82")
        );
        assert_eq!(item.size, 966);
        let old = ["org.apache.logging.log4j:log4j-core:2.8.1"];
        assert_eq!(
            effective_logging(old.into_iter(), None)
                .unwrap()
                .unwrap()
                .sha1
                .as_deref(),
            Some("bd65e7d2e3c237be76cfbef4c2405033d7f91521")
        );
        assert!(effective_logging(std::iter::empty(), None)
            .unwrap()
            .is_none());
    }
    #[test]
    fn official_logging_config_is_hash_pinned_and_arg_is_not_freeform() {
        let json = r#"{"client":{"type":"log4j2-xml","argument":"-Dlog4j.configurationFile=${path}","file":{"id":"client-1.7.xml","sha1":"50c9cc4af6d853d9fc137c84bcd153e2bd3a9a82","size":966,"url":"https://launcher.mojang.com/v1/objects/50c9cc4af6d853d9fc137c84bcd153e2bd3a9a82/client-1.7.xml"}}}"#;
        let l: crate::mojang::versions::Logging = serde_json::from_str(json).unwrap();
        let mut c = l.client.unwrap();
        assert_eq!(logging_download(&c).unwrap().size, 966);
        c.argument = "unrecognized".into();
        assert!(logging_download(&c).is_err());
    }
    #[test]
    fn coordinates_without_base_resolve_to_mojang_or_forge() {
        assert_eq!(legacy_maven_url("net.minecraft:launchwrapper:1.12","net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar",None).unwrap(),
            "https://libraries.minecraft.net/net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar");
        assert!(
            legacy_maven_url("net.minecraftforge:forge:test", "x/forge-test.jar", None)
                .unwrap()
                .ends_with("/x/forge-test-universal.jar")
        );
    }
    #[tokio::test]
    async fn stop_cancels_an_unfinished_read_only_gate() {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        tx.send(()).unwrap();
        let work = std::future::pending::<Res<()>>();
        assert!(step(work, &mut rx).await.is_none());
    }
}
