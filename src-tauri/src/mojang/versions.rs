use crate::error::*;
use crate::paths;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const CACHE_TTL_SECS: u64 = 3600;
const CUSTOM_MARKER: &str = ".arbuz-custom-v2";
const CUSTOM_CLIENT: &str = "client.local.jar";
static CUSTOM_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Версия Minecraft для фронтенда.
#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct McVersion {
    pub id: String,
    pub kind: String,
    pub release_time: String,
}

/// Запись манифеста: версия + url её version.json (для скачивания).
#[derive(Clone)]
pub(crate) struct Entry {
    pub v: McVersion,
    pub url: String,
}

type CatalogueCache = tokio::sync::Mutex<Option<(Instant, Vec<Entry>)>>;
static CACHE: once_cell::sync::Lazy<CatalogueCache> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(None));

#[derive(serde::Deserialize, serde::Serialize)]
struct Manifest {
    versions: Vec<ManifestEntry>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestEntry {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
    release_time: String,
}

/// Список версий из манифеста Mojang с кэшем в памяти на 1 час.
pub async fn entries(http: &reqwest::Client) -> Res<Vec<Entry>> {
    catalogue_at(http, MANIFEST_URL, &paths::shared_dir().join("minecraft-version-list-v1.json"), &CACHE).await
}

async fn catalogue_at(
    http: &reqwest::Client, url: &str, cache_path: &std::path::Path, cache: &CatalogueCache,
) -> Res<Vec<Entry>> {
    {
        let guard = cache.lock().await;
        if let Some((at, list)) = guard.as_ref() {
            if at.elapsed().as_secs() < CACHE_TTL_SECS {
                return Ok(list.clone());
            }
        }
    }

    // Keep the last complete Mojang catalogue for cold offline starts.
    let fetched: Res<Manifest> = async {
        let response = http.get(url).send().await?.error_for_status()?;
        let manifest: Manifest = response.json().await?;
        if manifest.versions.is_empty() {
            return err("Пустой каталог версий Minecraft");
        }
        Ok(manifest)
    }
    .await;
    let (manifest, fresh) = match fetched {
        Ok(m) => {
            let _ = crate::store::write_json_atomic(cache_path, &m).await;
            (m, true)
        }
        Err(error) => {
            if let Some((_, list)) = cache.lock().await.as_ref() {
                return Ok(list.clone());
            }
            match tokio::fs::read(cache_path)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
            {
                Some(m) if !m.versions.is_empty() => (m, false),
                _ => return Err(error),
            }
        }
    };

    let list: Vec<Entry> = manifest
        .versions
        .into_iter()
        .map(|v| Entry {
            v: McVersion {
                id: v.id,
                kind: v.kind,
                release_time: v.release_time,
            },
            url: v.url,
        })
        .collect();

    // An offline disk fallback has unknown age. Only a successful upstream
    // response may suppress the next refresh (for example after reconnect).
    if fresh {
        *cache.lock().await = Some((Instant::now(), list.clone()));
    }
    Ok(list)
}

/// Список версий для команды `list_mc_versions`: свои версии сверху.
pub async fn list(http: &reqwest::Client) -> Res<Vec<McVersion>> {
    catalog(custom_ids().await, entries(http).await)
}

fn catalog(local: Vec<String>, official: Res<Vec<Entry>>) -> Res<Vec<McVersion>> {
    let mut out: Vec<McVersion> = local
        .into_iter()
        .map(|id| McVersion {
            id,
            kind: "custom".into(),
            release_time: String::new(),
        })
        .collect();
    match official {
        Ok(official) => out.extend(official.into_iter().map(|e| e.v)),
        Err(e) if out.is_empty() => return Err(e),
        Err(_) => {} // A local import doesn't require a reachable Mojang API.
    }
    Ok(out)
}

// ---- Пользовательские версии ----

/// Файл со списком id своих версий (дополняет манифест Mojang).
fn custom_file() -> std::path::PathBuf {
    paths::root().join("custom_versions.json")
}

async fn legacy_custom_ids() -> Vec<String> {
    tokio::fs::read_to_string(custom_file())
        .await
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
}

/// Existing installs use the old list; a new version is registered by a
/// marker inside its fully staged directory, published in one rename.
const LOCAL_PREFIX: &str = "local~";
fn local_key(raw: &str) -> String {
    format!("{LOCAL_PREFIX}{raw}")
}

async fn stored_custom_ids() -> Vec<String> {
    let mut ids = legacy_custom_ids().await;
    ids.retain(|id| valid_custom_id(id));
    if let Ok(mut rd) = tokio::fs::read_dir(paths::versions_dir()).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let id = entry.file_name().to_string_lossy().into_owned();
            if valid_custom_id(id.strip_prefix(LOCAL_PREFIX).unwrap_or(&id))
                && !ids.contains(&id)
                && entry.path().join(CUSTOM_MARKER).is_file()
                && paths::version_json(&id).is_file()
            {
                ids.push(id);
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

pub async fn custom_ids() -> Vec<String> {
    stored_custom_ids()
        .await
        .into_iter()
        .map(|id| {
            if id.starts_with(LOCAL_PREFIX) {
                id
            } else {
                local_key(&id)
            }
        })
        .collect()
}

pub(crate) struct VersionLoc {
    pub dir: std::path::PathBuf,
    stem: String,
    local: bool,
}
impl VersionLoc {
    pub fn json(&self) -> std::path::PathBuf {
        self.dir.join(format!("{}.json", self.stem))
    }
    pub fn jar(&self) -> std::path::PathBuf {
        self.dir.join(format!("{}.jar", self.stem))
    }
}

// Legacy imports live beside Mojang metadata. Allow their old saved IDs only
// when unambiguous; never use their JSON/JAR for an official version.
pub(crate) async fn location(http: &reqwest::Client, id: &str) -> Res<VersionLoc> {
    if !valid_metadata_id(id) {
        return err("Некорректный id версии");
    }
    let listed = legacy_custom_ids().await;
    let registered = |stem: &str| {
        paths::version_dir(stem).join(CUSTOM_MARKER).is_file() || listed.iter().any(|s| s == stem)
    };
    if let Some(raw) = id.strip_prefix(LOCAL_PREFIX) {
        if !valid_custom_id(raw) {
            return err("Некорректный id пользовательской версии");
        }
        let stem = if registered(id) {
            id
        } else if registered(raw) {
            raw
        } else {
            return err("Пользовательская версия не найдена");
        };
        return Ok(VersionLoc {
            dir: paths::version_dir(stem),
            stem: stem.into(),
            local: true,
        });
    }
    let separate = paths::shared_dir().join("mojang-versions").join(id);
    if separate.join(format!("{id}.json")).is_file() {
        return Ok(VersionLoc {
            dir: separate,
            stem: id.into(),
            local: false,
        });
    }
    if registered(id) {
        if entries(http).await?.iter().any(|e| e.v.id == id) {
            return Ok(VersionLoc {
                dir: separate,
                stem: id.into(),
                local: false,
            });
        }
        // Old non-Mojang ID in a pre-existing launcher profile.
        return Ok(VersionLoc {
            dir: paths::version_dir(id),
            stem: id.into(),
            local: true,
        });
    }
    Ok(VersionLoc {
        dir: paths::version_dir(id),
        stem: id.into(),
        local: false,
    })
}

/// Допустимый id своей версии: без пробелов и разделителей пути.
pub fn valid_custom_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.ends_with('.')
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// Add a custom version with a private canonical ID. An external version.json
/// uses raw IDs; official ID collisions must never silently select a custom file.
pub async fn add_custom(
    http: &reqwest::Client, id: &str, base: &str, json_path: Option<&str>, jar_path: Option<&str>,
) -> Res<String> {
    add_custom_checked(id, base, json_path, jar_path, |id| async move {
        Ok(entries(http).await?.iter().any(|entry| entry.v.id == id))
    }).await
}

async fn add_custom_checked<F, Fut>(id: &str, base: &str, json_path: Option<&str>,
    jar_path: Option<&str>, official: F) -> Res<String>
where F: FnOnce(String) -> Fut, Fut: std::future::Future<Output = Res<bool>> {
    let id = id.trim();
    if !valid_custom_id(id) {
        return err("Некорректный id версии: буквы, цифры, . _ - +");
    }
    let logical = local_key(id);
    let id = logical.as_str();
    let _operation = CUSTOM_WRITE_LOCK.lock().await;
    let dir = paths::version_dir(id);
    if std::fs::symlink_metadata(&dir).is_ok() || custom_ids().await.iter().any(|old| old == id) {
        return err("Версия с таким id уже существует");
    }

    let mut raw = match json_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(file) => serde_json::from_slice::<serde_json::Value>(&tokio::fs::read(file).await?)?,
        None if base.trim().is_empty() => return err("Укажите базовую версию или version.json"),
        None => serde_json::json!({}),
    };
    let obj = raw.as_object_mut().ok_or_else(|| AppError::Msg("version.json должен быть объектом".into()))?;
    obj.insert("id".into(), serde_json::Value::String(id.into()));
    let file_parent = obj.contains_key("inheritsFrom");
    if !file_parent && !base.trim().is_empty() {
        obj.insert("inheritsFrom".into(), serde_json::Value::String(base.trim().into()));
    }
    if let Some(parent) = obj.get("inheritsFrom").and_then(|v| v.as_str()) {
        if !valid_metadata_id(parent) || parent == id { return err("Некорректная базовая версия Minecraft"); }
        let local = custom_ids().await;
        if parent.starts_with(LOCAL_PREFIX) {
            if !local.iter().any(|key| key == parent) {
                return err(format!("Базовая версия «{parent}» не найдена. Сначала импортируйте родительскую версию."));
            }
        } else {
            let key = local_key(parent);
            let custom = local.contains(&key);
            // A standalone version.json is external metadata. An explicitly
            // selected base in the launcher is already a canonical selection.
            if file_parent && (custom || !paths::version_json(parent).is_file()) {
                let official = official(parent.to_owned()).await.map_err(|_| AppError::Msg(
                    if custom { format!("Не удалось проверить «{parent}» по каталогу Mojang. Для локального родителя укажите «{key}» явно.") }
                    else { format!("Не удалось проверить базовую версию «{parent}». Откройте каталог версий или сначала импортируйте родителя.") }
                ))?;
                if !official {
                    if !custom { return err(format!("Базовая версия «{parent}» не найдена. Сначала импортируйте родительскую версию.")); }
                    obj.insert("inheritsFrom".into(), serde_json::Value::String(key));
                }
            }
        }
    }
    let text = serde_json::to_string_pretty(&raw)?;
    let version: VersionJson = serde_json::from_str(&text)?;
    let parent = version.inherits_from.as_deref();
    if let Some(parent) = parent {
        if !valid_metadata_id(parent) || parent == id {
            return err("Некорректная базовая версия Minecraft");
        }
        // Catch inheritance cycles through other locally registered versions,
        // without contacting the network when importing a custom version.
        let mut seen = HashSet::from([id.to_string()]);
        let mut next = Some(parent.to_string());
        while let Some(p) = next {
            if !valid_metadata_id(&p) || seen.len() >= 64 || !seen.insert(p.clone()) {
                return err("Циклическое или слишком глубокое наследование версий Minecraft");
            }
            next = match tokio::fs::read_to_string(paths::version_json(&p)).await {
                Ok(text) => serde_json::from_str::<VersionJson>(&text)?.inherits_from,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
        }
    } else if version.main_class.as_deref().map_or(true, str::is_empty) {
        return err("Укажите базовую версию или mainClass в version.json");
    }

    let stage = paths::TempDir::new_in(&paths::versions_dir(), "custom")?;
    let pending = stage.path().join(id);
    tokio::fs::create_dir(&pending).await?;
    if let Some(jar) = jar_path.map(str::trim).filter(|s| !s.is_empty()) {
        let bytes = tokio::fs::copy(jar, pending.join(CUSTOM_CLIENT)).await?;
        if bytes == 0 {
            return err("Пользовательский JAR пуст");
        }
    } else if parent.is_none()
        && version
            .downloads
            .as_ref()
            .and_then(|d| d.client.as_ref())
            .is_none()
    {
        return err("Укажите клиентский JAR или базовую версию");
    }
    tokio::fs::write(pending.join(format!("{id}.json")), text).await?;
    // Current imports keep an explicit user binary separate from a recoverable
    // downloaded cache, even when the binary is removed between launches.
    let marker: &[u8] = if pending.join(CUSTOM_CLIENT).is_file() { b"3:local" } else { b"3" };
    tokio::fs::write(pending.join(CUSTOM_MARKER), marker).await?;
    std::fs::rename(pending, dir)?;
    Ok(id.to_string())
}

/// Inspect persisted references before retiring the directory. Broken metadata must
/// not turn a failed dependency check into a silent deletion.
fn check_custom_references(instances: &std::path::Path, versions: &std::path::Path, stored: &str, logical: &str) -> Res<()> {
    for (root, is_instance) in [(instances, true), (versions, false)] {
        let entries = match std::fs::read_dir(root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || (!is_instance && name == stored) { continue; }
            let json = if is_instance { entry.path().join("instance.json") }
                else { entry.path().join(format!("{name}.json")) };
            let bytes = match std::fs::read(&json) {
                Ok(bytes) => bytes,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => continue,
                Err(e) => return Err(e.into()),
            };
            let value: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|_| AppError::Msg(format!("Не удалось проверить зависимости: {}", json.display())))?;
            let key = if is_instance { "mcVersion" } else { "inheritsFrom" };
            if value[key].as_str().is_some_and(|v| v == stored || v == logical) {
                let owner = if is_instance {value["name"].as_str().unwrap_or(&name)} else {&name};
                return err(format!("Нельзя удалить версию: она используется в {} «{}»",
                    if is_instance { "профиле" } else { "версии" }, owner));
            }
        }
    }
    Ok(())
}

/// Удаляет свою версию вместе с папкой.
pub async fn remove_custom(id: &str) -> Res<()> {
    let raw = id.strip_prefix(LOCAL_PREFIX).unwrap_or(id);
    if !valid_custom_id(raw) {
        return err("Некорректный id версии");
    }
    let _operation = CUSTOM_WRITE_LOCK.lock().await;
    let logical = local_key(raw);
    let ids = stored_custom_ids().await;
    let id = if ids.contains(&logical) {
        logical.as_str()
    } else {
        raw
    };
    let dir = paths::version_dir(id);
    let mut old = legacy_custom_ids().await;
    let was_in_list = old.iter().any(|x| x == id);
    if !was_in_list && !dir.join(CUSTOM_MARKER).is_file() {
        return err("Пользовательская версия не найдена");
    }
    check_custom_references(&paths::instances_dir(), &paths::versions_dir(), id, &logical)?;
    // Keep retired imports, including the user's only client.jar, outside the active catalog.
    let recovery = paths::shared_dir().join("removed-versions").join(uuid::Uuid::new_v4().simple().to_string());
    tokio::fs::create_dir_all(&recovery).await?;
    let trash = recovery.join(id);
    let moved = match std::fs::rename(&dir, &trash) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if was_in_list {
        old.retain(|x| x != id);
        if let Err(e) = crate::store::write_json_atomic(&custom_file(), &old).await {
            if moved && std::fs::rename(&trash, &dir).is_err() {
                return err(format!(
                    "{e}. Файлы версии сохранены в {}",
                    recovery.display()
                ));
            }
            return Err(e);
        }
    }
    Ok(())
}

// ---- Структуры version.json ----

#[derive(serde::Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct VersionJson {
    pub id: String,
    pub inherits_from: Option<String>,
    pub main_class: Option<String>,
    pub assets: Option<String>,
    pub asset_index: Option<AssetIndex>,
    pub downloads: Option<Downloads>,
    #[serde(default)]
    pub libraries: Vec<Library>,
    pub arguments: Option<Arguments>,
    pub minecraft_arguments: Option<String>,
    pub java_version: Option<JavaVersion>,
    pub logging: Option<Logging>,
    // The JAR and download metadata belong to the same hierarchy node.
    #[serde(skip)]
    pub(crate) client: Option<ClientSource>,
}

#[derive(serde::Deserialize, Clone)]
pub struct Logging {
    pub client: Option<ClientLogging>,
}

#[derive(serde::Deserialize, Clone)]
pub struct ClientLogging {
    pub argument: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub file: LoggingFile,
}

#[derive(serde::Deserialize, Clone)]
pub struct LoggingFile {
    pub id: String,
    pub url: String,
    pub sha1: String,
    pub size: u64,
}

#[derive(Clone)]
pub(crate) struct ClientSource {
    pub path: std::path::PathBuf,
    pub download: Option<ClientDownload>,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct AssetIndex {
    pub id: String,
    pub sha1: Option<String>,
    pub size: u64,
    pub url: String,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct Downloads {
    pub client: Option<ClientDownload>,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct ClientDownload {
    pub url: String,
    pub sha1: Option<String>,
    pub size: u64,
}

#[derive(serde::Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersion {
    pub major_version: u32,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct Library {
    pub name: String,
    pub downloads: Option<LibDownloads>,
    #[serde(default)]
    pub rules: Vec<crate::mojang::rules::Rule>,
    pub natives: Option<HashMap<String, String>>,
    pub extract: Option<Extract>,
    pub url: Option<String>,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct LibDownloads {
    pub artifact: Option<Artifact>,
    pub classifiers: Option<HashMap<String, Artifact>>,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct Artifact {
    pub path: Option<String>,
    pub url: String,
    pub sha1: Option<String>,
    pub size: u64,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct Extract {
    pub exclude: Vec<String>,
}

#[derive(serde::Deserialize, Clone, Default)]
pub struct Arguments {
    #[serde(default)]
    pub game: Vec<crate::mojang::rules::Arg>,
    #[serde(default)]
    pub jvm: Vec<crate::mojang::rules::Arg>,
}

/// Читает version.json из `shared/versions/<id>/<id>.json`, а при отсутствии —
/// находит url в манифесте, скачивает и сохраняет файл как есть.
pub(crate) fn valid_metadata_id(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '\\']) && crate::content::safe_rel(id).is_some()
}

pub async fn fetch_json(http: &reqwest::Client, id: &str) -> Res<VersionJson> {
    let loc = location(http, id).await?;
    fetch_at(http, id, &loc).await
}

async fn fetch_at(http: &reqwest::Client, id: &str, loc: &VersionLoc) -> Res<VersionJson> {
    fetch_at_with_catalogue(http, id, loc, entries(http)).await
}

async fn fetch_at_with_catalogue(
    http: &reqwest::Client, id: &str, loc: &VersionLoc,
    catalogue: impl std::future::Future<Output = Res<Vec<Entry>>>,
) -> Res<VersionJson> {
    let path = loc.json();
    let cache_error = match tokio::fs::read(&path).await {
        Ok(bytes) => match serde_json::from_slice::<VersionJson>(&bytes) {
            // An explicit local alias may differ from the id recorded by an
            // older launcher. Its metadata belongs to the user, not Mojang.
            Ok(parsed) if loc.local || parsed.id == id => return Ok(parsed),
            Ok(_) => Some(AppError::Msg(format!("В кэше другая версия вместо {id}"))),
            Err(e) => Some(AppError::from(e)),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()), // permissions / I/O are not a cache miss
    };
    if loc.local {
        return Err(cache_error.unwrap_or_else(|| AppError::Msg(format!(
            "Пользовательские метаданные {id} отсутствуют; восстановите импорт"
        ))));
    }
    // Generated loader JSONs share this directory. Repair only a catalogue
    // entry for the requested ID; keep old bytes on any lookup/download error.
    let url = catalogue.await?.into_iter().find(|e| e.v.id == id).map(|e| e.url)
        .ok_or_else(|| cache_error.unwrap_or_else(|| AppError::Msg(format!(
            "Версия {id} не найдена в манифесте Mojang"
        ))))?;

    let text = http
        .get(&url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    let raw: serde_json::Value = serde_json::from_str(&text)?;
    let parsed = serde_json::from_value::<VersionJson>(raw.clone())?;
    if parsed.id != id {
        return err("Загруженные метаданные содержат другую версию Minecraft");
    }
    crate::store::write_json_atomic(&path, &raw).await?;
    Ok(parsed)
}

// A v2/v3 import always kept a supplied binary as client.local.jar. Its
// <id>.jar is a cache, not a local override just because it exists on disk.
async fn client_source(loc: &VersionLoc, download: Option<ClientDownload>) -> Res<Option<ClientSource>> {
    let path = loc.jar();
    if loc.local {
        let marker = match tokio::fs::read(loc.dir.join(CUSTOM_MARKER)).await {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let local = loc.dir.join(CUSTOM_CLIENT);
        if local.is_file() || marker.as_deref() == Some(b"3:local") {
            return Ok(Some(ClientSource { path: local, download: None }));
        }
        // Unmarked original-format imports predate client.local.jar: leave
        // their only copy untouched even if version.json contains a download.
        if marker.is_none() && path.is_file() {
            return Ok(Some(ClientSource { path, download: None }));
        }
    }
    Ok(download.map(|d| ClientSource { path, download: Some(d) }))
}

/// Разрешает inheritsFrom, ограничивая глубину и обнаруживая циклы.
pub async fn merged(http: &reqwest::Client, id: &str) -> Res<VersionJson> {
    let mut seen = HashSet::new();
    let mut chain = Vec::new();
    let mut next = id.to_string();
    loop {
        if chain.len() >= 64 || !seen.insert(next.clone()) {
            return err("Циклическое или слишком глубокое наследование версий Minecraft");
        }
        let loc = location(http, &next).await?;
        let mut version = fetch_at(http, &next, &loc).await?;
        if loc.local {
            version.id = next.clone();
        }
        version.client = client_source(&loc, version.downloads.as_ref().and_then(|d| d.client.clone())).await?;
        let parent = version.inherits_from.clone();
        chain.push(version);
        match parent {
            Some(id) => next = id,
            None => break,
        }
    }
    let mut result = chain
        .pop()
        .ok_or_else(|| AppError::Msg("Версия не найдена".into()))?;
    while let Some(child) = chain.pop() {
        result = merge(result, child);
    }
    Ok(result)
}

/// Слияние по правилам ТЗ: id и приоритет полей у child, библиотеки/аргументы склеиваются.
fn merge(parent: VersionJson, mut child: VersionJson) -> VersionJson {
    let mut libraries = child.libraries;
    libraries.extend(parent.libraries);
    child.libraries = libraries;

    let legacy_args = |old: &str| {
        super::launch::split_args(old)
            .into_iter()
            .map(super::rules::Arg::Plain)
            .collect::<Vec<_>>()
    };
    child.arguments = match (parent.arguments, child.arguments) {
        (Some(p), Some(c)) => {
            let mut jvm = p.jvm;
            jvm.extend(c.jvm);
            let game = match child.minecraft_arguments.as_deref() {
                Some(old) if c.game.is_empty() => legacy_args(old),
                _ => {
                    let mut game = p.game;
                    game.extend(c.game);
                    game
                }
            };
            Some(Arguments { game, jvm })
        }
        (Some(mut p), None) => {
            // minecraftArguments is a complete legacy game argv, not an
            // additive array. Let a legacy child replace the inherited game
            // args while continuing to inherit the parent's JVM setup.
            if let Some(old) = child.minecraft_arguments.as_deref() {
                p.game = legacy_args(old);
            }
            Some(p)
        }
        (None, Some(mut c)) => {
            // A modern overlay on a legacy base adds to its game arguments.
            if let Some(old) = child.minecraft_arguments.as_ref().or(parent.minecraft_arguments.as_ref()) {
                let mut game = legacy_args(old);
                game.extend(c.game);
                c.game = game;
            }
            Some(c)
        },
        (None, None) => None,
    };

    if child.main_class.is_none() {
        child.main_class = parent.main_class;
    }
    if child.assets.is_none() {
        child.assets = parent.assets;
    }
    if child.asset_index.is_none() {
        child.asset_index = parent.asset_index;
    }
    if child.downloads.is_none() {
        child.downloads = parent.downloads;
    }
    if child.client.is_none() {
        child.client = parent.client;
    }
    if child.java_version.is_none() {
        child.java_version = parent.java_version;
    }
    if child
        .logging
        .as_ref()
        .and_then(|l| l.client.as_ref())
        .is_none()
    {
        child.logging = parent.logging;
    }
    if child.minecraft_arguments.is_none() {
        child.minecraft_arguments = parent.minecraft_arguments;
    }

    child
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn responses(replies: Vec<(&str, &str)>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&count);
        let replies: Vec<_> = replies.into_iter().map(|(s,b)| format!(
            "HTTP/1.1 {s}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()
        )).collect();
        tokio::spawn(async move {
            for reply in replies {
                let (mut io, _) = listener.accept().await.unwrap();
                let mut buf = [0; 1024];
                io.read(&mut buf).await.unwrap();
                hits.fetch_add(1, Ordering::SeqCst);
                io.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{addr}/fixture"), count)
    }

    #[tokio::test]
    async fn disk_fallback_does_not_consume_the_live_catalogue_ttl() {
        use std::sync::atomic::Ordering;
        let old = r#"{"versions":[{"id":"old","type":"release","url":"old","releaseTime":"a"}]}"#;
        let new = r#"{"versions":[{"id":"new","type":"release","url":"new","releaseTime":"b"}]}"#;
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("list.json");
        std::fs::write(&file, old).unwrap();
        let (url, hits) = responses(vec![("503 Service Unavailable", "{}"), ("200 OK", new)]).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let cache = CatalogueCache::new(None);
        for expected in ["old", "new", "new"] {
            assert_eq!(catalogue_at(&http, &url, &file, &cache).await.unwrap()[0].v.id, expected);
        }
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let saved: Manifest = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved.versions[0].id, "new");
    }

    #[tokio::test]
    async fn cached_version_identity_repair_is_official_only_and_preserves_bytes_on_failure() {
        use std::sync::atomic::Ordering;
        let good = r#"{"id":"fixture","mainClass":"right.Main","unknownField":true}"#;
        let wrong = r#"{"id":"other","mainClass":"wrong.Main"}"#;
        let tmp = tempfile::tempdir().unwrap();
        let mut loc = VersionLoc { dir:tmp.path().into(), stem:"fixture".into(), local:false };
        let path = loc.json();
        let (url, hits) = responses(vec![("200 OK", good), ("200 OK", good), ("200 OK", wrong)]).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let entry = Entry { v:McVersion { id:"fixture".into(), kind:"release".into(), release_time:"a".into() }, url };
        for broken in [wrong, "{"] {
            std::fs::write(&path, broken).unwrap();
            let got = fetch_at_with_catalogue(&http, "fixture", &loc, async {Ok(vec![entry.clone()])}).await.unwrap();
            assert_eq!(got.main_class.as_deref(), Some("right.Main"));
            let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(raw["unknownField"], true);
        }
        let no_lookup = || async { panic!("no catalogue fetch expected") };
        assert_eq!(fetch_at_with_catalogue(&http, "fixture", &loc, no_lookup()).await.unwrap().id, "fixture");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        // Bad provider response: preserve existing bytes rather than authorizing wrong id.
        std::fs::write(&path, "broken").unwrap();
        assert!(fetch_at_with_catalogue(&http, "fixture", &loc, async {Ok(vec![entry.clone()])}).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        // Non-Mojang loader and owned custom JSON must not be overwritten.
        assert!(fetch_at_with_catalogue(&http, "fixture", &loc, async {Ok(vec![])}).await.is_err());
        loc.local = true;
        assert!(fetch_at_with_catalogue(&http, "local~fixture", &loc, no_lookup()).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        std::fs::remove_file(&path).unwrap();
        assert!(fetch_at_with_catalogue(&http, "local~fixture", &loc, no_lookup()).await.is_err());
        assert!(!path.exists());
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    // Existing fixtures select their base explicitly in the launcher, as the UI does.
    async fn add_custom(id: &str, base: &str, json: Option<&str>, jar: Option<&str>) -> Res<String> {
        add_custom_checked(id, base, json, jar, |_| async { panic!("unexpected catalogue lookup") }).await
    }

    #[tokio::test]
    async fn imported_external_parent_resolves_with_collision_and_deletion_guards() {
        let base = format!("fixture-{}", uuid::Uuid::new_v4().simple());
        let tmp = paths::TempDir::new_in(&std::env::temp_dir(), "custom-pair").unwrap();
        let file = tmp.path().join("version.json"); let jar=tmp.path().join("client.jar");
        std::fs::write(&jar, b"non-executable client fixture").unwrap();
        std::fs::write(&file, r#"{"id":"base","mainClass":"test.Main"}"#).unwrap();
        let key = add_custom(&base,"",file.to_str(),jar.to_str()).await.unwrap();
        std::fs::write(&file, serde_json::to_vec(&serde_json::json!({"id":"child","inheritsFrom":base})).unwrap()).unwrap();
        let child = add_custom_checked(&format!("{base}-child"),"",file.to_str(),None, |_| async{Ok(false)}).await.unwrap();
        let http = reqwest::Client::new();
        assert_eq!(fetch_json(&http,&child).await.unwrap().inherits_from.as_ref(),Some(&key));
        assert_eq!(merged(&http,&child).await.unwrap().main_class.as_deref(),Some("test.Main"));
        assert!(remove_custom(&key).await.is_err());
        let collision = add_custom_checked(&format!("{base}-official"),"",file.to_str(),None, |_| async{Ok(true)}).await.unwrap();
        assert_eq!(fetch_json(&http,&collision).await.unwrap().inherits_from.as_ref(),Some(&base));
        assert!(add_custom_checked(&format!("{base}-ambig"),"",file.to_str(),None, |_| async{err("offline")})
            .await.unwrap_err().to_string().contains(&key));
        std::fs::write(&file, serde_json::to_vec(&serde_json::json!({"id":"explicit","inheritsFrom":key})).unwrap()).unwrap();
        let explicit = add_custom(&format!("{base}-explicit"),"",file.to_str(),None).await.unwrap();
        assert_eq!(merged(&http,&explicit).await.unwrap().main_class.as_deref(),Some("test.Main"));
        std::fs::write(&file, serde_json::to_vec(&serde_json::json!({"id":"missing","inheritsFrom":format!("{base}-missing")})).unwrap()).unwrap();
        assert!(add_custom_checked(&format!("{base}-orphan"),"",file.to_str(),None, |_| async{Ok(false)})
            .await.unwrap_err().to_string().contains("импортируйте родительскую"));
        remove_custom(&explicit).await.unwrap();remove_custom(&child).await.unwrap();remove_custom(&collision).await.unwrap();
        remove_custom(&key).await.unwrap();
    }

    #[tokio::test]
    async fn downloaded_custom_client_retains_metadata_across_cold_starts() {
        let tmp = paths::TempDir::new_in(&std::env::temp_dir(), "custom-source").unwrap();
        let file = tmp.path().join("input.json");
        std::fs::write(&file, br#"{"id":"fixture","mainClass":"test.Main","downloads":{"client":{"url":"https://example.invalid/client.jar","sha1":"a9993e364706816aba3e25717850c26c9cd0d89d","size":3}}}"#).unwrap();
        let key = add_custom(&format!("remote-{}",uuid::Uuid::new_v4().simple()),"",file.to_str(),None).await.unwrap();
        let http = reqwest::Client::new();
        let loc = location(&http,&key).await.unwrap();
        for marker in [b"3", b"2"] {
            std::fs::write(loc.dir.join(CUSTOM_MARKER), marker).unwrap();
            for state in [None, Some(b"abc".as_slice()), Some(b"".as_slice())] {
                if let Some(bytes) = state { std::fs::write(loc.jar(),bytes).unwrap(); }
                else if loc.jar().exists() { std::fs::remove_file(loc.jar()).unwrap(); }
                let source = merged(&http,&key).await.unwrap().client.unwrap();
                assert_eq!(source.path,loc.jar());
                let d = source.download.unwrap();
                assert_eq!(d.size,3); assert_eq!(d.sha1.as_deref(),Some("a9993e364706816aba3e25717850c26c9cd0d89d"));
            }
        }
        std::fs::remove_file(loc.dir.join(CUSTOM_MARKER)).unwrap();
        assert!(client_source(&loc,Some(ClientDownload::default())).await.unwrap().unwrap().download.is_none());
        std::fs::write(loc.dir.join(CUSTOM_MARKER), b"3:local").unwrap();
        let missing_explicit = merged(&http,&key).await.unwrap().client.unwrap();
        assert_eq!(missing_explicit.path,loc.dir.join(CUSTOM_CLIENT)); assert!(missing_explicit.download.is_none());
        remove_custom(&key).await.unwrap();
    }

    #[tokio::test]
    async fn private_import_never_masks_an_uninstalled_official_id() {
        let id = format!("audit-local-{}", uuid::Uuid::new_v4().simple());
        let client = reqwest::Client::new();
        // Import before the vanilla client/JSON exists, exactly as in the GUI.
        let key = add_custom(&id, "1.21.1", None, None).await.unwrap();
        let official = location(&client, &id).await.unwrap();
        let local = location(&client, &key).await.unwrap();
        assert_ne!(local.json(), official.json());
        assert!(!official.json().exists());
        assert!(local.json().is_file());
        assert_eq!(fetch_json(&client, &key).await.unwrap().id, key);
        let sample = serde_json::json!({"id": id, "mainClass":"vanilla.Main"});
        crate::store::write_json_atomic(&official.json(), &sample)
            .await
            .unwrap();
        assert_eq!(
            fetch_json(&client, &id)
                .await
                .unwrap()
                .main_class
                .as_deref(),
            Some("vanilla.Main")
        );
        let fixture = Entry {
            v: McVersion {
                id: id.clone(),
                kind: "release".into(),
                release_time: String::new(),
            },
            url: String::new(),
        };
        assert_eq!(
            catalog(vec![key.clone()], Ok(vec![fixture])).unwrap().len(),
            2
        );
        let offline = catalog(vec![key.clone()], err("Mojang offline")).unwrap();
        assert_eq!(offline[0].id, key);
        assert!(catalog(vec![], err("Mojang offline")).is_err());
        remove_custom(&key).await.unwrap();
        assert!(official.json().is_file());
        std::fs::remove_dir_all(official.dir).unwrap();
    }
    #[tokio::test]
    async fn failed_custom_copy_does_not_reserve_or_publish_the_id() {
        use std::io::Write;
        let id = format!("custom-test-{}", uuid::Uuid::new_v4().simple());
        let temp = paths::TempDir::new_in(&std::env::temp_dir(), "custom-fixture").unwrap();
        let input = temp.path().join("version.json");
        let missing = temp.path().join("missing.jar");
        let jar = temp.path().join("client.jar");
        std::fs::write(&input, r#"{"id":"stub","mainClass":"example.Main","downloads":{"client":{"url":"https://example.invalid/client.jar","size":3}}}"#).unwrap();
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&jar).unwrap());
        archive
            .start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        archive.write_all(b"Manifest-Version: 1.0\n").unwrap();
        archive.finish().unwrap();
        assert!(add_custom(&id, "", input.to_str(), missing.to_str())
            .await
            .is_err());
        assert!(!paths::version_dir(&id).exists());
        assert!(!custom_ids().await.contains(&id));
        let key = add_custom(&id, "", input.to_str(), jar.to_str())
            .await
            .unwrap();
        assert_eq!(key, local_key(&id));
        assert!(!paths::version_dir(&id).exists());
        let merged = merged(&reqwest::Client::new(), &key).await.unwrap();
        let client = merged.client.unwrap();
        assert!(client.download.is_none());
        assert_eq!(
            std::fs::read(client.path).unwrap(),
            std::fs::read(jar).unwrap()
        );
        remove_custom(&key).await.unwrap();
        assert!(!paths::version_dir(&key).exists());
        assert!(!paths::version_dir(&id).exists());
    }

    #[tokio::test]
    async fn removing_a_custom_parent_preserves_its_children() {
        let parent = add_custom(&format!("base-{}", uuid::Uuid::new_v4().simple()), "1.20.1", None, None).await.unwrap();
        let child = add_custom(&format!("child-{}", uuid::Uuid::new_v4().simple()), &parent, None, None).await.unwrap();
        assert!(remove_custom(&parent).await.unwrap_err().to_string().contains(&child));
        assert!(paths::version_json(&parent).exists());
        remove_custom(&child).await.unwrap();
        remove_custom(&parent).await.unwrap();
    }

    #[test]
    fn modern_parent_keeps_vm_arguments_but_honors_a_legacy_child_game_override() {
        let parse = |value| serde_json::from_value::<VersionJson>(value).unwrap();
        let parent = parse(serde_json::json!({"id":"modern","arguments":{
            "game":["--parent","parent-value"],"jvm":["-Dparent=true"]
        }}));
        let flat = |args: &[crate::mojang::rules::Arg]| crate::mojang::rules::flat_for(
            args, &Default::default(), std::env::consts::ARCH);
        let child = parse(serde_json::json!({"id":"legacy","inheritsFrom":"modern",
            "minecraftArguments":"--child \"a value\""}));
        let actual = merge(parent.clone(), child).arguments.unwrap();
        assert_eq!(flat(&actual.game), ["--child", "a value"]);
        assert_eq!(flat(&actual.jvm), ["-Dparent=true"]);

        let jvm_overlay = parse(serde_json::json!({"id":"jvm","inheritsFrom":"modern",
            "minecraftArguments":"--child fixture","arguments":{"jvm":["-Dchild=true"]}}));
        let actual = merge(parent.clone(), jvm_overlay).arguments.unwrap();
        assert_eq!(flat(&actual.game), ["--child", "fixture"]);
        assert_eq!(flat(&actual.jvm), ["-Dparent=true", "-Dchild=true"]);

        let no_override = parse(serde_json::json!({"id":"inherit","inheritsFrom":"modern"}));
        let actual = merge(parent.clone(), no_override).arguments.unwrap();
        assert_eq!(flat(&actual.game), ["--parent", "parent-value"]);

        let modern_overlay = parse(serde_json::json!({"id":"additive","inheritsFrom":"modern",
            "arguments":{"game":["--modern"]}}));
        let actual = merge(parent, modern_overlay).arguments.unwrap();
        assert_eq!(flat(&actual.game), ["--parent", "parent-value", "--modern"]);
    }

    #[test]
    fn modern_overlay_preserves_legacy_login_and_appends_game_arguments() {
        let base: VersionJson = serde_json::from_value(serde_json::json!({
            "id":"1.12.2","minecraftArguments":"--username ${auth_player_name} --gameDir ${game_directory}"
        })).unwrap();
        let child = serde_json::from_value(serde_json::json!({"id":"fixture",
            "inheritsFrom":"1.12.2","arguments":{"game":["--extra","42"]}})).unwrap();
        let joined = merge(base, child);
        assert_eq!(super::super::rules::flat_for(&joined.arguments.unwrap().game, &Default::default(), std::env::consts::ARCH),
            ["--username","${auth_player_name}","--gameDir","${game_directory}","--extra","42"]);
    }

    #[test]
    fn blocks_retiring_a_version_selected_in_an_instance() {
        let temp = paths::TempDir::new_in(&std::env::temp_dir(), "version-ref").unwrap();
        let instances = temp.path().join("instances"); let versions = temp.path().join("versions");
        let profile = instances.join("a"); std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("instance.json"), br#"{"name":"Fixture Player","mcVersion":"local~mine"}"#).unwrap();
        assert!(check_custom_references(&instances,&versions,"local~mine","local~mine").unwrap_err().to_string().contains("Fixture Player"));
        assert!(check_custom_references(&instances,&versions,"local~other","local~other").is_ok());
    }
    #[test]
    fn merge_keeps_explicit_local_client_and_inherits_base_when_missing() {
        let base = VersionJson {
            id: "26.2".into(),
            client: Some(ClientSource {
                path: std::path::PathBuf::from("versions/26.2/26.2.jar"),
                download: Some(ClientDownload::default()),
            }),
            ..Default::default()
        };
        let local = VersionJson {
            id: "my-build".into(),
            client: Some(ClientSource {
                path: std::path::PathBuf::from("versions/my-build/client.local.jar"),
                download: None,
            }),
            ..Default::default()
        };
        assert!(merge(base.clone(), local)
            .client
            .unwrap()
            .download
            .is_none());
        let inherited = merge(base, VersionJson::default()).client.unwrap();
        assert_eq!(
            inherited.path,
            std::path::PathBuf::from("versions/26.2/26.2.jar")
        );
        assert!(inherited.download.is_some());
    }

    #[test]
    fn minimal_custom_version_deserializes() {
        let version: VersionJson =
            serde_json::from_str(r#"{"id":"custom","inheritsFrom":"1.21.1"}"#).unwrap();
        assert!(version.libraries.is_empty());
        assert_eq!(version.inherits_from.as_deref(), Some("1.21.1"));
    }

    #[test]
    fn custom_id_cannot_alias_directories() {
        assert!(!valid_custom_id("."));
        assert!(!valid_custom_id(".."));
        assert!(!valid_custom_id("version."));
        assert!(!valid_custom_id("../version"));
        assert!(valid_custom_id("custom-1.21.1"));
    }
}
