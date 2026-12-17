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

static CACHE: once_cell::sync::Lazy<tokio::sync::Mutex<Option<(Instant, Vec<Entry>)>>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(None));

#[derive(serde::Deserialize)]
struct Manifest {
    versions: Vec<ManifestEntry>,
}

#[derive(serde::Deserialize)]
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
    {
        let guard = CACHE.lock().await;
        if let Some((at, list)) = guard.as_ref() {
            if at.elapsed().as_secs() < CACHE_TTL_SECS {
                return Ok(list.clone());
            }
        }
    }

    let text = http
        .get(MANIFEST_URL)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let manifest: Manifest = serde_json::from_str(&text)?;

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

    let mut guard = CACHE.lock().await;
    *guard = Some((Instant::now(), list.clone()));
    Ok(list)
}

/// Список версий для команды `list_mc_versions`: свои версии сверху.
pub async fn list(http: &reqwest::Client) -> Res<Vec<McVersion>> {
    let mut out: Vec<McVersion> = custom_ids()
        .await
        .into_iter()
        .map(|id| McVersion {
            id,
            kind: "custom".into(),
            release_time: String::new(),
        })
        .collect();
    for v in entries(http).await?.into_iter().map(|e| e.v) {
        if !out.iter().any(|c| c.id == v.id) {
            out.push(v);
        }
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
pub async fn custom_ids() -> Vec<String> {
    let mut ids = legacy_custom_ids().await;
    if let Ok(mut rd) = tokio::fs::read_dir(paths::versions_dir()).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let id = entry.file_name().to_string_lossy().into_owned();
            if valid_custom_id(&id)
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

/// Добавляет свою версию: свой `version.json` и, по желанию, client jar.
pub async fn add_custom(
    id: &str,
    base: &str,
    json_path: Option<&str>,
    jar_path: Option<&str>,
) -> Res<String> {
    let id = id.trim();
    if !valid_custom_id(id) {
        return err("Некорректный id версии: буквы, цифры, . _ - +");
    }
    let _operation = CUSTOM_WRITE_LOCK.lock().await;
    let dir = paths::version_dir(id);
    if std::fs::symlink_metadata(&dir).is_ok()
        || legacy_custom_ids().await.iter().any(|old| old == id)
    {
        return err("Версия с таким id уже существует");
    }

    let text = match json_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_path) => {
            let raw = tokio::fs::read_to_string(raw_path).await?;
            let mut v: serde_json::Value = serde_json::from_str(&raw)?;
            let obj = v
                .as_object_mut()
                .ok_or_else(|| AppError::Msg("version.json должен быть объектом".into()))?;
            obj.insert("id".into(), serde_json::Value::String(id.into()));
            if !obj.contains_key("inheritsFrom") {
                let base = base.trim();
                if !base.is_empty() {
                    obj.insert(
                        "inheritsFrom".into(),
                        serde_json::Value::String(base.into()),
                    );
                }
            }
            serde_json::to_string_pretty(&v)?
        }
        None => {
            let base = base.trim();
            if base.is_empty() {
                return err("Укажите базовую версию или version.json");
            }
            serde_json::json!({ "id": id, "inheritsFrom": base }).to_string()
        }
    };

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
    tokio::fs::write(pending.join(CUSTOM_MARKER), b"2").await?;
    std::fs::rename(pending, dir)?;
    Ok(id.to_string())
}

/// Удаляет свою версию вместе с папкой.
pub async fn remove_custom(id: &str) -> Res<()> {
    if !valid_custom_id(id) {
        return err("Некорректный id версии");
    }
    let _operation = CUSTOM_WRITE_LOCK.lock().await;
    let dir = paths::version_dir(id);
    let mut old = legacy_custom_ids().await;
    let was_in_list = old.iter().any(|x| x == id);
    if !was_in_list && !dir.join(CUSTOM_MARKER).is_file() {
        return err("Пользовательская версия не найдена");
    }
    let stage = paths::TempDir::new_in(&paths::versions_dir(), "remove-custom")?;
    let trash = stage.path().join(id);
    let moved = match std::fs::rename(&dir, &trash) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if was_in_list {
        old.retain(|x| x != id);
        if let Err(e) = crate::store::write_json_atomic(&custom_file(), &old).await {
            if moved && std::fs::rename(&trash, &dir).is_err() {
                let recovery = stage.path().to_path_buf();
                std::mem::forget(stage); // keep the imported JAR for recovery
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
    // The JAR and download metadata belong to the same hierarchy node.
    #[serde(skip)]
    pub(crate) client: Option<ClientSource>,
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
    if !valid_metadata_id(id) {
        return err("Некорректный id версии");
    }
    let path = paths::version_json(id);
    if tokio::fs::metadata(&path).await.is_ok() {
        let text = tokio::fs::read_to_string(&path).await?;
        return Ok(serde_json::from_str(&text)?);
    }

    let url = entries(http)
        .await?
        .into_iter()
        .find(|e| e.v.id == id)
        .map(|e| e.url)
        .ok_or_else(|| AppError::Msg(format!("Версия {id} не найдена в манифесте Mojang")))?;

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

/// Разрешает inheritsFrom, ограничивая глубину и обнаруживая циклы.
pub async fn merged(http: &reqwest::Client, id: &str) -> Res<VersionJson> {
    let mut seen = HashSet::new();
    let mut chain = Vec::new();
    let mut next = id.to_string();
    let custom: HashSet<_> = custom_ids().await.into_iter().collect();
    loop {
        if chain.len() >= 64 || !seen.insert(next.clone()) {
            return err("Циклическое или слишком глубокое наследование версий Minecraft");
        }
        let mut version = fetch_json(http, &next).await?;
        let old_path = paths::version_jar(&next);
        let local = paths::version_dir(&next).join(CUSTOM_CLIENT);
        version.client = if custom.contains(&next) && local.is_file() {
            Some(ClientSource {
                path: local,
                download: None,
            })
        } else if custom.contains(&next) && old_path.is_file() {
            // Preserve imports created by older versions of the launcher.
            Some(ClientSource {
                path: old_path,
                download: None,
            })
        } else {
            version
                .downloads
                .as_ref()
                .and_then(|d| d.client.clone())
                .map(|download| ClientSource {
                    path: old_path,
                    download: Some(download),
                })
        };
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

    child.arguments = match (parent.arguments, child.arguments) {
        (Some(p), Some(c)) => {
            let mut jvm = p.jvm;
            jvm.extend(c.jvm);
            let mut game = p.game;
            game.extend(c.game);
            Some(Arguments { game, jvm })
        }
        (Some(p), None) => Some(p),
        (None, Some(c)) => Some(c),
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
    if child.minecraft_arguments.is_none() {
        child.minecraft_arguments = parent.minecraft_arguments;
    }

    child
}

#[cfg(test)]
mod tests {
    use super::*;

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
        add_custom(&id, "", input.to_str(), jar.to_str())
            .await
            .unwrap();
        let merged = merged(&reqwest::Client::new(), &id).await.unwrap();
        let client = merged.client.unwrap();
        assert!(client.download.is_none());
        assert_eq!(
            std::fs::read(client.path).unwrap(),
            std::fs::read(jar).unwrap()
        );
        remove_custom(&id).await.unwrap();
        assert!(!paths::version_dir(&id).exists());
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
