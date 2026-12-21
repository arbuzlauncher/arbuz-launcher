//! Вкладка «Сборка»: манифест модпака, редактор конфигов, проверка и экспорт.
//!
//! Метаданные модов читаются прямо из jar-архивов (`fabric.mod.json`,
//! `quilt.mod.json`, `META-INF/mods.toml`), поэтому конфиги можно привязать к
//! конкретному моду без интернета и без внешних индексов.

use crate::error::{err, AppError, Res};
use crate::models::{default_java, Instance, Loader};
use crate::paths;
use crate::store;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Больше этого файл конфигурации не открываем: это уже не конфиг.
const MAX_CFG: u64 = 2 * 1024 * 1024;

/// Где ищем конфиги.
const CFG_DIRS: [&str; 2] = ["config", "defaultconfigs"];

/// Расширения, которые считаем текстовыми конфигами.
const CFG_EXT: [&str; 12] = [
    "toml", "json", "json5", "yaml", "yml", "cfg", "conf", "properties", "txt", "ini", "hocon",
    "xml",
];

// ---------------------------------------------------------------------------
// Модели
// ---------------------------------------------------------------------------

/// Манифест сборки (`instances/<id>/pack.json`).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct PackManifest {
    pub name: String,
    pub version: String,
    pub author: String,
    pub summary: String,
    pub description: String,
    /// Имя файла иконки внутри папки профиля (необязательно).
    pub icon: Option<String>,
}

