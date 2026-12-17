//! Вкладка «Сборка»: манифест модпака, редактор конфигов, проверка и экспорт.
//!
//! Метаданные модов читаются прямо из jar-архивов (`fabric.mod.json`,
//! `quilt.mod.json`, `META-INF/mods.toml`), поэтому конфиги можно привязать к
//! конкретному моду без интернета и без внешних индексов.

use crate::error::{err, Res};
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

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDoc {
    pub path: String,
    pub content: String,
    pub size: u64,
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

async fn read_manifest(inst: &Instance) -> PackManifest {
    let path = paths::instance_dir(&inst.id).join("pack.json");
    let mut m: PackManifest = store::read_json(&path).await.unwrap_or_default();
    if m.name.trim().is_empty() {
        m.name = inst.name.clone();
    }
    sanitize_manifest(&mut m);
    m
}

/// Сохраняет манифест и возвращает свежую информацию о сборке.
pub async fn save(id: &str, mut manifest: PackManifest) -> Res<PackInfo> {
    let inst = load(id).await?;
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
    let manifest = read_manifest(&inst).await;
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
    let head = String::from_utf8_lossy(&raw).to_string();
    let patterns: &[&str] = match inst.loader {
        Loader::Fabric => &[r"Fabric Loader[^\d]{0,10}([\w.\-+]+)"],
        Loader::Quilt => &[r"Quilt Loader[^\d]{0,10}([\w.\-+]+)"],
        Loader::Forge => &[r"Forge[^\d]{0,10}([\w.\-+]+)"],
        Loader::Neoforge => &[r"NeoForge[^\d]{0,10}([\w.\-+]+)"],
        Loader::Vanilla => &[],
    };
    for p in patterns {
        let Ok(re) = regex::Regex::new(p) else {
            continue;
        };
        if let Some(c) = re.captures(&head) {
            if let Some(m) = c.get(1) {
                return Some(m.as_str().to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Моды и их метаданные
// ---------------------------------------------------------------------------

fn scan_mods(inst: &Instance) -> Vec<ModMeta> {
    let dir = paths::instance_minecraft_dir(&inst.id).join("mods");
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let Some(raw) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let (base, enabled) = match raw.strip_suffix(".disabled") {
            Some(b) => (b, false),
            None => (raw, true),
        };
        if !base.to_ascii_lowercase().ends_with(".jar") {
            continue;
        }
        let rel = format!("mods/{base}");
        out.push(mod_meta(&p, &rel, enabled));
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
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
        if loader == "fabric" {
            if let Some(deps) = q["depends"].as_object() { m.depends.extend(deps.keys().cloned()); }
        } else if let Some(deps) = q["depends"].as_array() {
            // Conditional/alternative Quilt dependencies cannot be treated as
            // unconditional required IDs without resolving their expressions.
            m.depends.extend(deps.iter().filter(|d| d["optional"].as_bool() != Some(true) && d.get("unless").is_none()).filter_map(json_id));
        }
        if let Some(p) = q["provides"].as_array() { m.provides.extend(p.iter().filter_map(json_id)); }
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
        if let Some(deps) = t.get("dependencies").and_then(|v| v.as_table()) {
            for id in &ids {
                if let Some(list) = deps.get(id).and_then(|v| v.as_array()) {
                    for d in list {
                        if d.get("mandatory").and_then(|v|v.as_bool()) == Some(false)
                            || d.get("type").and_then(|v|v.as_str()).is_some_and(|v| v != "required")
                            || d.get("side").and_then(|v|v.as_str()).is_some_and(|v| v.eq_ignore_ascii_case("server")) { continue; }
                        if let Some(id) = d.get("modId").and_then(|v|v.as_str()) { m.depends.push(id.into()); }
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
        for path in jars.iter().filter(|_| depth < 4) {
            let Some(b) = read_bounded(z, path, (*budget).min(64 * 1024 * 1024)) else { continue };
            *budget = budget.saturating_sub(b.len() as u64);
            let Ok(mut nested) = zip::ZipArchive::new(std::io::Cursor::new(b)) else { continue };
            let formats = metadata_formats(&mut nested, depth + 1, budget);
            if let Some(n) = select_format(&formats, &m.loader) {
                m.provides.extend(n.ids.iter().cloned());
                m.provides.extend(n.provides.iter().cloned());
                m.depends.extend(n.depends.iter().cloned());
            }
        }
        m.depends.sort(); m.depends.dedup();
        m.provides.sort(); m.provides.dedup();
    }
    variants.into_iter().map(|(m,_)|m).collect()
}

fn select_format<'a>(formats: &'a [ModFormat], loader: &str) -> Option<&'a ModFormat> {
    formats.iter().find(|m| m.loader == loader)
        .or_else(|| if loader == "quilt" { formats.iter().find(|m| m.loader == "fabric") } else { None })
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

async fn read_doc(id: &str, rel: &str) -> Res<ConfigDoc> {
    let path = cfg_path(id, rel)?;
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
        has_backup: bak(&path).is_file(),
    })
}

pub async fn read_config(id: &str, rel: &str) -> Res<ConfigDoc> {
    load(id).await?;
    read_doc(id, rel).await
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

pub async fn save_config(id: &str, rel: &str, content: &str) -> Res<ConfigDoc> {
    load(id).await?;
    let path = cfg_path(id, rel)?;
    if content.len() as u64 > MAX_CFG {
        return err("Файл слишком большой для редактора");
    }
    if tokio::fs::metadata(&path).await.is_ok() {
        let _ = tokio::fs::copy(&path, bak(&path)).await;
        let _ = snapshot(id, rel, &path).await;
    }
    write_text_atomic(&path, content.as_bytes()).await?;
    read_doc(id, rel).await
}

pub async fn restore_config(id: &str, rel: &str) -> Res<ConfigDoc> {
    load(id).await?;
    let path = cfg_path(id, rel)?;
    let data = match tokio::fs::read(bak(&path)).await {
        Ok(d) => d,
        Err(_) => return err("Резервная копия не найдена"),
    };
    if tokio::fs::metadata(&path).await.is_ok() {
        let _ = snapshot(id, rel, &path).await;
    }
    write_text_atomic(&path, &data).await?;
    read_doc(id, rel).await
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

async fn snapshot(id: &str, rel: &str, path: &Path) -> Res<()> {
    let data = tokio::fs::read(path).await?;
    let dir = history_root(id, rel);
    tokio::fs::create_dir_all(&dir).await?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("txt")
        .to_ascii_lowercase();
    tokio::fs::write(dir.join(format!("{stamp}.{ext}")), data).await?;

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
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let p = e.path();
            let Some(stamp) = stamp_of(&p) else { continue };
            let size = e.metadata().await.map(|m| m.len()).unwrap_or(0);
            out.push(ConfigVersion { stamp, size });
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
        "properties" | "ini" | "cfg" | "conf" => {
            let mut seen: HashMap<&str, usize> = HashMap::new();
            for (i, line) in content.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
                    continue;
                }
                let Some((key, _)) = line.split_once(['=', ':']) else {
                    continue;
                };
                let key = key.trim();
                if let Some(prev) = seen.insert(key, i + 1) {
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
    /// duplicate | loader | missing_dep | disabled_dep | known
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
    let mods = tokio::task::spawn_blocking(move || scan_mods(&inst)).await?;
    Ok(analyze_conflicts(&mods, loader, version.as_deref()))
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

fn analyze_conflicts(input: &[ModMeta], want: &str, loader_version: Option<&str>) -> Vec<ModConflict> {
    let mut mods = input.to_vec();
    for m in &mut mods {
        if let Some(f) = select_format(&m.formats, want).cloned() { apply_format(m, &f); }
    }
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
    for m in &enabled {
        have.extend(m.ids.iter().chain(&m.provides).cloned());
    }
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
    out.extend(analyze_conflicts(&mods,loader,version.as_deref()).into_iter().map(|c| PackIssue {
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

fn collect_files(game: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for base in ["mods", "config", "defaultconfigs", "resourcepacks", "shaderpacks"] {
        let root = game.join(base);
        if !root.is_dir() {
            continue;
        }
        for e in walkdir::WalkDir::new(&root)
            .max_depth(10)
            .into_iter()
            .filter_map(Result::ok)
        {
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
            out.push((crate::content::rel_slash(rel), p.to_path_buf()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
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

fn write_pack(
    inst: &Instance,
    manifest: &PackManifest,
    loader_ver: Option<String>,
    meta: crate::content::ContentMeta,
    dest: &Path,
    fmt: &str,
) -> Res<ExportResult> {
    let game = paths::instance_minecraft_dir(&inst.id);
    let files = collect_files(&game);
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
        if !mr {
            // CurseForge-манифест ссылается на файлы только парой projectID/fileID.
            let ids = entry.and_then(|e| {
                Some((e.project_id.parse::<i64>().ok()?, e.version_id.parse::<i64>().ok()?))
            });
            match ids {
                Some((pid, fid)) => remote
                    .push(json!({ "projectID": pid, "fileID": fid, "required": true })),
                None => local.push((rel, path)),
            }
            continue;
        }
        let (actual_sha1, sha512, size) = pack_file_hashes(&path)?;
        if sha1.is_empty() || !sha1.eq_ignore_ascii_case(&actual_sha1) {
            // Отредактированный локальный файл уже не совпадает с файлом CDN.
            local.push((rel, path));
            continue;
        }
        let hashes = json!({ "sha1": actual_sha1, "sha512": sha512 });
        let env = if rel.starts_with("mods/") {
            json!({ "client": "required", "server": "required" })
        } else {
            json!({ "client": "required", "server": "unsupported" })
        };
        remote.push(json!({
            "path": rel,
            "hashes": hashes,
            "downloads": [url],
            "fileSize": size,
            "env": env,
        }));
    }

    let name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("pack");
    let tmp = dest.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let f = std::fs::File::create(&tmp)?;
    let mut zw = zip::ZipWriter::new(f);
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
        } else {
            format!("overrides/{rel}")
        };
        let opts = if rel.ends_with(".jar") || rel.ends_with(".zip") {
            stored
        } else {
            deflated
        };
        zw.start_file(&zname, opts)?;
        let data = std::fs::read(path)?;
        bytes += data.len() as u64;
        zw.write_all(&data)?;
        count += 1;
    }

    zw.finish()?;
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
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

/// Экспорт сборки: `format` = `mrpack` | `zip` (CurseForge) | `mmc` (MultiMC/Prism).
pub async fn export(id: &str, dest: &str, format: &str) -> Res<ExportResult> {
    let inst = load(id).await?;
    let fmt = format.to_ascii_lowercase();
    if fmt != "mrpack" && fmt != "zip" && fmt != "mmc" {
        return err("Неизвестный формат экспорта");
    }
    let ext = if fmt == "mmc" { "zip" } else { fmt.as_str() };
    let raw = dest.trim();
    if raw.is_empty() {
        return err("Не указан путь для сохранения");
    }
    let mut path = PathBuf::from(raw);
    if !path.is_absolute() {
        return err("Укажите полный путь для сохранения");
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(ext))
        .unwrap_or(false);
    if !ext_ok {
        path.set_extension(ext);
    }
    if let Some(parent) = path.parent() {
        if !parent.is_dir() {
            return err("Папка для сохранения не существует");
        }
    }

    let manifest = read_manifest(&inst).await;
    let loader_ver = detect_loader_version(&inst);
    let meta = crate::content::read_content_meta(&inst.id).await;
    tokio::task::spawn_blocking(move || {
        write_pack(&inst, &manifest, loader_ver, meta, &path, &fmt)
    })
    .await?
}

// ---------------------------------------------------------------------------
// Тесты
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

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