impl Default for PackManifest {
    fn default() -> Self {
        Self {
            name: String::new(),
            version: "1.0.0".into(),
            author: String::new(),
            summary: String::new(),
            description: String::new(),
            icon: None,
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PackInfo {
    pub id: String,
    /// Имя профиля (может отличаться от имени сборки).
    pub name: String,
    pub manifest: PackManifest,
    pub mc_version: String,
    pub loader: String,
    pub loader_version: Option<String>,
    /// Включённые моды.
    pub mods: usize,
    /// Все jar-файлы, включая выключенные.
    pub mods_total: usize,
    pub configs: usize,
    pub size_bytes: u64,
    /// Абсолютный путь к иконке профиля/сборки.
    pub icon: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConfigEntry {
    /// Путь от `minecraft/`, например `config/create-common.toml`.
    pub path: String,
    pub size: u64,
    /// Расширение без точки: toml | json | yaml …
    pub kind: String,
    pub mod_id: Option<String>,
    pub mod_name: Option<String>,
}

/// The game folder this document was read from, not just its relative file path.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConfigBinding {
    game_dir: Option<String>,
    game_dir_binding: Option<String>,
}

impl ConfigBinding {
    fn from_instance(inst: &Instance) -> Self {
        Self {
            game_dir: inst.game_dir.clone(),
            game_dir_binding: inst.game_dir_binding.clone(),
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDoc {
    pub path: String,
    pub content: String,
    pub size: u64,
    pub binding: ConfigBinding,
    /// Есть ли резервная копия (файл сохранялся через лаунчер).
    pub has_backup: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PackIssue {
    /// error | warn | info
    pub severity: String,
    pub title: String,
    pub detail: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub path: String,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default)]
struct ModFormat {
    loader: String,
    id: String,
    name: String,
    version: String,
    /// IDs declared by this archive itself (not bundled dependencies).
    ids: Vec<String>,
    depends: Vec<String>,
    provides: Vec<String>,
    requirements: Vec<(String, Vec<String>)>,
    // Versioned identities belong to the declaring module, not its containing archive.
    direct_versions: Vec<(String, String)>,
    nested_versions: Vec<(String, String)>,
    bundled: Vec<ModFormat>,
    // Fabric 'breaks' is compulsory; 'conflicts' is advisory.
    incompatibilities: Vec<(String, Vec<String>, bool)>,
    server_only: bool,
}

/// Метаданные установленного мода.
#[derive(Clone, Debug)]
struct ModMeta {
    id: String,
    name: String,
    /// Путь от `minecraft/`: `mods/foo.jar`.
    file: String,
    enabled: bool,
    /// Версия из метаданных (пусто, если её нет или это заглушка сборки).
    version: String,
    /// Загрузчик, для которого собран мод: fabric | quilt | forge | neoforge.
    loader: Option<String>,
    /// id зависимостей.
    depends: Vec<String>,
    /// id, которые мод предоставляет (модули Fabric API и т.п.).
    provides: Vec<String>,
    formats: Vec<ModFormat>,
    ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// Кэш метаданных jar: вкладка открывается часто, а zip-архивы читать дорого.
// ---------------------------------------------------------------------------

type CachedMod = (u128, u64, ModMeta);

static MOD_CACHE: Lazy<Mutex<HashMap<PathBuf, CachedMod>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn stamp(path: &Path) -> (u128, u64) {
    match std::fs::metadata(path) {
        Ok(m) => (
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            m.len(),
        ),
        Err(_) => (0, 0),
    }
}

// ---------------------------------------------------------------------------
// Загрузка профиля
// ---------------------------------------------------------------------------

async fn load(id: &str) -> Res<Instance> {
    paths::validate_instance_id(id)?;
    store::read_instance(id).await
}

fn loader_key(l: Loader) -> &'static str {
    match l {
        Loader::Vanilla => "vanilla",
        Loader::Fabric => "fabric",
        Loader::Forge => "forge",
        Loader::Neoforge => "neoforge",
        Loader::Quilt => "quilt",
    }
}

// ---------------------------------------------------------------------------
// Манифест
// ---------------------------------------------------------------------------

fn cut(s: &str, n: usize) -> String {
    s.trim().chars().take(n).collect()
}

fn sanitize_manifest(m: &mut PackManifest) {
    let name = cut(&m.name, 100);
    let version = cut(&m.version, 40);
    let author = cut(&m.author, 100);
    let summary = cut(&m.summary, 300);
    let description: String = m.description.trim().chars().take(20_000).collect();
    m.name = name;
    m.version = if version.is_empty() { "1.0.0".into() } else { version };
    m.author = author;
    m.summary = summary;
    m.description = description;
    m.icon = m
        .icon
        .take()
        .and_then(|s| Path::new(s.trim()).file_name().map(|n| n.to_string_lossy().to_string()))
        .filter(|s| !s.is_empty());
}

/// Restore only Arbuz Studio's optional text metadata. A third party's unrelated
/// pack.json is not a profile configuration file. File references are never
/// imported from this sidecar (the exporters do not bundle a profile icon).
pub(crate) async fn import_sidecar(stage: &Path, bytes: &[u8]) -> Res<()> {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else { return Ok(()); };
    if !["name", "version", "author", "summary", "description"].iter()
        .all(|key| value.get(*key).is_some_and(Value::is_string)) { return Ok(()); }
    let mut manifest = PackManifest {
        name: value["name"].as_str().unwrap().into(), version: value["version"].as_str().unwrap().into(),
        author: value["author"].as_str().unwrap().into(), summary: value["summary"].as_str().unwrap().into(),
        description: value["description"].as_str().unwrap().into(), icon: None,
    };
    sanitize_manifest(&mut manifest);
    store::write_json_atomic(&stage.join("pack.json"), &manifest).await
}

pub(crate) const MAX_SIDECAR: u64 = 256 * 1024;

async fn read_manifest(inst: &Instance) -> Res<PackManifest> {
    let path = paths::instance_dir(&inst.id).join("pack.json");
    let mut m: PackManifest = store::read_json(&path).await.map_err(|e| AppError::Msg(format!(
        "Не удалось прочитать pack.json. Существующий файл оставлен без изменений: {e}"
    )))?;
    if m.name.trim().is_empty() {
        m.name = inst.name.clone();
    }
    sanitize_manifest(&mut m);
    Ok(m)
}

/// Сохраняет манифест и возвращает свежую информацию о сборке.
pub async fn save(id: &str, mut manifest: PackManifest) -> Res<PackInfo> {
    let inst = load(id).await?;
    // Default is legitimate only for a missing manifest, not an unreadable one.
    read_manifest(&inst).await?;
    sanitize_manifest(&mut manifest);
    if manifest.name.is_empty() {
        manifest.name = inst.name.clone();
    }
    store::write_json_atomic(&paths::instance_dir(&inst.id).join("pack.json"), &manifest).await?;
    info(id).await
}

// ---------------------------------------------------------------------------
// Информация о сборке
// ---------------------------------------------------------------------------

pub async fn info(id: &str) -> Res<PackInfo> {
    let inst = load(id).await?;
    let manifest = read_manifest(&inst).await?;
    let mods = scan_mods(&inst);
    let configs = collect_configs(&inst, &mods);
    let game = paths::instance_minecraft_dir(&inst.id);

    let mut size = 0u64;
    for d in ["mods", "config", "defaultconfigs", "resourcepacks", "shaderpacks"] {
        size += dir_size(&game.join(d));
    }

    let icon = manifest
        .icon
        .clone()
        .or_else(|| inst.icon.clone())
        .map(|f| paths::instance_icon(&inst.id, &f))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().to_string());

    Ok(PackInfo {
        id: inst.id.clone(),
        name: inst.name.clone(),
        mc_version: inst.mc_version.clone(),
        loader: loader_key(inst.loader).into(),
        loader_version: detect_loader_version(&inst),
        mods: mods.iter().filter(|m| m.enabled).count(),
        mods_total: mods.len(),
        configs: configs.len(),
        size_bytes: size,
        manifest,
        icon,
    })
}

fn dir_size(root: &Path) -> u64 {
    if !root.is_dir() {
        return 0;
    }
    walkdir::WalkDir::new(root)
        .max_depth(10)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Версия загрузчика: поле профиля, иначе шапка `logs/latest.log`.
fn detect_loader_version(inst: &Instance) -> Option<String> {
    if let Some(v) = &inst.loader_version {
        let v = v.trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    let log = paths::instance_minecraft_dir(&inst.id)
        .join("logs")
        .join("latest.log");
    let mut raw = Vec::new();
    std::fs::File::open(&log).ok()?.take(8192).read_to_end(&mut raw).ok()?;
    paired_loader_version(&String::from_utf8_lossy(&raw), &inst.mc_version, inst.loader)
}

/// Only a line identifying both the Minecraft version and the loader can
/// become a portable pin. The log may be from before the last profile edit.
fn paired_loader_version(log: &str, minecraft: &str, loader: Loader) -> Option<String> {
    const VERSION: &str = r"([0-9][A-Za-z0-9._+\-]*)";
    let (main, arguments) = match loader {
        Loader::Fabric => (Some(format!(r"Loading Minecraft (\S+) with Fabric Loader {VERSION}")), None),
        Loader::Quilt => (Some(format!(r"Loading Minecraft (\S+) with Quilt Loader {VERSION}")), None),
        Loader::Forge | Loader::Neoforge => {
            let (name, key) = if loader == Loader::Forge { ("Forge", "forgeVersion") }
                else { ("NeoForge", "neoForgeVersion") };
            (Some(format!(r"(?i)\b{name} mod loading, version {VERSION}, for MC (\S+)")),
                Some(format!(r"(?:^|[\s\[,])--fml\.{key}(?:,\s*|\s+|=){VERSION}\b")))
        }
        Loader::Vanilla => return None,
    };
    let main = main.and_then(|p| regex::Regex::new(&p).ok());
    let arg_loader = arguments.and_then(|p| regex::Regex::new(&p).ok());
    let arg_mc = regex::Regex::new(r"(?:^|[\s\[,])--fml\.mcVersion(?:,\s*|\s+|=)([^,\]\s]+)").ok();
    for line in log.lines() {
        if let Some(pair) = main.as_ref().and_then(|r| r.captures(line)) {
            let (mc, pin) = if matches!(loader, Loader::Forge | Loader::Neoforge) {
                (&pair[2], &pair[1])
            } else { (&pair[1], &pair[2]) };
            // Forge's status line may end the MC field with a comma.
            if mc.trim_end_matches(',') == minecraft {
                return Some(pin.to_owned());
            }
        }
        if line.contains("ModLauncher running") {
            if let (Some(game), Some(pin)) = (arg_mc.as_ref().and_then(|r| r.captures(line)),
                arg_loader.as_ref().and_then(|r| r.captures(line))) {
                if &game[1] == minecraft {
                    return Some(pin[1].to_owned());
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Моды и их метаданные
// ---------------------------------------------------------------------------

fn scan_mods(inst: &Instance) -> Vec<ModMeta> {
    scan_mod_dir(&paths::instance_minecraft_dir(&inst.id).join("mods"))
}

fn scan_mod_dir(dir: &Path) -> Vec<ModMeta> {
    read_mod_dir(dir, false).unwrap_or_default()
}

fn read_mod_dir(dir: &Path, strict: bool) -> Res<Vec<ModMeta>> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for e in rd {
        let p = match e {
            Ok(entry) => entry.path(),
            Err(e) if strict => return Err(e.into()),
            Err(_) => continue,
        };
        let Some(raw) = p.file_name().and_then(|s| s.to_str()) else { continue };
        let (base, enabled) = raw.strip_suffix(".disabled").map_or((raw, true), |b| (b, false));
        if !base.to_ascii_lowercase().ends_with(".jar") { continue; }
        match std::fs::metadata(&p) {
            Ok(meta) if meta.is_file() => {}
            Err(e) if strict => return Err(e.into()),
            _ => continue,
        }
        out.push(mod_meta(&p, &format!("mods/{base}"), enabled));
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.file.cmp(&b.file)));
    Ok(out)
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ModRuntime {
    loader: Loader,
    loader_version: Option<String>,
    mc: String,
    // A custom executable has no verified major version at preflight.
    java: Option<String>,
}

impl From<&Instance> for ModRuntime {
    fn from(inst: &Instance) -> Self {
        Self {loader: inst.loader, loader_version: inst.loader_version.clone(), mc: inst.mc_version.clone(),
            java: inst.java_path.is_none().then(|| inst.java_major.to_string())}
    }
}

/// Compare complete pre/post-transaction views, including untracked mods and
/// pure removals. A broken existing profile may still receive unrelated updates.
pub(crate) fn check_staged_mod_dependencies(
    game: &Path, stage: &Path, removed: &std::collections::BTreeSet<String>,
    old: &ModRuntime, new: &ModRuntime,
) -> Res<()> {
    let staged = read_mod_dir(&stage.join("mods"), true)?;
    if old == new && staged.is_empty() && !removed.iter().any(|r| r.starts_with("mods/")) { return Ok(()); }
    let before = read_mod_dir(&game.join("mods"), true)?;
    let physical = |m: &ModMeta| if m.enabled {m.file.clone()} else {format!("{}.disabled",m.file)};
    let incoming: HashSet<_> = staged.iter().map(physical).collect();
    let mut after: Vec<_> = before.iter().filter(|m| {
        let path = physical(m);
        !removed.contains(&path) && !incoming.contains(&path)
    }).cloned().collect();
    after.extend(staged);
    let errors = |mods: &[ModMeta], runtime: &ModRuntime| {
        analyze_with_game(mods, loader_key(runtime.loader), runtime.loader_version.as_deref(),
            Some(&runtime.mc), runtime.java.as_deref()).into_iter()
            .filter(|c| c.severity == "error" && matches!(c.kind.as_str(),
                "missing_dep" | "disabled_dep" | "dependency_version" | "duplicate" | "breaks" | "loader"))
    };
    let known: HashMap<_,_> = errors(&before, old).map(|c| (c.id, c.actions.len())).collect();
    if let Some(c) = errors(&after, new).find(|c| {
        !known.get(&c.id).is_some_and(|count| c.kind != "duplicate" || *count >= c.actions.len())
    }) {
        return err(format!("Установка нарушит совместимость: {} {} Профиль не изменён.", c.title, c.detail));
    }
    Ok(())
}

fn mod_meta(path: &Path, rel: &str, enabled: bool) -> ModMeta {
    let (mtime, len) = stamp(path);
    if let Some((mt, ln, cached)) = MOD_CACHE
        .lock()
        .ok()
        .and_then(|c| c.get(path).cloned())
    {
        if mt == mtime && ln == len {
            let mut m = cached;
            m.file = rel.to_string();
            m.enabled = enabled;
            return m;
        }
    }
    let meta = read_mod_meta(path, rel, enabled);
    if let Ok(mut c) = MOD_CACHE.lock() {
        if c.len() > 4000 {
            c.clear();
        }
        c.insert(path.to_path_buf(), (mtime, len, meta.clone()));
    }
    meta
}

fn clean_id(stem: &str) -> String {
    let mut out = String::with_capacity(stem.len());
    let mut dash = false;
    for ch in stem.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// Версия из метаданных: заглушки вида `${version}` из Gradle ничего не значат.
fn clean_ver(v: &str) -> String {
    let v = v.trim();
    if v.is_empty() || v.contains("${") {
        String::new()
    } else {
        v.chars().take(40).collect()
    }
}

fn read_bounded<R: Read + std::io::Seek>(z: &mut zip::ZipArchive<R>, path: &str, max: u64) -> Option<Vec<u8>> {
    let entry = z.by_name(path).ok()?;
    if entry.size() > max { return None; }
    let mut bytes = Vec::new();
    entry.take(max + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max).then_some(bytes)
}

/// Gson/Fabric accepts raw control characters inside metadata strings.
/// Retry with those characters escaped, without guessing or changing fields.
fn parse_metadata_json(bytes: &[u8]) -> Option<Value> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if let Ok(v) = serde_json::from_slice(bytes) { return Some(v); }
    let mut repaired = Vec::with_capacity(bytes.len());
    let mut quoted = false;
    let mut escaped = false;
    for &b in bytes {
        if escaped { repaired.push(b); escaped = false; continue; }
        if b == b'"' { quoted = !quoted; }
        if quoted && b == b'\\' { escaped = true; }
        if quoted && b < 0x20 {
            repaired.extend_from_slice(format!("\\u{:04x}", b).as_bytes());
        } else {
            repaired.push(b);
        }
    }
    serde_json::from_slice(&repaired).ok()
}

fn json_id(v: &Value) -> Option<String> {
    v.as_str().or_else(|| v.get("id").and_then(Value::as_str)).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn metadata_formats<R: Read + std::io::Seek>(z: &mut zip::ZipArchive<R>, depth: u8, budget: &mut u64) -> Vec<ModFormat> {
    let mut variants: Vec<(ModFormat, Vec<String>)> = Vec::new();
    for (path, loader) in [("fabric.mod.json", "fabric"), ("quilt.mod.json", "quilt")] {
        let Some(v) = read_bounded(z, path, MAX_CFG).and_then(|b| parse_metadata_json(&b)) else { continue };
        let q = if loader == "quilt" { &v["quilt_loader"] } else { &v };
        let Some(id) = q["id"].as_str().filter(|id| !id.is_empty()) else { continue };
        let mut m = ModFormat {
            loader: loader.into(), id: id.into(), ids: vec![id.into()],
            name: q["name"].as_str().or_else(|| q["metadata"]["name"].as_str()).unwrap_or(id).into(),
            version: clean_ver(q["version"].as_str().unwrap_or("")),
            ..Default::default()
        };
        m.direct_versions.push((id.into(), m.version.clone()));
        if loader == "fabric" {
            m.server_only = q["environment"].as_str() == Some("server");
            for (field, hard) in [("breaks", true), ("conflicts", false)] {
                if let Some(deps) = q[field].as_object() {
                    m.incompatibilities.extend(deps.iter().map(|(id,v)| (id.clone(),predicates(v),hard)));
                }
            }
            if let Some(deps) = q["depends"].as_object() {
                for (id, value) in deps {m.depends.push(id.clone()); m.requirements.push((id.clone(),predicates(value)));}
            }
        } else if let Some(deps) = q["depends"].as_array() {
            // Conditional/alternative Quilt dependencies cannot be treated as
            // unconditional required IDs without resolving their expressions.
            for d in deps.iter().filter(|d| d["optional"].as_bool() != Some(true) && d.get("unless").is_none()) {
                if let Some(id)=json_id(d) {m.depends.push(id.clone());if let Some(v)=d.get("versions"){m.requirements.push((id,predicates(v)));}}
            }
        }
        if let Some(p) = q["provides"].as_array() {
            for alias in p {
                if let Some(id) = json_id(alias) {
                    let version = if loader == "fabric" {m.version.clone()}
                        else {alias["version"].as_str().map(clean_ver).unwrap_or_default()};
                    m.direct_versions.push((id.clone(), version));
                    m.provides.push(id);
                }
            }
        }
        let jars = q["jars"].as_array().map(|a| a.iter().filter_map(|j| j.as_str().or_else(|| j["file"].as_str())).map(str::to_owned).collect()).unwrap_or_default();
        variants.push((m, jars));
    }
    for (path, loader) in [("META-INF/neoforge.mods.toml", "neoforge"), ("META-INF/mods.toml", "forge")] {
        let Some(t) = read_bounded(z, path, MAX_CFG).and_then(|b| String::from_utf8(b).ok()).and_then(|s| toml::from_str::<toml::Value>(&s).ok()) else { continue };
        let Some(modules) = t.get("mods").and_then(|x| x.as_array()) else { continue };
        let ids: Vec<String> = modules.iter().filter_map(|m| m.get("modId").and_then(|x| x.as_str())).map(str::to_owned).collect();
        let Some(id) = ids.first() else { continue };
        let first = &modules[0];
        let mut m = ModFormat {loader:loader.into(),id:id.clone(), ids:ids.clone(),name:first.get("displayName").and_then(|v|v.as_str()).unwrap_or(id).into(),version:clean_ver(first.get("version").and_then(|v|v.as_str()).unwrap_or("")),..Default::default()};
        for module in modules {
            if let Some(id) = module.get("modId").and_then(|v|v.as_str()) {
                m.direct_versions.push((id.to_owned(), clean_ver(module.get("version").and_then(|v|v.as_str()).unwrap_or_default())));
            }
        }
        if let Some(deps) = t.get("dependencies").and_then(|v| v.as_table()) {
            for id in &ids {
                if let Some(list) = deps.get(id).and_then(|v| v.as_array()) {
                    for d in list {
                        if d.get("side").and_then(|v| v.as_str()).is_some_and(|s| s.eq_ignore_ascii_case("server")) { continue; }
                        let Some(dep) = d.get("modId").and_then(|v| v.as_str()) else { continue; };
                        let range = d.get("versionRange").and_then(|v| v.as_str()).filter(|v| !v.is_empty());
                        match d.get("type").and_then(|v| v.as_str()) {
                            Some("incompatible") => m.incompatibilities.push((dep.into(), vec![range.unwrap_or("*").into()], true)),
                            Some("required") | None if d.get("mandatory").and_then(|v| v.as_bool()) != Some(false) => {
                                m.depends.push(dep.into());
                                if let Some(range) = range { m.requirements.push((dep.into(), vec![range.into()])); }
                            }
                            _ => {} // optional, discouraged and unknown relations are not blockers
                        }
                    }
                }
            }
        }
        // Old NeoForge versions used mods.toml; a mandatory neoforge dependency
        // identifies that format, not Forge.
        if loader == "forge" && m.depends.iter().any(|id| id == "neoforge") { m.loader = "neoforge".into(); }
        let jars = read_bounded(z, "META-INF/jarjar/metadata.json", MAX_CFG).and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["jars"].as_array().map(|a| a.iter().filter_map(|j|j["path"].as_str()).map(str::to_owned).collect())).unwrap_or_default();
        variants.push((m, jars));
    }
    for (m, jars) in &mut variants {
        m.ids.sort(); m.ids.dedup();
        if m.server_only { continue; } // do not spend the client scan budget on its descendants
        for path in jars.iter().filter(|_| depth < 4) {
            let Some(b) = read_bounded(z, path, (*budget).min(64 * 1024 * 1024)) else { continue };
            *budget = budget.saturating_sub(b.len() as u64);
            let Ok(mut nested) = zip::ZipArchive::new(std::io::Cursor::new(b)) else { continue };
            let formats = metadata_formats(&mut nested, depth + 1, budget);
            if let Some(n) = select_format(&formats, &m.loader).filter(|n| !n.server_only) {
                // Keep the declaring module and its subtree intact until the
                // active profile's top-level alternatives have been selected.
                m.bundled.push(n.clone());
            }
        }
        m.depends.sort(); m.depends.dedup();
        m.provides.sort(); m.provides.dedup();
    }
    variants.into_iter().map(|(m,_)|m).collect()
}

/// Stable IDs declared by the archive itself. Never guess from its filename,
/// bundled libraries or provided aliases when carrying a user's disabled state.
pub(crate) fn declared_mod_ids(path: &Path) -> std::collections::BTreeSet<String> {
    let Some(mut z) = std::fs::File::open(path).ok().and_then(|f| zip::ZipArchive::new(f).ok()) else {
        return Default::default();
    };
    metadata_formats(&mut z, 4, &mut 0).into_iter().flat_map(|m| m.ids).collect()
}

fn format_index(formats: &[ModFormat], loader: &str) -> Option<usize> {
    formats.iter().position(|m| m.loader == loader)
        .or_else(|| (loader == "quilt").then(|| formats.iter().position(|m| m.loader == "fabric")).flatten())
}

fn select_format<'a>(formats: &'a [ModFormat], loader: &str) -> Option<&'a ModFormat> {
    format_index(formats, loader).map(|i| &formats[i])
}

fn read_mod_meta(path: &Path, rel: &str, enabled: bool) -> ModMeta {
    let stem = Path::new(rel).file_stem().map(|s|s.to_string_lossy().to_string()).unwrap_or_default();
    let mut m = ModMeta { id: clean_id(&stem), name: stem, file:rel.into(), enabled,
        version:String::new(), loader:None, depends:vec![], provides:vec![], formats:vec![], ids:vec![] };
    if let Ok(file) = std::fs::File::open(path) {
        if let Ok(mut z) = zip::ZipArchive::new(file) {
            m.formats = metadata_formats(&mut z, 0, &mut (256 * 1024 * 1024));
        }
    }
    if let Some(f) = m.formats.first().cloned() { apply_format(&mut m, &f); }
    m
}

fn apply_format(m: &mut ModMeta, f: &ModFormat) {
    m.id = f.id.clone(); m.name = f.name.clone(); m.version = f.version.clone();
    m.loader = Some(f.loader.clone()); m.ids = f.ids.clone();
    m.depends = f.depends.clone(); m.provides = f.provides.clone();
}

// ---------------------------------------------------------------------------
// Конфиги
// ---------------------------------------------------------------------------

fn collect_configs(inst: &Instance, mods: &[ModMeta]) -> Vec<ConfigEntry> {
    let game = paths::instance_minecraft_dir(&inst.id);
    let mut out: Vec<ConfigEntry> = Vec::new();
    for base in CFG_DIRS {
        let root = game.join(base);
        if !root.is_dir() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&root)
            .max_depth(6)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let low = name.to_ascii_lowercase();
            if name.starts_with('.') || low.ends_with(".bak") || low.ends_with(".tmp") {
                continue;
            }
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if !CFG_EXT.contains(&ext.as_str()) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if size > MAX_CFG {
                continue;
            }
            let Ok(rel) = p.strip_prefix(&game) else {
                continue;
            };
            let rel = crate::content::rel_slash(rel);
            let (mod_id, mod_name) = match_mod(&rel, mods);
            out.push(ConfigEntry {
                path: rel,
                size,
                kind: ext,
                mod_id,
                mod_name,
            });
            if out.len() >= 4000 {
                break;
            }
        }
    }
    out.sort_by(|a, b| a.path.to_lowercase().cmp(&b.path.to_lowercase()));
    out
}

/// Нормализует строку для мягкого сравнения: `Iris Shaders` = `iris-shaders`.
fn norm_path(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Ищет мод, которому принадлежит файл конфигурации.
fn match_mod(rel: &str, mods: &[ModMeta]) -> (Option<String>, Option<String>) {
    let low = rel.replace('\\', "/").to_ascii_lowercase();
    let npath = norm_path(&low);
    let segs: Vec<&str> = low.split('/').collect();
    let file = segs.last().copied().unwrap_or("");
    let stem = file.rsplit_once('.').map(|(a, _)| a).unwrap_or(file);
    let nstem = norm_path(stem);
    let dirs = &segs[..segs.len().saturating_sub(1)];

    // 1. Папка внутри config/ совпадает с id мода.
    for m in mods {
        let idn = norm_path(&m.id);
        if idn.len() < 3 {
            continue;
        }
        if dirs.iter().any(|s| norm_path(s) == idn) {
            return (Some(m.id.clone()), Some(m.name.clone()));
        }
    }

    // 2. Имя файла начинается с id: `create-common`, `create_common`, `create.toml`.
    for m in mods {
        let idn = norm_path(&m.id);
        if idn.len() < 3 {
            continue;
        }
        let sep = stem.starts_with(&format!("{}-", m.id))
            || stem.starts_with(&format!("{}_", m.id))
            || stem.starts_with(&format!("{}.", m.id));
        if nstem == idn || sep {
            return (Some(m.id.clone()), Some(m.name.clone()));
        }
    }

    // 3. id входит в имя файла — берём самый длинный (меньше ложных срабатываний).
    let mut best: Option<&ModMeta> = None;
    for m in mods {
        let idn = norm_path(&m.id);
        if idn.len() < 3 || !nstem.contains(&idn) {
            continue;
        }
        if best
            .map(|b| norm_path(&b.id).len() < idn.len())
            .unwrap_or(true)
        {
            best = Some(m);
        }
    }
    if let Some(m) = best {
        return (Some(m.id.clone()), Some(m.name.clone()));
    }

    // 4. Отображаемое имя мода в пути.
    let mut best: Option<&ModMeta> = None;
    for m in mods {
        let n = norm_path(&m.name);
        if n.len() < 5 || n == norm_path(&m.id) || !npath.contains(&n) {
            continue;
        }
        if best.map(|b| b.name.len() < m.name.len()).unwrap_or(true) {
            best = Some(m);
        }
    }
    if let Some(m) = best {
        return (Some(m.id.clone()), Some(m.name.clone()));
    }
    (None, None)
}

/// Список конфигов профиля.
pub async fn configs(id: &str) -> Res<Vec<ConfigEntry>> {
    let inst = load(id).await?;
    let mods = scan_mods(&inst);
    Ok(collect_configs(&inst, &mods))
}

fn cfg_path(id: &str, rel: &str) -> Res<PathBuf> {
    let low = rel.replace('\\', "/").to_ascii_lowercase();
    if !CFG_DIRS.iter().any(|d| low.starts_with(&format!("{d}/"))) {
        return err("Редактировать можно только файлы из config/");
    }
    let game = paths::instance_minecraft_dir(id);
    let path = crate::content::safe_join(&game, rel)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !CFG_EXT.contains(&ext.as_str()) {
        return err("Это не текстовый файл конфигурации");
    }
    Ok(path)
}

fn bak(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".bak");
    PathBuf::from(s)
}

async fn read_doc(inst: &Instance, rel: &str) -> Res<ConfigDoc> {
    let path = cfg_path(&inst.id, rel)?;
    let meta = match tokio::fs::metadata(&path).await {
        Ok(m) => m,
        Err(_) => return err("Файл конфигурации не найден"),
    };
    if meta.len() > MAX_CFG {
        return err("Файл слишком большой для редактора");
    }
    let bytes = tokio::fs::read(&path).await?;
    let content = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return err("Файл не является текстом UTF-8"),
    };
    Ok(ConfigDoc {
        path: rel.to_string(),
        size: meta.len(),
        content,
        binding: ConfigBinding::from_instance(inst),
        has_backup: bak(&path).is_file(),
    })
}

pub async fn read_config(id: &str, rel: &str) -> Res<ConfigDoc> {
    let inst = load(id).await?;
    require_config_directory(&inst)?;
    read_doc(&inst, rel).await
}

fn require_config_directory(inst: &Instance) -> Res<()> {
    crate::gamedir::require_bound_game_directory(
        &paths::instance_minecraft_dir(&inst.id),
        inst.game_dir.as_deref(),
        inst.game_dir_binding.as_deref(),
    )
}

fn check_config_binding(inst: &Instance, binding: &ConfigBinding) -> Res<()> {
    if &ConfigBinding::from_instance(inst) != binding {
        return err("Папка игры изменилась. Откройте конфиг заново перед записью.");
    }
    require_config_directory(inst)
}

async fn write_text_atomic(path: &Path, data: &[u8]) -> Res<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    if let Err(e) = tokio::fs::write(&tmp, data).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    let mut last: Option<std::io::Error> = None;
    for attempt in 0..4u64 {
        match tokio::fs::rename(&tmp, path).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(std::time::Duration::from_millis(20 * (attempt + 1))).await;
            }
        }
    }
    let _ = tokio::fs::remove_file(&tmp).await;
    match last {
        Some(e) => Err(e.into()),
        None => err("Не удалось сохранить файл"),
    }
}

async fn config_disk_bytes(path: &Path) -> Res<Option<Vec<u8>>> {
    use tokio::io::AsyncReadExt;
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CFG + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > MAX_CFG {
        return err("Файл слишком большой для редактора");
    }
    Ok(Some(bytes))
}

fn config_write_conflict() -> AppError {
    AppError::Msg("Файл конфигурации изменился на диске. Сравните с текущей версией перед записью.".into())
}

fn check_config_baseline(old: Option<&[u8]>, expected: Option<&str>) -> Res<()> {
    if expected.is_some_and(|text| old != Some(text.as_bytes())) {
        return Err(config_write_conflict());
    }
    Ok(())
}

pub async fn save_config(id: &str, rel: &str, content: &str, expected: Option<&str>, binding: &ConfigBinding) -> Res<ConfigDoc> {
    let inst = load(id).await?;
    check_config_binding(&inst, binding)?;
    let path = cfg_path(id, rel)?;
    if content.len() as u64 > MAX_CFG {
        return err("Файл слишком большой для редактора");
    }
    let old = config_disk_bytes(&path).await?;
    check_config_baseline(old.as_deref(), expected)?;
    if let Some(old) = &old {
        if old.as_slice() == content.as_bytes() {
            return read_doc(&inst, rel).await;
        }
        let backup = write_text_atomic(&bak(&path), old).await;
        let history = snapshot_bytes(id, rel, &path, old).await;
        if let (Err(backup), Err(history)) = (backup, history) {
            return err(format!("Не удалось сохранить ни резервную копию, ни историю конфигурации. Исходный файл не изменён. Копия: {backup}; история: {history}"));
        }
    }
    if config_disk_bytes(&path).await? != old {
        return Err(config_write_conflict());
    }
    write_text_atomic(&path, content.as_bytes()).await?;
    read_doc(&inst, rel).await
}

pub async fn restore_config(id: &str, rel: &str, expected: Option<&str>, binding: &ConfigBinding) -> Res<ConfigDoc> {
    let inst = load(id).await?;
    check_config_binding(&inst, binding)?;
    let path = cfg_path(id, rel)?;
    let Some(data) = config_disk_bytes(&bak(&path)).await? else {
        return err("Резервная копия не найдена");
    };
    if std::str::from_utf8(&data).is_err() {
        return err("Резервная копия не является текстом UTF-8");
    }
    let old = config_disk_bytes(&path).await?;
    check_config_baseline(old.as_deref(), expected)?;
    if let Some(old) = &old {
        if old == &data {
            return read_doc(&inst, rel).await;
        }
        // Keep the selected .bak and the current file intact if history is not writable.
        snapshot_bytes(id, rel, &path, old).await.map_err(|e| AppError::Msg(format!(
            "Не удалось сохранить текущий конфиг перед откатом. Исходный файл не изменён: {e}"
        )))?;
    }
    if config_disk_bytes(&path).await? != old {
        return Err(config_write_conflict());
    }
    write_text_atomic(&path, &data).await?;
    read_doc(&inst, rel).await
}

// ---------------------------------------------------------------------------
// История конфигов и проверка синтаксиса
// ---------------------------------------------------------------------------

/// Больше этого числа версий на файл не храним.
const MAX_HISTORY: usize = 50;

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConfigVersion {
    /// Метка времени в миллисекундах (она же имя файла).
    pub stamp: u64,
    pub size: u64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConfigCheck {
    pub ok: bool,
    pub message: String,
}

fn history_root(id: &str, rel: &str) -> PathBuf {
    let mut h = DefaultHasher::new();
    rel.replace('\\', "/").hash(&mut h);
    paths::root()
        .join("config-history")
        .join(id)
        .join(format!("{:016x}", h.finish()))
}

fn stamp_of(path: &Path) -> Option<u64> {
    path.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<u64>().ok())
}

async fn snapshot_bytes(id: &str, rel: &str, path: &Path, data: &[u8]) -> Res<()> {
    let dir = history_root(id, rel);
    tokio::fs::create_dir_all(&dir).await?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("txt")
        .to_ascii_lowercase();
    // Never truncate an earlier history entry, even within the same ms.
    // The full bytes are synced before the new name is visible.
    let mut next = tempfile::NamedTempFile::new_in(&dir)?;
    next.write_all(data)?;
    next.as_file().sync_all()?;
    for offset in 0..50 {
        let path = dir.join(format!("{}.{ext}", stamp.saturating_add(offset)));
        match next.persist_noclobber(path) {
            Ok(_) => break,
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists && offset < 49 => next = e.file,
            Err(e) => return Err(e.error.into()),
        }
    }

    // Старые версии чистим, чтобы папка не росла бесконечно.
    let mut files: Vec<(u64, PathBuf)> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let p = e.path();
            if let Some(s) = stamp_of(&p) {
                files.push((s, p));
            }
        }
    }
    if files.len() > MAX_HISTORY {
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, p) in files.into_iter().skip(MAX_HISTORY) {
            let _ = tokio::fs::remove_file(p).await;
        }
    }
    Ok(())
}

pub async fn config_history(id: &str, rel: &str) -> Res<Vec<ConfigVersion>> {
    load(id).await?;
    let _ = cfg_path(id, rel)?;
    let dir = history_root(id, rel);
    let mut out = Vec::new();
    let mut rd = match tokio::fs::read_dir(&dir).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return err(format!("Не удалось прочитать историю конфигурации: {e}")),
    };
    while let Some(e) = rd.next_entry().await? {
        let p = e.path();
        let Some(stamp) = stamp_of(&p) else { continue };
        let m = e.metadata().await?;
        if m.is_file() {
            out.push(ConfigVersion { stamp, size: m.len() });
        }
    }
    out.sort_by(|a, b| b.stamp.cmp(&a.stamp));
    out.truncate(MAX_HISTORY);
    Ok(out)
}

fn version_path(id: &str, rel: &str, stamp: u64) -> Res<PathBuf> {
    let dir = history_root(id, rel);
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("txt")
        .to_ascii_lowercase();
    let p = dir.join(format!("{stamp}.{ext}"));
    if !p.is_file() {
        return err("Версия конфига не найдена");
    }
    Ok(p)
}

pub async fn config_version(id: &str, rel: &str, stamp: u64) -> Res<String> {
    load(id).await?;
    let _ = cfg_path(id, rel)?;
    let p = version_path(id, rel, stamp)?;
    Ok(tokio::fs::read_to_string(&p).await?)
}

/// Простой построчный diff: общий префикс/суффикс не выводим, середину
/// показываем как удалённые и добавленные строки.
fn diff_lines(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len().saturating_sub(pre)
        && suf < b.len().saturating_sub(pre)
        && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let mut out = String::new();
    let ctx = pre.saturating_sub(3);
    for (i, line) in a.iter().enumerate().take(pre).skip(ctx) {
        out.push_str(&format!(" {}\n", line));
        let _ = i;
    }
    for line in &a[pre..a.len() - suf] {
        out.push_str(&format!("-{}\n", line));
    }
    for line in &b[pre..b.len() - suf] {
        out.push_str(&format!("+{}\n", line));
    }
    let end = (a.len() - suf + 3).min(a.len());
    for line in &a[a.len() - suf..end] {
        out.push_str(&format!(" {}\n", line));
    }
    if out.is_empty() {
        out.push_str("Изменений нет.\n");
    }
    out
}

pub async fn config_diff(id: &str, rel: &str, stamp: u64) -> Res<String> {
    load(id).await?;
    let path = cfg_path(id, rel)?;
    let old = config_version(id, rel, stamp).await?;
    let new = tokio::fs::read_to_string(&path).await.unwrap_or_default();
    Ok(diff_lines(&old, &new))
}

/// Проверяет синтаксис конфига (JSON и TOML — строго, остальные — мягко).
pub fn validate_config(rel: &str, content: &str) -> ConfigCheck {
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bad = |message: String| ConfigCheck {
        ok: false,
        message,
    };
    match ext.as_str() {
        "json" => match serde_json::from_str::<Value>(content) {
            Ok(_) => ConfigCheck {
                ok: true,
                message: "JSON корректен".into(),
            },
            Err(e) => bad(format!("JSON: {e}")),
        },
        "toml" => match toml::from_str::<toml::Value>(content) {
            Ok(_) => ConfigCheck {
                ok: true,
                message: "TOML корректен".into(),
            },
            Err(e) => bad(format!("TOML: {e}")),
        },
        "properties" | "ini" => {
            let mut seen: HashMap<(&str, &str), usize> = HashMap::new();
            let mut section = "";
            for (i, line) in content.lines().enumerate() {
                let line = line.trim();
                if ext == "ini" && line.starts_with('[') && line.ends_with(']') { section = line[1..line.len()-1].trim(); continue; }
                if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                    continue;
                }
                let Some((key, _)) = line.split_once(['=', ':']) else {
                    continue;
                };
                let key = key.trim();
                if let Some(prev) = seen.insert((section, key), i + 1) {
                    return bad(format!(
                        "Ключ «{key}» повторяется: строки {prev} и {}",
                        i + 1
                    ));
                }
            }
            ConfigCheck {
                ok: true,
                message: "Дубликатов ключей нет".into(),
            }
        }
        _ => ConfigCheck {
            ok: true,
            message: "Для этого формата проверка синтаксиса недоступна".into(),
        },
    }
}

#[cfg(test)]
mod ini_validation_tests {
    use super::validate_config;
    #[test]
    fn keys_are_local_to_ini_sections() {
        assert!(validate_config("config/mod.ini","[video]\nmode=wide\n[audio]\nmode=stereo").ok);
        assert!(!validate_config("config/mod.ini","[video]\nmode=wide\n[video]\nmode=mono").ok);
        assert!(validate_config("config/custom.cfg","first {\n x=1\n}\nsecond {\n x=2\n}").ok);
    }
}

// ---------------------------------------------------------------------------
// Проверка сборки
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConflictAction {
    pub id: String,
    pub label: String,
    /// disable | enable | remove | open_catalog
    pub kind: String,
    pub files: Vec<String>,
    pub mod_id: Option<String>,
    pub query: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ModConflict {
    pub id: String,
    /// duplicate | loader | missing_dep | disabled_dep | dependency_version | breaks | conflicts | known | metadata
    pub kind: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    pub actions: Vec<ConflictAction>,
}

fn conflict_action(
    id: String,
    label: &str,
    kind: &str,
    files: Vec<String>,
    mod_id: Option<String>,
    query: Option<String>,
) -> ConflictAction {
    ConflictAction {
        id,
        label: label.to_string(),
        kind: kind.to_string(),
        files,
        mod_id,
        query,
    }
}

fn version_parts(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u64>().ok())
        .collect()
}

/// Анализатор конфликтов: дубликаты, чужой загрузчик, отсутствующие
/// зависимости и известные несовместимые пары. Для каждой проблемы есть
/// готовые действия (`disable`/`enable`/`remove`/`open_catalog`).
pub async fn conflicts(id: &str) -> Res<Vec<ModConflict>> {
    let inst = load(id).await?;
    let loader = loader_key(inst.loader);
    let version = detect_loader_version(&inst);
    let mc = inst.mc_version.clone();
    let java = inst.java_path.is_none().then(||inst.java_major.to_string());
    let mods = tokio::task::spawn_blocking(move || scan_mods(&inst)).await?;
    Ok(analyze_with_game(&mods, loader, version.as_deref(),Some(&mc),java.as_deref()))
}

fn compatible(m: &ModMeta, want: &str) -> bool {
    select_format(&m.formats, want).is_some()
}

fn builtin_dep(dep: &str, want: &str, loader_version: Option<&str>) -> bool {
    match dep {
        "minecraft" | "java" => true,
        "fabricloader" | "fabric-loader" | "fabric_loader" => matches!(want, "fabric" | "quilt"),
        "quilt_loader" | "quiltloader" => want == "quilt",
        "forge" => want == "forge",
        "neoforge" => want == "neoforge",
        "javafml" | "lowcodefml" | "mclanguage" => matches!(want, "forge" | "neoforge"),
        "mixinextras" => want == "fabric" && loader_version.map(|v| version_parts(v) >= vec![0, 15]).unwrap_or(false),
        _ => false
    }
}

fn predicates(v:&Value)->Vec<String>{
    if let Some(s)=v.as_str(){return vec![s.into()];}
    // Unknown syntax remains unknown, even when mixed with a supported alternative.
    if let Some(a)=v.as_array(){return a.iter().map(|x|x.as_str().map(str::to_owned).unwrap_or_else(||x.to_string())).collect();}
    vec![v.to_string()]
}

fn numeric_version(v:&str)->Option<semver::Version> {
    let v=v.trim();
    if let Ok(v)=semver::Version::parse(v){return Some(v);}
    let n:Vec<_>=v.split('.').collect();
    if n.len()<=3 && n.iter().all(|s|!s.is_empty()&&s.bytes().all(|b|b.is_ascii_digit())) {
        let mut p=n;while p.len()<3 {p.push("0");} return semver::Version::parse(&p.join(".")).ok();
    }
    None
}

// Only conclude incompatibility for expressions we can evaluate. Maven qualifiers,
// unions and loader-specific extensions must never be treated as definitely false.
fn satisfies(loader:&str,raw:&str,actual:&str)->Option<bool>{
    let s=raw.trim();
    if s=="*" || s.is_empty() {return Some(true);}
    if actual.is_empty(){return None;}
    if matches!(loader,"forge"|"neoforge") {
        let a=numeric_version(actual)?;
        if !actual.bytes().all(|b|b==b'.'||b.is_ascii_digit()){return None;}
        if !s.starts_with(['[','(']) || !s.ends_with([']',')']) || s.len()<3 {return None;}
        let inner=&s[1..s.len()-1];
        if !inner.bytes().all(|b|b.is_ascii_whitespace()||b.is_ascii_digit()||matches!(b,b'.'|b',')){return None;}
        if let Some((lo,hi))=inner.split_once(',') {
            let (lo,hi)=(lo.trim(),hi.trim());
            if !lo.is_empty() {let v=numeric_version(lo)?; if a<v || (a==v&&s.starts_with('(')){return Some(false);}}
            if !hi.is_empty() {let v=numeric_version(hi)?; if a>v || (a==v&&s.ends_with(')')){return Some(false);}}
            return Some(true);
        }
        if s.starts_with('[')&&s.ends_with(']'){return Some(a==numeric_version(inner)?);}
        return None;
    }
    let a=numeric_version(actual)?;
    if s.contains("||") {return None;}
    let mut matched=true;
    for atom in s.split_whitespace() {
        let (op,range)=["<=",">=","<",">","=","^","~"].into_iter()
            .find_map(|op|atom.strip_prefix(op).map(|p|(op,p))).unwrap_or(("=",atom));
        let parts:Vec<_>=range.split('.').collect();
        if let Some(w)=parts.iter().position(|p|matches!(*p,"x"|"X"|"*")) {
            if op!="=" || w>2 || parts[w..].iter().any(|p|!matches!(*p,"x"|"X"|"*")) {return None;}
            let nums=[a.major,a.minor,a.patch];
            for i in 0..w {matched &= parts[i].parse::<u64>().ok()?==nums[i];}
            continue;
        }
        let v=numeric_version(range)?;
        let cmp=a.cmp_precedence(&v);
        let result=match op {"<"=>cmp.is_lt(),">"=>cmp.is_gt(),"<="=>cmp.is_le(),">="=>cmp.is_ge(),"="=>cmp.is_eq(),
            "^"|"~"=>semver::VersionReq::parse(atom).ok()?.matches(&a),_=>return None};
        matched &= result;
    }
    Some(matched)
}

fn matches_any(loader: &str, alternatives: &[String], actual: &str) -> Option<bool> {
    let mut unknown = alternatives.is_empty();
    for a in alternatives {
        match satisfies(loader,a,actual) { Some(true)=>return Some(true), None=>unknown=true, Some(false)=>{} }
    }
    (!unknown).then_some(false)
}

#[cfg(test)]
fn analyze_conflicts(input:&[ModMeta],want:&str,loader_version:Option<&str>)->Vec<ModConflict> {
    analyze_with_game(input,want,loader_version,None,None)
}

/// A bundled module replaced by a top-level provider (including its descendants)
/// contributes neither identities nor constraints. Where the loader can choose
/// among several bundled candidates, preserve possible identities but do not
/// attribute any one candidate's vetoes to the containing archive.
fn select_bundles(mods: &mut [ModMeta], want: &str) {
    let roots: HashSet<String> = mods.iter().filter(|m| m.enabled)
        .filter_map(|m| select_format(&m.formats, want))
        .flat_map(|f| f.direct_versions.iter().map(|(id,_)| id.clone())).collect();
    fn visit<'a>(children: &'a [ModFormat], roots: &HashSet<String>, parent: bool,
                 visit_one: &mut impl FnMut(&'a ModFormat, bool) -> bool) {
        for child in children {
            if child.ids.iter().any(|id| roots.contains(id)) { continue; }
            let certain = visit_one(child, parent);
            visit(&child.bundled, roots, certain, visit_one);
        }
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for f in mods.iter().filter(|m| m.enabled).filter_map(|m| select_format(&m.formats,want)) {
        visit(&f.bundled, &roots, true, &mut |child,_| {
            for id in &child.ids { *counts.entry(id.clone()).or_default() += 1; }
            true
        });
    }
    for m in mods {
        let Some(idx) = format_index(&m.formats, want) else { continue; };
        let mut active = std::mem::take(&mut m.formats[idx]);
        let children = std::mem::take(&mut active.bundled);
        visit(&children, &roots, true, &mut |child, parent_certain| {
            let certain = parent_certain && child.ids.iter().all(|id| counts.get(id) == Some(&1));
            active.nested_versions.extend(child.direct_versions.iter().cloned());
            active.provides.extend(child.ids.iter().chain(&child.provides).cloned());
            if certain {
                active.depends.extend(child.depends.iter().cloned());
                active.requirements.extend(child.requirements.iter().cloned());
                active.incompatibilities.extend(child.incompatibilities.iter().cloned());
            }
            certain
        });
        active.depends.sort(); active.depends.dedup();
        active.provides.sort(); active.provides.dedup();
        active.bundled = children;
        apply_format(m, &active);
        m.formats[idx] = active;
    }
}

fn analyze_with_game(input: &[ModMeta], want: &str, loader_version: Option<&str>, minecraft:Option<&str>, java:Option<&str>) -> Vec<ModConflict> {
    let mut mods = input.to_vec();
    // Fabric drops dedicated-server modules and their children entirely in the
    // client environment. Do this before duplicate/disabled/provider checks.
    mods.retain(|m| !select_format(&m.formats,want).is_some_and(|f| f.server_only));
    select_bundles(&mut mods, want);
    let mut out: Vec<ModConflict> = Vec::new();

    // 1. Дубликаты по mod id.
    let mut by_id: HashMap<String, Vec<&ModMeta>> = HashMap::new();
    for m in mods.iter().filter(|m| m.enabled && compatible(m, want)) {
        for id in &m.ids { by_id.entry(id.to_ascii_lowercase()).or_default().push(m); }
    }
    let mut dupes: Vec<(&String, &Vec<&ModMeta>)> =
        by_id.iter().filter(|(_, l)| l.len() > 1).collect();
    dupes.sort_by(|a, b| a.0.cmp(b.0));
    for (mid, list) in dupes {
        let actions: Vec<_> = list.iter().enumerate().map(|(i,m)| conflict_action(
            format!("dup-disable-{mid}-{i}"), &format!("Отключить {}", m.file), "disable",
            vec![m.file.clone()], Some(mid.to_owned()), None)).collect();
        let files = list.iter().map(|m| m.file.clone()).collect::<Vec<_>>().join(", ");
        out.push(ModConflict {
            id: format!("duplicate-{mid}"),
            kind: "duplicate".into(),
            severity: "error".into(),
            title: format!("Дубликат мода «{mid}»"),
            detail: format!(
                "Найдено файлов: {}. Версии: {}. Одновременно включены несколько файлов с одним ID; оставьте совместимую версию.",
                files,
                list.iter()
                    .map(|m| if m.version.is_empty() { "неизвестна".to_string() } else { m.version.clone() })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            actions,
        });
    }

    // 2. Мод собран под другой загрузчик.
    for m in mods.iter().filter(|m| m.enabled) {
        if m.formats.is_empty() {
            out.push(ModConflict { id:format!("metadata-{}",m.file), kind:"metadata".into(), severity:"warn".into(),
                title:format!("Не удалось определить мод «{}»",m.name), detail:"Метаданные загрузчика отсутствуют или не прочитались. Совместимость не проверена.".into(), actions:vec![] });
            continue;
        }
        if compatible(m, want) { continue; }
        let loader = m.formats.iter().map(|f|f.loader.as_str()).collect::<Vec<_>>().join(", ");
        out.push(ModConflict {
            id: format!("loader-{}", m.file),
            kind: "loader".into(),
            severity: "error".into(),
            title: format!("«{}» не для этого загрузчика", m.name),
            detail: format!(
                "Профиль использует {}, а мод собран для {}. Игра не загрузит его.",
                want,
                loader
            ),
            actions: vec![conflict_action(
                format!("loader-disable-{}", m.id),
                "Отключить мод",
                "disable",
                vec![m.file.clone()],
                Some(m.id.clone()),
                None,
            )],
        });
    }

    // 3. Зависимости.
    let enabled: Vec<&ModMeta> = mods.iter().filter(|m| m.enabled && compatible(m,want)).collect();
    let mut have = HashSet::new();
    let mut direct: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut nested: HashMap<&str, Vec<&str>> = HashMap::new();
    for m in &enabled {
        have.extend(m.ids.iter().chain(&m.provides).cloned());
        if let Some(format) = select_format(&m.formats, want) {
            for (id, version) in &format.direct_versions {
                direct.entry(id.as_str()).or_default().push(version.as_str());
            }
            for (id, version) in &format.nested_versions {
                nested.entry(id.as_str()).or_default().push(version.as_str());
            }
        }
    }
    let installed_versions = |dep: &str| -> Vec<&str> {
        // A top-level candidate is mandatory; bundled candidates are alternatives
        // only when the profile has not already supplied a top-level module.
        let version = match dep {
            "minecraft" => minecraft, "java" => java,
            "fabricloader" | "fabric-loader" | "fabric_loader" if want=="fabric" => loader_version,
            "quilt_loader" | "quiltloader" if want=="quilt" => loader_version,
            "forge" if want=="forge" => loader_version.map(|s|minecraft.and_then(|m|s.strip_prefix(m)).and_then(|r|r.strip_prefix('-')).unwrap_or(s)),
            "neoforge" if want=="neoforge" => loader_version,
            _ => return direct.get(dep).or_else(|| nested.get(dep)).cloned().unwrap_or_else(|| vec![""]),
        };
        vec![version.unwrap_or_default()]
    };
    for m in &enabled {
        for dep in &m.depends {
            let d = dep.to_owned();
            if d.is_empty() || builtin_dep(&d,want,loader_version) || have.contains(&d) { continue; }
            // If Fabric Loader version is automatic/unresolved, don't assert
            // that its bundled MixinExtras is missing.
            if d == "mixinextras" && want == "fabric" && loader_version.is_none() { continue; }
            let disabled = mods.iter().find(|m| !m.enabled && compatible(m,want) && m.ids.iter().chain(&m.provides).any(|p|p == &d));
            let actions = if let Some(x) = disabled {
                vec![conflict_action(
                    format!("dep-enable-{}-{}", m.id, d),
                    "Включить нужный мод",
                    "enable",
                    vec![x.file.clone()],
                    Some(x.id.clone()),
                    None,
                )]
            } else {
                vec![conflict_action(
                    format!("dep-find-{}-{}", m.id, d),
                    "Найти в каталоге",
                    "open_catalog",
                    Vec::new(),
                    Some(d.clone()),
                    Some(d.clone()),
                )]
            };
            out.push(ModConflict {
                id: format!("dep-{}-{}", m.file, d),
                kind: if disabled.is_some() {
                    "disabled_dep".into()
                } else {
                    "missing_dep".into()
                },
                severity: "error".into(),
                title: format!("Не хватает зависимости: {d}"),
                detail: format!(
                    "Мод «{}» требует «{d}». {}",
                    m.name,
                    if disabled.is_some() {
                        "Зависимость установлена, но отключена."
                    } else {
                        "Установите её на вкладке «Контент»."
                    }
                ),
                actions,
            });
        }
    }

    for m in &enabled {
        let Some(f)=select_format(&m.formats,want) else {continue};
        for (dep,alternatives) in &f.requirements {
            if alternatives.iter().any(|s|s=="*"||s.is_empty()){continue;}
            if !have.contains(dep) && !builtin_dep(dep,want,loader_version) {continue;} // missing already reported
            let versions = installed_versions(dep);
            let results: Vec<_> = versions.iter().map(|v| matches_any(&f.loader,alternatives,v)).collect();
            if results.contains(&Some(true)){continue;}
            let known=!results.is_empty()&&results.iter().all(|x|*x==Some(false));
            let display: Vec<_> = versions.into_iter().filter(|v|!v.is_empty()).collect();
            out.push(ModConflict {id:format!("dep-version-{}-{dep}-{}",m.file,alternatives.join("|")),kind:"dependency_version".into(),
                severity:if known {"error"} else {"warn"}.into(),
                title:if known {format!("Несовместимая версия: {dep}")} else {format!("Версия не проверена: {dep}")},
                detail:format!("{} требует {} ({}); установлено: {}.",m.name,dep,alternatives.join(" или "),if display.is_empty() {"неизвестно".to_owned()} else {display.join(", ")}),
                actions:vec![]});
        }
        for (dep,alternatives,hard) in &f.incompatibilities {
            if !have.contains(dep) && !builtin_dep(dep,want,loader_version) {continue;}
            let results: Vec<_> = installed_versions(dep).iter().map(|v| matches_any(&f.loader,alternatives,v)).collect();
            if results.iter().all(|v| *v==Some(false)) {continue;}
            // Ambiguous bundled versions or an unrecognised predicate may be
            // reported, but must never veto a transaction as definitely broken.
            let definite = results.iter().all(|v| *v==Some(true));
            let kind = if *hard {"breaks"} else {"conflicts"};
            out.push(ModConflict {id:format!("{kind}-{}-{dep}-{}",m.file,alternatives.join("|")),kind:kind.into(),
                severity:if *hard && definite {"error"} else {"warn"}.into(),
                title: if definite {format!("«{}» несовместим с «{dep}»",m.name)} else {format!("Возможный конфликт с «{dep}»")},
                detail: format!("{}: в манифесте указано {kind} для {dep} ({}).",m.file,alternatives.join(" или ")),actions:vec![]});
        }
    }

    // 4. Известные несовместимые пары.
    const KNOWN: [(&str, &str, &str); 8] = [
        ("optifine", "sodium", "OptiFine и Sodium конфликтуют"),
        ("optifabric", "sodium", "OptiFabric и Sodium конфликтуют"),
        ("optifine", "iris", "OptiFine и Iris конфликтуют"),
        ("rubidium", "sodium", "Rubidium и Sodium — аналоги"),
        ("embeddium", "sodium", "Embeddium и Sodium — аналоги"),
        ("canary", "lithium", "Canary и Lithium — аналоги"),
        ("radium", "lithium", "Radium и Lithium — аналоги"),
        ("starlight", "phosphor", "Starlight и Phosphor — аналоги"),
    ];
    for (a, b, why) in KNOWN {
        let ma = enabled.iter().copied().find(|m| m.ids.iter().any(|id| id.eq_ignore_ascii_case(a)));
        let mb = enabled.iter().copied().find(|m| m.ids.iter().any(|id| id.eq_ignore_ascii_case(b)));
        if let (Some(x), Some(y)) = (ma, mb) {
            out.push(ModConflict {
                id: format!("known-{a}-{b}"),
                kind: "known".into(),
                severity: "warn".into(),
                title: why.to_string(),
                detail: format!(
                    "Одновременно включены «{}» и «{}». Оставьте один — иначе возможны краши.",
                    x.name, y.name
                ),
                actions: vec![
                    conflict_action(
                        format!("known-disable-{a}"),
                        &format!("Отключить «{}»", x.name),
                        "disable",
                        vec![x.file.clone()],
                        Some(x.id.clone()),
                        None,
                    ),
                    conflict_action(
                        format!("known-disable-{b}"),
                        &format!("Отключить «{}»", y.name),
                        "disable",
                        vec![y.file.clone()],
                        Some(y.id.clone()),
                        None,
                    ),
                ],
            });
        }
    }

    out
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    fn module(file: &str, enabled: bool, entries: &[(&str, &[u8])]) -> ModMeta {
        let mut z = zip::ZipArchive::new(Cursor::new(jar(entries))).unwrap();
        let formats = metadata_formats(&mut z, 0, &mut (32 * 1024 * 1024));
        let mut m = ModMeta { id:file.into(), name:file.into(), file:file.into(), enabled,
            version:String::new(), loader:None, depends:vec![], provides:vec![], formats, ids:vec![] };
        if let Some(f) = m.formats.first().cloned() { apply_format(&mut m,&f); }
        m
    }

    #[test]
    fn discarded_bundle_does_not_contribute_requirements_conflicts_or_aliases() {
        let root = br#"{"id":"carrier","jars":[{"file":"shared.jar"}]}"#;
        let old = jar(&[("fabric.mod.json", br#"{"id":"sharedlib","version":"1","provides":["oldalias"],"depends":{"obsolete":"*"},"breaks":{"bridge":"*"}}"#)]);
        let carrier=module("outer.jar",true,&[("fabric.mod.json",root),("shared.jar",&old)]);
        let direct=module("shared.jar",true,&[("fabric.mod.json",br#"{"id":"sharedlib","version":"2"}"#)]);
        let bridge=module("bridge.jar",true,&[("fabric.mod.json",br#"{"id":"bridge","version":"1"}"#)]);
        let issues=analyze_conflicts(&[carrier.clone(),bridge.clone()],"fabric",Some("0.17"));
        assert!(issues.iter().any(|v| v.kind=="breaks" && v.severity=="error"));
        assert!(issues.iter().any(|v| v.kind=="missing_dep"));
        assert!(analyze_conflicts(&[carrier.clone(),direct.clone(),bridge.clone()],"fabric",Some("0.17")).is_empty());
        let needs_alias=module("needs.jar",true,&[("fabric.mod.json",br#"{"id":"needs","depends":{"oldalias":"*"}}"#)]);
        let issues=analyze_conflicts(&[carrier,direct,bridge,needs_alias],"fabric",Some("0.17"));
        assert_eq!(issues.len(),1); assert!(issues[0].detail.contains("alias") || issues[0].title.contains("oldalias"));
    }

    #[test]
    fn neoforge_incompatible_relations_block_only_matching_client_versions() {
        let neo=|id:&str,ver:&str,rule:&str| {
            let bytes=format!(r#"modLoader="javafml"
loaderVersion="[1,)"
license="CC0"
[[mods]]
modId="{id}"
version="{ver}"
{rule}"#);
            module(&format!("{id}.jar"),true,&[("META-INF/neoforge.mods.toml",bytes.as_bytes())])
        };
        for (relation,side,version,blocked) in [
            ("incompatible","BOTH","1.0",true),("incompatible","CLIENT","1.5",true),
            ("incompatible","CLIENT","2.0",false),("incompatible","SERVER","1.0",false),
            ("optional","CLIENT","1.0",false),("discouraged","BOTH","1.0",false),
        ] {
            let rule=format!(r#"[[dependencies.left]]
modId="right"
type="{relation}"
side="{side}"
versionRange="[1,2)"
"#);
            let issues=analyze_conflicts(&[neo("left","1",&rule),neo("right",version,"")],"neoforge",None);
            assert_eq!(issues.iter().any(|v|v.kind=="breaks" && v.severity=="error"),blocked,"{relation} {side} {version}");
        }
    }

    #[test]
    fn supported_version_incompatibilities_are_errors_not_missing_mods() {
        let root=module("root.jar",true,&[("fabric.mod.json",br#"{"id":"root","depends":{"lib":[">=2.0.0","1.5.x"]}}"#)]);
        let old=module("lib.jar",true,&[("fabric.mod.json",br#"{"id":"lib","version":"1.0.0"}"#)]);
        let compatible=module("lib.jar",true,&[("fabric.mod.json",br#"{"id":"lib","version":"1.5.4"}"#)]);
        assert!(analyze_conflicts(&[root.clone(),old],"fabric",Some("0.16")).iter().any(|r|r.kind=="dependency_version" && r.severity=="error"));
        assert!(!analyze_conflicts(&[root,compatible],"fabric",Some("0.16")).iter().any(|r|r.kind=="dependency_version"));
        assert_eq!(satisfies("forge","[1.2,2.0)","2.0.0"),Some(false));
        assert_eq!(satisfies("forge","[1.2,2.0)","1.3.0"),Some(true));
        assert_eq!(satisfies("forge","[1.2-rc1,2.0)","1.3.0"),None);
    }

    #[tokio::test]
    async fn studio_export_roundtrips_scripts_source_type_and_custom_bytes() {
        let tmp=crate::content::transaction::ScratchDir::new(&std::env::temp_dir(),"studio-roundtrip").unwrap();
        let game=tmp.path().join("source");
        for (name,data) in [("kubejs/server_scripts/test.js",b"server-script".as_slice()),
            ("scripts/test.zs",b"craft"),("scripts/.git/config",b"fixture private repo metadata"),("resourcepacks/changed.zip",b"custom"),
            ("kubejs/client_scripts/gui.js",b"client-script")] {
            let path=game.join(name);std::fs::create_dir_all(path.parent().unwrap()).unwrap();std::fs::write(path,data).unwrap();
        }
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::write(game.join("mods/sodium.jar"),jar(&[("fabric.mod.json",br#"{"id":"sodium","environment":"client"}"#)])).unwrap();
        let (instance,_work)=crate::packs::stage_profile("Roundtrip","1.21.1",Loader::Fabric,Some("0.16".into())).await.unwrap();
        let mut meta=crate::content::ContentMeta::default();
        for (file,source,id,version,hash) in [("mods/sodium.jar","modrinth","sodium","v1",pack_file_hashes(&game.join("mods/sodium.jar")).unwrap().0),
            ("resourcepacks/changed.zip","curseforge","100","200","0".repeat(40))] {
            meta.files.insert(file.into(),crate::content::Entry{source:source.into(),project_id:id.into(),version_id:version.into(),sha1:hash,..Default::default()});
        }
        for fmt in ["mrpack","curseforge"] {
            let dest=tmp.path().join(format!("test.{fmt}"));
            write_pack(&instance,&PackManifest::default(),Some("0.16".into()),meta.clone(),&dest,fmt,&HashMap::from([("sodium".into(),"unsupported".into())]),&game).unwrap();
            let restore=tmp.path().join(format!("restored-{fmt}"));
            crate::packs::extract_dirs(&dest,&["overrides","client-overrides"],&restore).unwrap();
            assert!(!restore.join("scripts/.git/config").exists());
            for rel in ["kubejs/server_scripts/test.js","scripts/test.zs","resourcepacks/changed.zip","kubejs/client_scripts/gui.js"] {
                assert_eq!(std::fs::read(restore.join(rel)).unwrap(),std::fs::read(game.join(rel)).unwrap());
            }
            let mut z=zip::ZipArchive::new(std::fs::File::open(dest).unwrap()).unwrap();
            if fmt=="mrpack" {
                assert!(z.by_name("client-overrides/kubejs/client_scripts/gui.js").is_ok());
                let index:Value=serde_json::from_reader(z.by_name("modrinth.index.json").unwrap()).unwrap();
                assert_eq!(index["files"][0]["env"]["server"],"unsupported");
            } else {
                let index:Value=serde_json::from_reader(z.by_name("manifest.json").unwrap()).unwrap();
                assert_eq!(index["files"].as_array().unwrap().len(),0);
            }
        }
    }

    #[test]
    fn disabled_duplicate_does_not_conflict() {
        let entries = [("fabric.mod.json", br#"{"id":"example","version":"1"}"#.as_slice())];
        let a = module("a.jar",true,&entries);
        let mut b = module("b.jar",false,&entries);
        assert!(analyze_conflicts(&[a.clone(),b.clone()],"fabric",None).is_empty());
        b.enabled = true;
        let issues = analyze_conflicts(&[a,b],"fabric",None);
        assert_eq!(issues.len(),1);
        assert_eq!(issues[0].kind,"duplicate");
        assert_eq!(issues[0].actions.len(),2);
        assert_eq!(issues[0].actions[0].files,vec!["a.jar"]);
    }

    #[test]
    fn multi_loader_and_optional_dependencies() {
        let fabric = br#"{"id":"example","depends":{"fabricloader":"*","minecraft":"*"}}"#;
        let neo = br#"
[[mods]]
modId="example"
[[dependencies.example]]
modId="neoforge"
type="required"
[[dependencies.example]]
modId="optional"
type="optional"
[[dependencies.example]]
modId="server_only"
type="required"
side="SERVER"
"#;
        let multi = module("multi.jar",true,&[("fabric.mod.json",fabric),("META-INF/neoforge.mods.toml",neo)]);
        assert!(analyze_conflicts(&[multi.clone()],"fabric",None).is_empty());
        assert!(analyze_conflicts(&[multi],"neoforge",None).is_empty());
        let legacy = module("legacy.jar",true,&[("META-INF/mods.toml",neo)]);
        assert!(analyze_conflicts(&[legacy],"neoforge",None).is_empty());
    }

    #[test]
    fn nested_dependencies_and_exact_ids() {
        let root = br#"{"id":"example","depends":{"library":"*","alias":"*"},"jars":[{"file":"nested.jar"}]}"#;
        let nested = jar(&[("fabric.mod.json",br#"{"id":"library","provides":["alias"]}"#)]);
        let m = module("root.jar",true,&[("fabric.mod.json",root),("nested.jar",&nested)]);
        assert!(analyze_conflicts(&[m],"fabric",None).is_empty());
        let root = module("root.jar",true,&[("fabric.mod.json",br#"{"id":"example","depends":{"library":"*"}}"#)]);
        let wrong = module("wrong.jar",true,&[("fabric.mod.json",br#"{"id":"library-addon"}"#)]);
        let disabled = module("disabled.jar",false,&[("fabric.mod.json",br#"{"id":"actual","provides":["library"]}"#)]);
        assert_eq!(analyze_conflicts(&[root.clone(),wrong],"fabric",None)[0].kind,"missing_dep");
        assert_eq!(analyze_conflicts(&[root,disabled],"fabric",None)[0].kind,"disabled_dep");
    }

    #[test]
    fn loader_builtins_are_version_and_loader_specific() {
        let m = module("a.jar",true,&[("fabric.mod.json",br#"{"id":"example","depends":{"mixinextras":"*"}}"#)]);
        assert!(analyze_conflicts(&[m.clone()],"fabric",Some("0.19.3")).is_empty());
        assert_eq!(analyze_conflicts(&[m],"fabric",Some("0.14.0"))[0].kind,"missing_dep");
        let m = module("wrong.jar",true,&[("fabric.mod.json",br#"{"id":"example","depends":{"forge":"*"}}"#)]);
        assert_eq!(analyze_conflicts(&[m],"fabric",None)[0].kind,"missing_dep");
    }

    #[test]
    fn catalog_update_honors_manual_mods_not_in_provider_receipts() {
        let root=crate::content::transaction::ScratchDir::new(&std::env::temp_dir(),"manual-dep").unwrap();
        let game=root.path().join("game");
        let stage=root.path().join("stage");
        for dir in [&game,&stage] {std::fs::create_dir_all(dir.join("mods")).unwrap();}
        let write=|dir:&Path,name:&str,meta:&[u8]|std::fs::write(dir.join("mods").join(name),jar(&[("fabric.mod.json",meta)])).unwrap();
        write(&game,"manual.jar",br#"{"id":"manual","version":"1","depends":{"lib":"1.0.0"}}"#);
        write(&game,"lib1.jar",br#"{"id":"lib","version":"1.0.0"}"#);
        write(&stage,"lib2.jar",br#"{"id":"lib","version":"2.0.0"}"#);
        let removes=std::collections::BTreeSet::from(["mods/lib1.jar".to_owned()]);
        let runtime=ModRuntime {loader:Loader::Fabric,loader_version:None,mc:"1.20.1".into(),java:None};
        assert!(check_staged_mod_dependencies(&game,&stage,&removes,&runtime,&runtime).is_err());
    }

    #[test]
    fn preflight_rejects_new_duplicate_files_but_not_disabled_copies_or_existing_issues() {
        let temp=crate::content::transaction::ScratchDir::new(&std::env::temp_dir(),"dupe-graph").unwrap();
        let game=temp.path().join("game"); let stage=temp.path().join("stage");
        for dir in [&game,&stage] {std::fs::create_dir_all(dir.join("mods")).unwrap();}
        let runtime=ModRuntime {loader:Loader::Fabric,loader_version:None,mc:"1.21".into(),java:None};
        let same=jar(&[("fabric.mod.json",br#"{"id":"shared","version":"1"}"#)]);
        std::fs::write(game.join("mods/manual.jar"),&same).unwrap();
        std::fs::write(stage.join("mods/new.jar.disabled"),&same).unwrap();
        let check=||check_staged_mod_dependencies(&game,&stage,&Default::default(),&runtime,&runtime);
        assert!(check().is_ok());
        std::fs::rename(stage.join("mods/new.jar.disabled"),stage.join("mods/new.jar")).unwrap();
        let e=check().unwrap_err().to_string();
        assert!(e.contains("manual.jar") && e.contains("new.jar"),"{e}");
        std::fs::write(game.join("mods/other.jar"),&same).unwrap();
        assert!(check().is_err()); // worsening a known duplicate also blocks
        std::fs::write(stage.join("mods/new.jar"),jar(&[("fabric.mod.json",br#"{"id":"unrelated"}"#)])).unwrap();
        assert!(check().is_ok()); // the two pre-existing duplicate files alone do not veto a change
    }

    #[test]
    fn hard_manifest_breaks_blocks_preflight_but_conflicts_and_unresolved_ranges_do_not() {
        let temp=crate::content::transaction::ScratchDir::new(&std::env::temp_dir(),"fabric-breaks").unwrap();
        let game=temp.path().join("game");let stage=temp.path().join("stage");
        for dir in [&game,&stage] {std::fs::create_dir_all(dir.join("mods")).unwrap();}
        let runtime=ModRuntime {loader:Loader::Fabric,loader_version:None,mc:"1.21".into(),java:None};
        let fixture=|name: &str, data: &[u8]|std::fs::write(game.join("mods").join(name),jar(&[("fabric.mod.json",data)])).unwrap();
        std::fs::write(stage.join("mods/target.jar"),jar(&[("fabric.mod.json",br#"{"id":"target","version":"2.0.0"}"#)])).unwrap();
        let check=||check_staged_mod_dependencies(&game,&stage,&Default::default(),&runtime,&runtime);
        fixture("soft.jar",br#"{"id":"soft","conflicts":{"target":"*"},"breaks":{"target":"<2.0"}}"#);
        fixture("unknown.jar",br#"{"id":"unknown","breaks":{"target":"not-verified || special"}}"#);
        assert!(check().is_ok());
        let mut mods=scan_mod_dir(&game.join("mods")); mods.extend(scan_mod_dir(&stage.join("mods")));
        let issues=analyze_conflicts(&mods,"fabric",None);
        assert!(issues.iter().any(|c|c.kind=="conflicts" && c.severity=="warn"));
        assert!(issues.iter().any(|c|c.kind=="breaks" && c.severity=="warn"));
        fixture("hard.jar",br#"{"id":"hard","breaks":{"target":["<1","2.x"]}}"#);
        let e=check().unwrap_err().to_string();assert!(e.contains("hard.jar") && e.contains("target"),"{e}");
    }

    #[test]
    fn aliases_and_embedded_modules_supply_their_own_versions() {
        let embedded=jar(&[("fabric.mod.json",br#"{"id":"inner","version":"3.1","provides":["nested_alias"]}"#)]);
        let provider=module("replacement.jar",true,&[("fabric.mod.json",br#"{"id":"replacement","version":"1.0","provides":["legacy"],"jars":[{"file":"inner.jar"}]}"#),("inner.jar",&embedded)]);
        let needs=module("addon.jar",true,&[("fabric.mod.json",br#"{"id":"addon","depends":{"legacy":">=2","inner":">=3","nested_alias":"3.x"}}"#)]);
        let issues=analyze_conflicts(&[needs,provider],"fabric",None);
        assert_eq!(issues.len(),1);
        assert_eq!(issues[0].kind,"dependency_version");assert_eq!(issues[0].severity,"error");
        assert!(issues[0].detail.contains("legacy") && issues[0].detail.contains("1.0"));
    }

    #[test]
    fn server_only_fabric_modules_are_absent_from_the_client_graph_even_when_nested() {
        let server=br#"{"id":"lib","version":"1","environment":"server","depends":{"server_api":"*"},"breaks":{"client":"*"}}"#;
        let server_module=module("server.jar",true,&[("fabric.mod.json",server)]);
        let client=module("client.jar",true,&[("fabric.mod.json",br#"{"id":"client","environment":"client","depends":{"lib":"*"}}"#)]);
        let issues=analyze_conflicts(&[server_module.clone(),client.clone()],"fabric",None);
        assert_eq!(issues.len(),1);assert_eq!(issues[0].kind,"missing_dep");assert!(issues[0].detail.contains("lib"));
        let embedded=jar(&[("fabric.mod.json",server)]);
        let parent=module("bundle.jar",true,&[("fabric.mod.json",br#"{"id":"bundle","jars":[{"file":"s.jar"}]}"#),("s.jar",&embedded)]);
        let issues=analyze_conflicts(&[parent,client.clone()],"fabric",None);
        assert_eq!(issues.len(),1);assert_eq!(issues[0].kind,"missing_dep");
        let universal=module("shared.jar",true,&[("fabric.mod.json",br#"{"id":"lib","environment":"*","version":"1"}"#)]);
        assert!(analyze_conflicts(&[universal,server_module,client],"fabric",None).is_empty());
    }

    #[test]
    fn accepts_fabric_metadata_with_raw_newlines() {
        let bytes = b"{\"id\":\"example\",\"description\":\"first\nsecond\"}";
        let m = module("a.jar",true,&[("fabric.mod.json", bytes)]);
        assert!(analyze_conflicts(&[m],"fabric",None).is_empty());
        assert_eq!(parse_metadata_json(bytes).unwrap()["description"], "first\nsecond");
        assert!(parse_metadata_json(b"{broken").is_none());
    }

    #[test]
    fn unknown_metadata_is_not_reported_as_clean() {
        let m = module("a.jar",true,&[]);
        assert_eq!(analyze_conflicts(&[m],"fabric",None)[0].severity,"warn");
    }
}

pub async fn validate(id: &str) -> Res<Vec<PackIssue>> {
    let inst = load(id).await?;
    let mods = scan_mods(&inst);
    let mut out: Vec<PackIssue> = Vec::new();

    let loader = loader_key(inst.loader);
    let version = detect_loader_version(&inst);
    let java = inst.java_path.is_none().then(|| inst.java_major.to_string());
    out.extend(analyze_with_game(&mods, loader, version.as_deref(), Some(&inst.mc_version), java.as_deref()).into_iter().map(|c| PackIssue {
        severity:c.severity, title:c.title, detail:c.detail
    }));
    let enabled: Vec<&ModMeta> = mods.iter().filter(|m|m.enabled).collect();

    if enabled.is_empty() {
        out.push(PackIssue {
            severity: "info".into(),
            title: "В сборке нет модов".into(),
            detail: "Добавьте моды на вкладке «Контент» — иначе это обычный профиль.".into(),
        });
    }

    let need = default_java(&inst.mc_version);
    if inst.java_path.as_deref().map_or(true, |p|p.trim().is_empty()) && need > inst.java_major {
        out.push(PackIssue {
            severity: "warn".into(),
            title: format!("Нужна Java {need}"),
            detail: format!(
                "Для Minecraft {} нужна Java {need}, а в профиле выбрана Java {}.",
                inst.mc_version, inst.java_major
            ),
        });
    }

    if inst.loader != Loader::Vanilla && detect_loader_version(&inst).is_none() {
        out.push(PackIssue {
            severity: "info".into(),
            title: "Версия загрузчика не определена".into(),
            detail: "При экспорте в .mrpack её не получится записать в манифест — укажите её в настройках загрузчика.".into(),
        });
    }

    // Память: мало — лаги и вылеты, много — система уходит в своп, а Java
    // начинает тратить время на сборку мусора.
    let total = system_ram_mb();
    let max = inst.ram_max_mb as u64;
    let mods_n = enabled.len() as u64;
    let need_mb = (2048 + mods_n * 40).min(12 * 1024);
    if total > 0 && max > total {
        out.push(PackIssue {
            severity: "error".into(),
            title: format!("ОЗУ больше, чем в системе: {} МБ", max),
            detail: format!(
                "В системе {total} МБ. Оставьте системе хотя бы 1 ГБ, иначе игра вылетит с OutOfMemoryError."
            ),
        });
    } else if total > 0 && max + 1024 > total {
        out.push(PackIssue { severity: "warn".into(), title: "Мало памяти для системы".into(), detail: format!("Лимит Java {max} МБ при {total} МБ ОЗУ: оставьте запас для ОС.") });
    } else if max < need_mb {
        out.push(PackIssue {
            severity: "warn".into(),
            title: format!("Мало ОЗУ: выделено {} МБ", max),
            detail: format!(
                "В сборке {mods_n} модов. Грубая оценка по числу модов: {need_mb}–{} МБ; реальная потребность зависит от модов и настроек.",
                (need_mb * 2).min(12 * 1024)
            ),
        });
    } else if mods_n > 0 && max > 16 * 1024 {
        out.push(PackIssue {
            severity: "info".into(),
            title: format!("Выделено много ОЗУ: {} ГБ", max / 1024),
            detail: "Java редко выигрывает от большого лимита: паузы на сборку мусора растут, а FPS — нет. Обычно хватает 4–8 ГБ.".into(),
        });
    }

    out.truncate(300);
    Ok(out)
}

/// Сколько оперативной памяти в системе, МБ.
fn system_ram_mb() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.total_memory() / 1024 / 1024
}

// ---------------------------------------------------------------------------
// Экспорт
// ---------------------------------------------------------------------------

fn collect_files(game: &Path, dest: &Path) -> Res<Vec<(String, PathBuf)>> {
    // When replacing an earlier export inside a content folder, exclude its
    // canonical name even if the save dialog reached it through an alias.
    let excluded = match std::fs::canonicalize(dest) {
        Ok(path) => path.strip_prefix(std::fs::canonicalize(game)?).ok().map(Path::to_owned),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for base in ["mods", "config", "defaultconfigs", "resourcepacks", "shaderpacks", "kubejs/server_scripts", "kubejs/startup_scripts", "kubejs/client_scripts", "kubejs/assets", "kubejs/data", "scripts"] {
        let root = crate::content::transaction::checked_destination(game,base)?;
        if !root.is_dir() {
            continue;
        }
        for e in walkdir::WalkDir::new(&root)
            .into_iter()
            .filter_entry(|e| !e.file_name().to_string_lossy().starts_with('.'))
        {
            let e=e.map_err(|e|crate::error::AppError::Msg(format!("Не удалось прочитать содержимое сборки: {e}")))?;
            if !e.file_type().is_file() {
                continue;
            }
            let p = e.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let low = name.to_ascii_lowercase();
            if name.starts_with('.')
                || low.ends_with(".bak")
                || low.ends_with(".disabled")
                || low.ends_with(".tmp")
            {
                continue;
            }
            let Ok(rel) = p.strip_prefix(game) else {
                continue;
            };
            if excluded.as_deref() == Some(rel) { continue; }
            out.push((crate::content::rel_slash(rel), p.to_path_buf()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Файл, который можно описать ссылкой на каталог, а не класть в архив целиком.
fn remote_entry(rel: &str, e: &crate::content::Entry) -> Option<(String, String)> {
    if e.project_id.is_empty() || e.version_id.is_empty() {
        return None;
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if name.is_empty() {
        return None;
    }
    let url = match e.source.as_str() {
        "modrinth" => format!(
            "https://cdn.modrinth.com/data/{}/versions/{}/{}",
            e.project_id, e.version_id, name
        ),
        "curseforge" => {
            let id: i64 = e.version_id.parse().ok()?;
            crate::catalog::curseforge::forgecdn_url(id, name)
        }
        _ => return None,
    };
    Some((url, e.sha1.clone()))
}

/// Для списка .mrpack обязательны оба хеша; читаем файл потоково.
fn pack_file_hashes(path: &Path) -> Res<(String, String, u64)> {
    use sha2::Digest;
    let mut sha1 = sha1::Sha1::new();
    let mut sha512 = sha2::Sha512::new();
    let mut file = std::fs::File::open(path)?;
    let mut buf = [0; 32 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        sha1.update(&buf[..n]);
        sha512.update(&buf[..n]);
        size += n as u64;
    }
    Ok((hex::encode(sha1.finalize()), hex::encode(sha512.finalize()), size))
}

/// Моды, ресурспаки и шейдеры модпаки описывают ссылками; конфиги кладут внутрь.
fn declarable(rel: &str) -> bool {
    ["mods/", "resourcepacks/", "shaderpacks/"]
        .iter()
        .any(|p| rel.starts_with(p))
}

fn server_side(rel:&str,path:&Path,entry:Option<&crate::content::Entry>,sides:&HashMap<String,String>)->&'static str {
    if rel.starts_with("shaderpacks/") || rel.starts_with("resourcepacks/") || rel.starts_with("kubejs/client_scripts/") { return "unsupported"; }
    if !rel.starts_with("mods/") {return "optional";}
    if let Some(side)=entry.filter(|e|e.source=="modrinth").and_then(|e|sides.get(&e.project_id)) {
        match side.as_str() {"required"=>return "required","unsupported"=>return "unsupported","optional"=>return "optional",_=>{}}
    }
    if let Some(mut z)=std::fs::File::open(path).ok().and_then(|f|zip::ZipArchive::new(f).ok()) {
        for (f,pointer) in [("fabric.mod.json","/environment"),("quilt.mod.json","/minecraft/environment")] {
            if let Some(doc)=read_bounded(&mut z,f,MAX_CFG).and_then(|b|parse_metadata_json(&b)) {
                if doc.pointer(pointer).and_then(Value::as_str)==Some("client") {return "unsupported";}
            }
        }
    }
    // Unknown is not evidence that the file is a required server dependency.
    "optional"
}

fn write_pack(
    inst: &Instance,
    manifest: &PackManifest,
    loader_ver: Option<String>,
    meta: crate::content::ContentMeta,
    dest: &Path,
    fmt: &str,
    server_sides: &HashMap<String,String>,
    game: &Path,
) -> Res<ExportResult> {
    let files = collect_files(game, dest)?;
    if files.is_empty() {
        return err("В папке сборки нет файлов для экспорта");
    }
    let mr = fmt == "mrpack";
    let mmc = fmt == "mmc";

    // Что поставили через каталог — запишем ссылкой, остальное положим в архив.
    let mut remote: Vec<Value> = Vec::new();
    let mut local: Vec<(String, PathBuf)> = Vec::new();
    for (rel, path) in files {
        // MultiMC/Prism не умеет ссылки на каталоги — кладём все файлы в архив.
        if mmc {
            local.push((rel, path));
            continue;
        }
        let entry = meta.files.get(&rel);
        let link = if declarable(&rel) {
            entry.and_then(|e| remote_entry(&rel, e))
        } else {
            None
        };
        let Some((url, sha1)) = link else {
            local.push((rel, path));
            continue;
        };
        let (actual_sha1, sha512, size) = pack_file_hashes(&path)?;
        if sha1.is_empty() || !sha1.eq_ignore_ascii_case(&actual_sha1) {
            local.push((rel, path));
            continue;
        }
        if !mr {
            let ids = entry.filter(|e| e.source=="curseforge").and_then(|e| {
                Some((e.project_id.parse::<i64>().ok()?, e.version_id.parse::<i64>().ok()?))
            });
            match ids {
                Some((pid, fid)) => remote.push(json!({ "projectID": pid, "fileID": fid, "required": true })),
                None => local.push((rel, path)),
            }
            continue;
        }
        let hashes = json!({ "sha1": actual_sha1, "sha512": sha512 });
        let server = server_side(&rel,&path,entry,server_sides);
        let env = json!({ "client": "required", "server": server });
        remote.push(json!({
            "path": rel,
            "hashes": hashes,
            "downloads": [url],
            "fileSize": size,
            "env": env,
        }));
    }

    let mut staged = tempfile::NamedTempFile::new_in(
        dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
    )?;
    let mut zw = zip::ZipWriter::new(staged.as_file_mut());
    let stored = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let mut bytes = 0u64;
    let mut count = 0usize;

    if mr {
        let mut deps = serde_json::Map::new();
        deps.insert("minecraft".into(), json!(inst.mc_version));
        if let Some(v) = &loader_ver {
            let key = match inst.loader {
                Loader::Fabric => "fabric-loader",
                Loader::Quilt => "quilt-loader",
                Loader::Forge => "forge",
                Loader::Neoforge => "neoforge",
                Loader::Vanilla => "",
            };
            if !key.is_empty() {
                let version = if inst.loader == Loader::Forge {
                    crate::packs::forge_short(&inst.mc_version, v)
                } else {
                    v.as_str()
                };
                deps.insert(key.into(), json!(version));
            }
        }
        let summary = if manifest.summary.trim().is_empty() {
            manifest
                .description
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(300)
                .collect::<String>()
        } else {
            manifest.summary.clone()
        };
        let index = json!({
            "formatVersion": 1,
            "game": "minecraft",
            "versionId": manifest.version,
            "name": manifest.name,
            "summary": summary,
            "files": remote,
            "dependencies": deps,
        });
        let data = serde_json::to_vec_pretty(&index)?;
        zw.start_file("modrinth.index.json", deflated)?;
        zw.write_all(&data)?;
        bytes += data.len() as u64;
        count += 1;
    } else if mmc {
        // MultiMC / Prism: instance.cfg + mmc-pack.json + файлы в .minecraft/
        let mut comps = vec![json!({
            "uid": "net.minecraft",
            "version": inst.mc_version,
            "important": true,
        })];
        if let Some(v) = &loader_ver {
            let uid = match inst.loader {
                Loader::Fabric => Some("net.fabricmc.fabric-loader"),
                Loader::Quilt => Some("org.quiltmc.quilt-loader"),
                Loader::Forge => Some("net.minecraftforge"),
                Loader::Neoforge => Some("net.neoforged"),
                Loader::Vanilla => None,
            };
            if let Some(uid) = uid {
                let prefix = format!("{}-", inst.mc_version);
                let ver = if matches!(inst.loader, Loader::Forge) {
                    v.strip_prefix(&prefix).unwrap_or(v)
                } else {
                    v.as_str()
                };
                comps.push(json!({ "uid": uid, "version": ver }));
            }
        }
        let pack = json!({ "formatVersion": 1, "components": comps });
        let data = serde_json::to_vec_pretty(&pack)?;
        zw.start_file("mmc-pack.json", deflated)?;
        zw.write_all(&data)?;
        bytes += data.len() as u64;
        count += 1;

        let cfg = format!(
            "InstanceType=OneSix\nname={}\n",
            manifest.name.replace('\r', " ").replace('\n', " ")
        );
        zw.start_file("instance.cfg", deflated)?;
        zw.write_all(cfg.as_bytes())?;
        bytes += cfg.len() as u64;
        count += 1;

        // Наш манифест: описание и иконку MultiMC-формат не хранит.
        let data = serde_json::to_vec_pretty(manifest)?;
        zw.start_file("pack.json", deflated)?;
        zw.write_all(&data)?;
        bytes += data.len() as u64;
        count += 1;
    } else {
        let mc = json!({
            "version": inst.mc_version,
            "modLoaders": loader_id(inst, loader_ver.as_deref()),
        });
        let cf = json!({
            "minecraft": mc,
            "manifestType": "minecraftModpack",
            "manifestVersion": 1,
            "name": manifest.name,
            "version": manifest.version,
            "author": manifest.author,
            "files": remote,
            "overrides": "overrides",
        });
        let data = serde_json::to_vec_pretty(&cf)?;
        zw.start_file("manifest.json", deflated)?;
        zw.write_all(&data)?;
        bytes += data.len() as u64;
        count += 1;

        // Свой манифест рядом: описание и иконку форматы модпаков не хранят.
        let data = serde_json::to_vec_pretty(manifest)?;
        zw.start_file("pack.json", deflated)?;
        zw.write_all(&data)?;
        bytes += data.len() as u64;
        count += 1;
    }

    for (rel, path) in &local {
        let zname = if mmc {
            format!(".minecraft/{rel}")
        } else if mr && server_side(rel,path,None,server_sides)=="unsupported" {
            format!("client-overrides/{rel}")
        } else {
            format!("overrides/{rel}")
        };
        let opts = if rel.ends_with(".jar") || rel.ends_with(".zip") {
            stored
        } else {
            deflated
        };
        zw.start_file(&zname, opts)?;
        bytes += std::io::copy(&mut std::fs::File::open(path)?, &mut zw)?;
        count += 1;
    }

    zw.finish()?;
    staged.as_file().sync_all()?;
    staged.persist(dest).map_err(|e| e.error)?;
    Ok(ExportResult {
        path: dest.to_string_lossy().to_string(),
        files: count,
        bytes,
    })
}

/// Список загрузчиков для CurseForge-манифеста: `fabric-0.15.11`, `forge-47.2.0`.
fn loader_id(inst: &Instance, ver: Option<&str>) -> Value {
    let Some(v) = ver.map(str::trim).filter(|v| !v.is_empty()) else {
        return json!([]);
    };
    let id = match inst.loader {
        Loader::Fabric => format!("fabric-{v}"),
        Loader::Quilt => format!("quilt-{v}"),
        Loader::Neoforge => format!("neoforge-{v}"),
        // У Forge версия в профиле хранится как `<mc>-<версия>`.
        Loader::Forge => {
            let prefix = format!("{}-", inst.mc_version);
            format!("forge-{}", v.strip_prefix(&prefix).unwrap_or(v))
        }
        Loader::Vanilla => return json!([]),
    };
    json!([{ "id": id, "primary": true }])
}

// Keep the metadata used for the destination dialog and archive together.
// Older clients without a snapshot still export the on-disk manifest.
async fn export_manifest(inst: &Instance, snapshot: Option<PackManifest>) -> Res<PackManifest> {
    let existing = read_manifest(inst).await?;
    Ok(match snapshot {
        Some(mut m) => {
            sanitize_manifest(&mut m);
            if m.name.is_empty() { m.name = inst.name.clone(); }
            m
        }
        None => existing,
    })
}

/// Экспорт сборки: `format` = `mrpack` | `zip` (CurseForge) | `mmc` (MultiMC/Prism).
pub async fn export(
    state: &crate::state::AppState,
    id: &str,
    dest: &str,
    format: &str,
    snapshot: Option<PackManifest>,
) -> Res<ExportResult> {
    let inst = load(id).await?;
    let fmt = format.to_ascii_lowercase();
    if fmt != "mrpack" && fmt != "zip" && fmt != "mmc" {
        return err("Неизвестный формат экспорта");
    }
    let ext = if fmt == "mmc" { "zip" } else { fmt.as_str() };
    if dest.trim().is_empty() {
        return err("Не указан путь для сохранения");
    }
    let path = PathBuf::from(dest);
    if !path.is_absolute() {
        return err("Укажите полный путь для сохранения");
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(ext))
        .unwrap_or(false);
    if !ext_ok {
        // This is the path the file dialog confirmed. Do not silently
        // change it to another name that may already belong to the user.
        return err(format!("Выберите имя файла с расширением .{ext}. Ничего не сохранено."));
    }
    if let Some(parent) = path.parent() {
        if !parent.is_dir() {
            return err("Папка для сохранения не существует");
        }
    }

    let manifest = export_manifest(&inst, snapshot).await?;
    let loader_ver = detect_loader_version(&inst);
    if inst.loader != Loader::Vanilla && loader_ver.is_none() {
        return err("Не удалось определить версию загрузчика для экспорта. Запустите профиль один раз или выберите точную версию в настройках.");
    }
    let meta = crate::content::read_content_meta(&inst.id).await;
    let mut sides = HashMap::new();
    if fmt=="mrpack" {
        let ids:std::collections::BTreeSet<_>=meta.files.values().filter(|e|e.source=="modrinth"&&!e.project_id.is_empty()).map(|e|e.project_id.as_str()).collect();
        let ids:Vec<_>=ids.into_iter().collect();
        for group in ids.chunks(100) {
            let req=state.http.get("https://api.modrinth.com/v2/projects").query(&[("ids",serde_json::to_string(group)?)])
                .timeout(std::time::Duration::from_secs(8));
            // An offline export still uses the actual local JAR metadata.
            let Ok(resp)=req.send().await else {break;};
            let Ok(projects)=resp.json::<Vec<Value>>().await else {break;};
            for row in projects {if let (Some(id),Some(s))=(row["id"].as_str(),row["server_side"].as_str()){sides.insert(id.to_owned(),s.to_owned());}}
        }
    }
    tokio::task::spawn_blocking(move || {
        write_pack(&inst, &manifest, loader_ver, meta, &path, &fmt,&sides,&paths::instance_minecraft_dir(&inst.id))
    })
    .await?
}

// ---------------------------------------------------------------------------
// Тесты
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_studio_profile() -> Instance {
        let (p, stage) = crate::packs::stage_profile("Studio", "1.21.1", Loader::Vanilla, None).await.unwrap();
        crate::packs::publish_profile(p, stage).await.unwrap()
    }

    #[tokio::test]
    async fn stale_config_binding_does_not_save_or_restore_into_new_folder() {
        let mut p = test_studio_profile().await;
        let rel = "config/quality.properties";
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let original = b"quality=default";
        for root in [a.path(), b.path()] {
            std::fs::create_dir(root.join("config")).unwrap();
            std::fs::write(root.join(rel), original).unwrap();
            std::fs::write(bak(&root.join(rel)), b"quality=prior").unwrap();
        }

        crate::gamedir::switch(&mut p, a.path().to_str(), false).await.unwrap();
        let old = read_config(&p.id, rel).await.unwrap();
        crate::gamedir::switch(&mut p, b.path().to_str(), false).await.unwrap();

        let rejected = save_config(&p.id, rel, "quality=from-a", Some(&old.content), &old.binding).await;
        assert!(rejected.err().unwrap().to_string().contains("Папка игры изменилась"));
        let rejected = restore_config(&p.id, rel, Some(&old.content), &old.binding).await;
        assert!(rejected.err().unwrap().to_string().contains("Папка игры изменилась"));
        for root in [a.path(), b.path()] {
            assert_eq!(std::fs::read(root.join(rel)).unwrap(), original);
            assert_eq!(std::fs::read(bak(&root.join(rel))).unwrap(), b"quality=prior");
        }
        assert!(config_history(&p.id, rel).await.unwrap().is_empty());

        let reopened = read_config(&p.id, rel).await.unwrap();
        let fresh = save_config(&p.id, rel, "quality=from-b", Some(&reopened.content), &reopened.binding).await.unwrap();
        assert_eq!(std::fs::read(a.path().join(rel)).unwrap(), original);
        assert_eq!(std::fs::read(b.path().join(rel)).unwrap(), b"quality=from-b");
        let restored = restore_config(&p.id, rel, Some(&fresh.content), &fresh.binding).await.unwrap();
        assert_eq!(restored.content.as_bytes(), original);
    }

    #[tokio::test]
    async fn malformed_existing_pack_manifest_is_not_replaced_by_defaults() {
        let p = test_studio_profile().await;
        let file = paths::instance_dir(&p.id).join("pack.json");
        let original = br#"{"name":"Handmade","version":"2.8","summary":null,"author":"Fixture","description":"Keep these handmade release notes"}"#;
        std::fs::write(&file, original).unwrap();

        let candidate = PackManifest { version: "2.9".into(), ..Default::default() };
        assert!(info(&p.id).await.err().unwrap().to_string().contains("pack.json"));
        assert!(export_manifest(&p, None).await.is_err());
        assert!(export_manifest(&p, Some(candidate.clone())).await.is_err());
        assert!(save(&p.id, candidate.clone()).await.is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);

        std::fs::remove_file(&file).unwrap();
        assert_eq!(info(&p.id).await.unwrap().manifest.version, "1.0.0");
        assert_eq!(save(&p.id, candidate).await.unwrap().manifest.version, "2.9");
    }

    #[tokio::test]
    async fn config_save_needs_one_recoverable_copy_of_existing_bytes() {
        let p = test_studio_profile().await;
        let rel = "config/quality.properties";
        let path = paths::instance_minecraft_dir(&p.id).join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"quality=before").unwrap();
        let backup = bak(&path);
        std::fs::create_dir(&backup).unwrap();
        let hist = history_root(&p.id, rel);
        std::fs::create_dir_all(hist.parent().unwrap()).unwrap();
        std::fs::write(&hist, b"cannot create history directory here").unwrap();
        let failure = save_config(&p.id, rel, "quality=after", None, &ConfigBinding::from_instance(&p)).await.err().unwrap();
        assert!(failure.to_string().contains("Исходный файл не изменён"));
        assert_eq!(std::fs::read(&path).unwrap(), b"quality=before");

        // A usable history entry alone is enough.
        std::fs::remove_file(&hist).unwrap();
        let doc = save_config(&p.id, rel, "quality=after", None, &ConfigBinding::from_instance(&p)).await.unwrap();
        assert!(!doc.has_backup);
        let entries = config_history(&p.id, rel).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(config_version(&p.id, rel, entries[0].stamp).await.unwrap(), "quality=before");

        // A usable .bak alone is also enough.
        let prior_history = hist.with_extension("prior");
        std::fs::rename(&hist, &prior_history).unwrap();
        std::fs::write(&hist, b"history write fault").unwrap();
        std::fs::remove_dir(&backup).unwrap();
        let doc = save_config(&p.id, rel, "quality=final", None, &ConfigBinding::from_instance(&p)).await.unwrap();
        assert!(doc.has_backup);
        assert_eq!(std::fs::read(&backup).unwrap(), b"quality=after");
    }

    #[tokio::test]
    async fn restore_preserves_both_versions_if_history_is_unwritable() {
        let p = test_studio_profile().await;
        let rel = "config/quality.properties";
        let live = paths::instance_minecraft_dir(&p.id).join(rel);
        std::fs::create_dir_all(live.parent().unwrap()).unwrap();
        std::fs::write(&live, b"quality=latest").unwrap();
        std::fs::write(bak(&live), b"quality=old").unwrap();
        let history = history_root(&p.id, rel);
        std::fs::create_dir_all(history.parent().unwrap()).unwrap();
        std::fs::write(&history, b"not a history directory").unwrap();

        let error = restore_config(&p.id, rel, Some("quality=latest"), &ConfigBinding::from_instance(&p)).await.err().unwrap();
        assert!(error.to_string().contains("Исходный файл не изменён"));
        assert_eq!(std::fs::read(&live).unwrap(), b"quality=latest");
        assert_eq!(std::fs::read(bak(&live)).unwrap(), b"quality=old");
        assert!(config_history(&p.id, rel).await.is_err());

        std::fs::remove_file(&history).unwrap();
        assert_eq!(restore_config(&p.id, rel, Some("quality=latest"), &ConfigBinding::from_instance(&p)).await.unwrap().content, "quality=old");
        let listed = config_history(&p.id, rel).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(config_version(&p.id, rel, listed[0].stamp).await.unwrap(), "quality=latest");
    }

    #[tokio::test]
    async fn config_editor_refuses_stale_save_and_restore_without_touching_live_bytes() {
        let p = test_studio_profile().await;
        let rel = "config/values.json";
        let path = paths::instance_minecraft_dir(&p.id).join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = r#"{"x":0,"y":0}"#;
        let edited = r#"{"x":0,"y":2}"#;
        let intended = r#"{"x":1,"y":2}"#;
        std::fs::write(&path, original).unwrap();
        let editor = read_config(&p.id, rel).await.unwrap();
        std::fs::write(&path, edited).unwrap();
        let wrong = save_config(&p.id, rel, r#"{"x":1,"y":0}"#, Some(&editor.content), &editor.binding).await.err().unwrap();
        assert!(wrong.to_string().contains("изменился на диске"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        assert!(!bak(&path).exists());
        assert!(config_history(&p.id, rel).await.unwrap().is_empty());

        std::fs::write(bak(&path), original).unwrap();
        assert!(restore_config(&p.id, rel, Some(&editor.content), &editor.binding).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        assert_eq!(std::fs::read_to_string(bak(&path)).unwrap(), original);
        let fresh = read_config(&p.id, rel).await.unwrap();
        assert_eq!(save_config(&p.id, rel, intended, Some(&fresh.content), &fresh.binding).await.unwrap().content, intended);
        assert_eq!(std::fs::read_to_string(bak(&path)).unwrap(), edited);
    }

    #[tokio::test]
    async fn export_never_overwrites_a_neighbor_not_chosen_by_the_dialog() {
        let p = test_studio_profile().await;
        let game = paths::instance_minecraft_dir(&p.id);
        std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::write(game.join("config/demo.txt"), b"example config").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let chosen = temp.path().join("WorldPack.custom");
        let unselected = temp.path().join("WorldPack.zip");
        std::fs::write(&unselected, b"prior ZIP stand-in").unwrap();
        let state = crate::state::AppState::default();
        let refused = export(&state, &p.id, chosen.to_str().unwrap(), "mmc", None).await;
        assert!(refused.err().unwrap().to_string().contains(".zip"));
        assert!(!chosen.exists());
        assert_eq!(std::fs::read(&unselected).unwrap(), b"prior ZIP stand-in");
        let explicit = export(&state, &p.id, unselected.to_str().unwrap(), "mmc", None).await.unwrap();
        assert_eq!(Path::new(&explicit.path), unselected);
        assert!(zip::ZipArchive::new(std::fs::File::open(&unselected).unwrap()).is_ok());
    }


    #[test]
    fn historical_loader_mentions_cannot_become_portable_loader_pins() {
        for (loader, old, new, id) in [
            (Loader::Quilt,"Loading Minecraft 1.20.1 with Quilt Loader 0.24.0","Loading Minecraft 1.21.1 with Quilt Loader 0.26.0","0.26.0"),
            (Loader::Forge,"Forge mod loading, version 47.1.3, for MC 1.20.1 with MCP 123","Forge mod loading, version 52.0.4, for MC 1.21.1 with MCP 456","52.0.4"),
            (Loader::Neoforge,"ModLauncher running: args [--fml.neoForgeVersion, 20.4.10, --fml.mcVersion, 1.20.4]","ModLauncher running: args [--fml.neoForgeVersion, 21.1.7, --fml.mcVersion, 1.21.1]","21.1.7"),
        ] {
            assert_eq!(paired_loader_version(old,"1.21.1",loader),None);
            assert_eq!(paired_loader_version(new,"1.21.1",loader).as_deref(),Some(id));
        }
        assert!(paired_loader_version("Found Forge 52.0.4","1.21.1",Loader::Forge).is_none());
    }

    fn m(id: &str, name: &str) -> ModMeta {
        ModMeta {
            id: id.into(),
            name: name.into(),
            file: format!("mods/{id}.jar"),
            enabled: true,
            version: String::new(),
            loader: None,
            depends: Vec::new(),
            provides: Vec::new(),
            formats: Vec::new(),
            ids: Vec::new(),
        }
    }

    #[tokio::test]
    async fn export_embeds_the_captured_manifest_in_all_formats() {
        let (inst, scratch) = crate::packs::stage_profile("Snapshot", "1.21.1", Loader::Vanilla, None).await.unwrap();
        let game = scratch.path().join("minecraft");
        std::fs::write(game.join("config/item.json"), b"{}").unwrap();
        // This profile is not published, so a fresh disk read would use 1.0.0.
        assert_eq!(export_manifest(&inst, None).await.unwrap().version, "1.0.0");
        let captured = PackManifest { name: "Saved pack".into(), version: "2.5".into(), ..Default::default() };
        let manifest = export_manifest(&inst, Some(captured)).await.unwrap();
        for (fmt, entry, field) in [("mrpack", "modrinth.index.json", "versionId"),
                                    ("zip", "manifest.json", "version"),
                                    ("mmc", "pack.json", "version")] {
            let path = scratch.path().join(format!("2.5-{fmt}.zip"));
            write_pack(&inst, &manifest, None, Default::default(), &path, fmt, &HashMap::new(), &game).unwrap();
            let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
            let data: Value = serde_json::from_reader(archive.by_name(entry).unwrap()).unwrap();
            assert_eq!(data[field], "2.5");
            assert_eq!(data["name"], "Saved pack");
        }
    }

    #[test]
    fn clean_id_is_stable() {
        assert_eq!(clean_id("Sodium Fabric 0.5.8"), "sodium-fabric-0-5-8");
        assert_eq!(clean_id("create_1.20.1"), "create_1-20-1");
    }

    #[test]
    fn placeholder_version_is_dropped() {
        assert_eq!(clean_ver("${version}"), "");
        assert_eq!(clean_ver(" 1.2.3 "), "1.2.3");
    }

    #[test]
    fn matches_directory_and_prefix() {
        let mods = vec![m("create", "Create"), m("sodium", "Sodium")];
        assert_eq!(
            match_mod("config/create/server.toml", &mods).0.as_deref(),
            Some("create")
        );
        assert_eq!(
            match_mod("config/create-common.toml", &mods).0.as_deref(),
            Some("create")
        );
        assert_eq!(
            match_mod("config/sodium-options.json", &mods).0.as_deref(),
            Some("sodium")
        );
        assert_eq!(match_mod("config/forge-client.toml", &mods).0, None);
    }

    #[test]
    fn matches_display_name() {
        let mods = vec![m("iris", "Iris Shaders")];
        assert_eq!(
            match_mod("config/iris shaders/settings.toml", &mods).0.as_deref(),
            Some("iris")
        );
    }
}

#[cfg(test)]
mod export_location_tests {
    use super::*;

    #[tokio::test]
    async fn replacing_export_in_content_folder_never_bundles_old_output() {
        let (p, stage) = crate::packs::stage_profile("In profile", "1.21.1", Loader::Vanilla, None).await.unwrap();
        let game = stage.path().join("minecraft");
        std::fs::write(game.join("config/settings.txt"), b"ordinary content").unwrap();
        let dest = game.join("resourcepacks/MyProfile.zip");
        let manifest = read_manifest(&p).await.unwrap();
        for _ in 0..3 {
            write_pack(&p,&manifest,None,Default::default(),&dest,"mmc",&Default::default(),&game).unwrap();
            let mut zip = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
            assert!(zip.by_name(".minecraft/resourcepacks/MyProfile.zip").is_err());
            let mut plain=String::new();
            zip.by_name(".minecraft/config/settings.txt").unwrap().read_to_string(&mut plain).unwrap();
            assert_eq!(plain,"ordinary content");
            assert!(!zip.file_names().any(|n| n.contains("/.tmp") || n.ends_with(".bak")));
        }
        assert_eq!(std::fs::read_dir(game.join("resourcepacks")).unwrap().count(), 1);
    }
}
