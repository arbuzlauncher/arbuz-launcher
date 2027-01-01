//! Контент профиля и миры (ТЗ §9).
//!
//! Сканируются `mods/`, `resourcepacks/`, `shaderpacks/` и
//! `saves/*/datapacks/`. Файл считается выключенным, если его имя заканчивается
//! на `.disabled`. Имя и версия мода читаются из jar, у ресурспаков и шейдеров
//! берётся имя файла без расширения.
//!
//! Миры читаются из `saves/*/level.dat` — это gzip-NBT.

pub(crate) mod transaction;

use crate::archive::Archive;
use crate::error::{err, Res};
use crate::{paths, store};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Relationships at one exact provider release; kept with its installed receipt.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CatalogRelation {
    pub project: String,
    pub version: Option<String>,
    pub required: bool,
    pub kind: String,
}

/// Запись `content.json` об одном установленном через каталог файле.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    pub source: String,
    pub project_id: String,
    pub version_id: String,
    pub sha1: String,
    /// None means an older receipt: reload its exact release before changing the graph.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<CatalogRelation>>,
}

/// Что установлено через каталог: относительный путь -> запись.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct ContentMeta {
    pub files: BTreeMap<String, Entry>,
    /// Файлы, помеченные пользователем как «изолируемые»: их наличие включает
    /// песочницу при запуске игры (см. mojang::launch).
    pub isolated: BTreeSet<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ContentItem {
    /// Относительный путь от `minecraft/` без суффикса `.disabled`.
    pub file: String,
    pub name: String,
    pub version: String,
    /// mod | rp | sh | dp
    pub kind: String,
    pub size_bytes: u64,
    pub enabled: bool,
    pub sha1: String,
    pub project_id: Option<String>,
    /// Источник, из которого файл поставлен через каталог.
    pub source: Option<String>,
    /// Абсолютный путь к иконке в кэше (для `convertFileSrc`).
    pub icon: Option<String>,
    /// Иконка проекта на CDN, если своей в архиве нет.
    pub icon_url: Option<String>,
    /// Помечен ли файл как изолируемый (песочница при запуске).
    pub isolated: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct World {
    /// Имя папки внутри `saves/`.
    pub dir: String,
    pub name: String,
    /// Выживание | Креатив | Приключение | Наблюдатель | Хардкор
    pub mode: String,
    pub last_played_ms: i64,
    pub recovery_required: bool,
    pub metadata_unreadable: bool,
}

// ---------------------------------------------------------------------------
// Метаданные jar-файла
// ---------------------------------------------------------------------------

/// Имя и версия контента из jar. Если метаданных нет — имя файла без расширения.
pub fn read_meta(path: &Path) -> (String, String) {
    archive_details(path, false).0
}

/// Иконки крупнее этого размера не показываем: это уже не иконка.
const MAX_ICON_BYTES: u64 = 256 * 1024;

/// Parse each manifest at most once and keep the ZIP directory open for the
/// icon. Multi-loader JARs may declare the name and icon in different files.
fn archive_details(path: &Path, want_icon: bool) -> ((String, String), Option<Vec<u8>>) {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let fallback = || (stem.to_string(), String::new());
    let Ok(mut z) = crate::archive::open(path) else {
        return (fallback(), None);
    };
    let mut meta = None;
    let mut icons = Vec::new();
    for manifest in ["fabric.mod.json", "quilt.mod.json"] {
        let Ok(file) = z.by_name(manifest) else { continue };
        let Ok(v) = serde_json::from_reader::<_, serde_json::Value>(std::io::BufReader::new(file)) else {
            continue;
        };
        let (loader, details) = if manifest == "fabric.mod.json" {
            (&v, &v)
        } else {
            let loader = &v["quilt_loader"];
            (loader, &loader["metadata"])
        };
        meta.get_or_insert_with(|| (
            details["name"].as_str().or(loader["id"].as_str()).unwrap_or(&stem).into(),
            loader["version"].as_str().unwrap_or("").into(),
        ));
        if !want_icon { return (meta.unwrap_or_else(fallback), None); }
        icons.extend(icon_from_json(&details["icon"]));
    }
    for manifest in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        let Ok(mut file) = z.by_name(manifest) else { continue };
        let mut text = String::new();
        if file.read_to_string(&mut text).is_err() { continue; }
        let Ok(doc) = toml::from_str::<toml::Value>(&text) else { continue };
        let Some(m) = doc.get("mods").and_then(|v| v.as_array()).and_then(|a| a.first()) else { continue };
        meta.get_or_insert_with(|| {
            let version = m.get("version").and_then(|x| x.as_str()).unwrap_or("");
            (
                m.get("displayName").and_then(|x| x.as_str()).unwrap_or(&stem).into(),
                if version.starts_with("${") { String::new() } else { version.into() },
            )
        });
        if !want_icon { return (meta.unwrap_or_else(fallback), None); }
        if let Some(logo) = m.get("logoFile").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            icons.push(logo.to_owned());
        }
    }
    let icon = if want_icon { read_icon(&mut z, &icons) } else { None };
    (meta.unwrap_or_else(fallback), icon)
}

/// Поле `icon`: строка с путём или объект «размер → путь».
fn icon_from_json(v: &serde_json::Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    let mut best: Option<(u64, &str)> = None;
    for (k, val) in v.as_object()? {
        let Ok(size) = k.parse::<u64>() else {
            continue;
        };
        let Some(p) = val.as_str() else {
            continue;
        };
        if best.map(|(s, _)| size > s).unwrap_or(true) {
            best = Some((size, p));
        }
    }
    best.map(|(_, p)| p.to_string())
}

/// PNG-иконка из архива. `None`, если её нет или она не PNG.
fn read_icon(z: &mut Archive, candidates: &[String]) -> Option<Vec<u8>> {
    for name in candidates.iter().map(String::as_str).chain(["pack.png"]) {
        let Ok(file) = z.by_name(name) else { continue };
        let size = file.size();
        if !(8..=MAX_ICON_BYTES).contains(&size) { return None; }
        let mut buf = Vec::with_capacity(size as usize);
        file.take(MAX_ICON_BYTES + 1).read_to_end(&mut buf).ok()?;
        return (buf.len() as u64 == size && buf.starts_with(b"\x89PNG")).then_some(buf);
    }
    None
}

/// Имя файла в кэше иконок: зависит от содержимого, поэтому обновление
/// мода автоматически даёт новую иконку.
fn icon_key(path: &str, size: u64, mtime_ns: u128) -> String {
    let mut h = Sha1::new();
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(size.to_string().as_bytes());
    h.update(b"\0");
    h.update(mtime_ns.to_string().as_bytes());
    let full = hex::encode(h.finalize());
    full[..20].to_string()
}

fn save_icon(file: &Path, bytes: &[u8]) -> Option<String> {
    use std::io::Write;
    let dir = file.parent()?;
    std::fs::create_dir_all(dir).ok()?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
    tmp.write_all(bytes).ok()?;
    tmp.persist(file).ok()?;
    Some(file.to_string_lossy().into_owned())
}

fn display_info(path: &Path, kind: &str, base: &str, info: &std::fs::Metadata) -> (String, String, Option<String>) {
    if kind == "dp" { return (base.into(), String::new(), None); }
    let mtime = info.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|t| t.as_nanos()).unwrap_or(0);
    // Include the physical path so equal names in separate profiles cannot
    // borrow each other's icons, even when timestamps and sizes match.
    let key = icon_key(&path.to_string_lossy(), info.len(), mtime);
    let file = paths::icons_cache_dir().join(format!("{key}.png"));
    let cached = file.is_file();
    let (meta, bytes) = if cached && kind != "mod" {
        ((String::new(), String::new()), None)
    } else {
        archive_details(path, !cached)
    };
    let icon = if cached { Some(file.to_string_lossy().into_owned()) }
        else { bytes.as_deref().and_then(|data| save_icon(&file, data)) };
    let (name, version) = if kind == "mod" { meta } else { (base.into(), String::new()) };
    (name, version, icon)
}

// ---------------------------------------------------------------------------
// Пути
// ---------------------------------------------------------------------------

/// Относительный путь в виде `mods/x.jar` (прямые слэши) — идентификатор файла
/// для фронтенда, одинаковый на любой платформе.
pub(crate) fn rel_slash(p: &Path) -> String {
    p.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Компонент относительного пути небезопасен: `..`, диск/ADS (`:`), NUL, а
/// также компоненты, которые Windows нормализует в `.`/`..` (завершающие
/// пробелы и точки). Без этой проверки `".. "` проходит как обычное имя, а
/// Win32 затем схлопывает его в `..` и уводит запись за пределы каталога.
pub(crate) fn bad_component(part: &str) -> bool {
    if part.contains(':') || part.contains('\0') {
        return true;
    }
    let trimmed = part.trim_end_matches([' ', '.']);
    trimmed.is_empty() || trimmed == "." || trimmed == ".."
}

/// Относительный путь из компонентов архива/индекса, безопасный для `join`.
/// `None`, если путь пустой или содержит небезопасный компонент.
pub(crate) fn safe_rel(raw: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut any = false;
    for part in raw.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if bad_component(part) {
            return None;
        }
        out.push(part);
        any = true;
    }
    if any {
        Some(out)
    } else {
        None
    }
}

/// Относительный путь от `gameDir` в абсолютный. Отвергает выход за пределы
/// папки профиля: `..`, абсолютные пути и префиксы диска.
pub(crate) fn safe_join(game: &Path, rel: &str) -> Res<PathBuf> {
    match safe_rel(rel) {
        Some(r) => Ok(game.join(r)),
        None => err("Недопустимый путь файла"),
    }
}

fn with_disabled(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_os_string();
    s.push(".disabled");
    PathBuf::from(s)
}

/// A missing file is normal. Do not mask an unreadable directory or file as
/// missing when deciding whether we own, may update, or may replace a file.
pub(crate) fn existing_file(path: &Path) -> Res<bool> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn file_sha1(path: &Path) -> Res<String> {
    let mut file = std::fs::File::open(path)?;
    let mut bytes = [0; 65536];
    let mut digest = Sha1::new();
    loop {
        let n = file.read(&mut bytes)?;
        if n == 0 { break; }
        digest.update(&bytes[..n]);
    }
    Ok(hex::encode(digest.finalize()))
}

pub(crate) fn receipt_matches(path: &Path, entry: &Entry) -> Res<bool> {
    if entry.sha1.len() != 40 || !entry.sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(false);
    }
    Ok(file_sha1(path)?.eq_ignore_ascii_case(&entry.sha1))
}

fn strip_disabled(s: &str) -> &str {
    s.strip_suffix(".disabled").unwrap_or(s)
}

fn is_disabled(name: &str) -> bool {
    name.ends_with(".disabled")
}

/// Расширения, которые считаются контентом указанного вида.
fn is_content(kind: &str, name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else { return false };
    match kind {
        "mod" => ext.eq_ignore_ascii_case("jar"),
        "rp" | "sh" => ext.eq_ignore_ascii_case("zip"),
        "dp" => ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("jar"),
        _ => false,
    }
}

// Directory-only queries for the profile filter and RAM suggestion. Neither
// needs ZIP metadata, receipt checks, icons or any network requests.
fn optional_dir(dir: &Path) -> std::io::Result<Option<std::fs::ReadDir>> {
    use std::io::ErrorKind::NotFound;
    match std::fs::read_dir(dir) {
        Ok(rd) => Ok(Some(rd)),
        Err(e) if e.kind() == NotFound &&
            std::fs::symlink_metadata(dir).is_err_and(|e| e.kind() == NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

fn entry_type(entry: &std::fs::DirEntry) -> std::io::Result<std::fs::FileType> {
    let ty = entry.file_type()?;
    if ty.is_symlink() { Ok(entry.path().metadata()?.file_type()) } else { Ok(ty) }
}

fn content_files(dir: &Path, kind: &str, enabled_only: bool, limit: usize) -> std::io::Result<usize> {
    let Some(rd) = optional_dir(dir)? else { return Ok(0) };
    let mut count = 0;
    for entry in rd {
        let entry = entry?;
        let file = entry.file_name();
        let Some(name) = file.to_str() else { continue };
        if enabled_only && is_disabled(name) { continue; }
        if is_content(kind, strip_disabled(name)) && entry_type(&entry)?.is_file() {
            count += 1;
            if count == limit { break; }
        }
    }
    Ok(count)
}

pub(crate) fn enabled_mod_count(game: &Path) -> std::io::Result<usize> {
    std::fs::metadata(game)?;
    content_files(&game.join("mods"), "mod", true, usize::MAX)
}

const CONTENT_DIRS: [(&str, &str); 3] = [
    ("mods", "mod"), ("resourcepacks", "rp"), ("shaderpacks", "sh"),
];

pub(crate) fn is_empty_profile(game: &Path) -> std::io::Result<bool> {
    // Unknown (e.g. unavailable external drive) must remain visible.
    std::fs::metadata(game)?;
    for (folder, kind) in CONTENT_DIRS {
        if content_files(&game.join(folder), kind, false, 1)? != 0 { return Ok(false); }
    }
    if let Some(worlds) = optional_dir(&game.join("saves"))? {
        for world in worlds {
            let world = world?;
            if entry_type(&world)?.is_dir() &&
                content_files(&world.path().join("datapacks"), "dp", false, 1)? != 0 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Сканирование
// ---------------------------------------------------------------------------

/// A logical receipt cannot be assigned to both physical copies.
fn display_receipt(path: &Path, sibling: &Path, entry: &Entry) -> bool {
    match existing_file(sibling) {
        Err(_) => false,
        Ok(false) if entry.sha1.is_empty() => true, // legacy display only
        Ok(false) => receipt_matches(path, entry).unwrap_or(false),
        Ok(true) => receipt_matches(path, entry).unwrap_or(false)
            && matches!(receipt_matches(sibling, entry), Ok(false)),
    }
}

/// The world picker only needs ownership of one project. Skip all unrelated
/// resources, mod archives, manifests and icon extraction.
pub(crate) fn installed_datapack_worlds(
    game: &Path, meta: &ContentMeta, source: &str, project_id: &str,
) -> BTreeSet<String> {
    let mut worlds = BTreeSet::new();
    for (rel, entry) in &meta.files {
        if entry.source != source || entry.project_id != project_id || rel.contains('\\') {
            continue;
        }
        let Some((world, name)) = rel.strip_prefix("saves/").and_then(|p| p.split_once("/datapacks/")) else {
            continue;
        };
        if world.contains('/') || name.contains('/') || !is_content("dp", name) || worlds.contains(world)
            || bad_component(world) || bad_component(name) {
            continue;
        }
        let Ok(on) = safe_join(game, rel) else { continue };
        let off = with_disabled(&on);
        if (existing_file(&on).unwrap_or(false) && display_receipt(&on, &off, entry))
            || (existing_file(&off).unwrap_or(false) && display_receipt(&off, &on, entry))
        {
            worlds.insert(world.to_string());
        }
    }
    worlds
}

fn push_item(
    path: &Path,
    kind: &str,
    game: &Path,
    meta: &ContentMeta,
    out: &mut Vec<ContentItem>,
) {
    let Some(raw) = path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let (base, enabled) = if is_disabled(raw) {
        (strip_disabled(raw), false)
    } else {
        (raw, true)
    };
    if !is_content(kind, base) {
        return;
    }
    let Ok(rel) = path.strip_prefix(game) else {
        return;
    };
    // `file` всегда без суффикса `.disabled` — это стабильный идентификатор,
    // по которому работают включение, выключение и удаление.
    let file = rel_slash(&rel.with_file_name(base));
    let Ok(info) = std::fs::metadata(path) else { return };
    if !info.is_file() { return; }
    let size_bytes = info.len();
    let (name, version, icon) = display_info(path, kind, base, &info);
    let entry = meta.files.get(&file).filter(|entry| {
        let sibling = if enabled { with_disabled(path) } else { path.with_file_name(base) };
        display_receipt(path, &sibling, entry)
    });
    let isolated = meta.isolated.contains(&file);
    out.push(ContentItem {
        file,
        name,
        version,
        kind: kind.to_string(),
        size_bytes,
        enabled,
        sha1: entry.map(|e| e.sha1.clone()).unwrap_or_default(),
        project_id: entry.map(|e| e.project_id.clone()),
        source: entry.map(|e| e.source.clone()),
        icon,
        icon_url: None,
        isolated,
    });
}

/// Обходит одну папку и добавляет найденный контент вида `kind`.
fn scan_dir(dir: &Path, kind: &str, game: &Path, meta: &ContentMeta, out: &mut Vec<ContentItem>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        push_item(&entry.path(), kind, game, meta, out);
    }
}

/// Датапаки лежат внутри миров: `saves/<world>/datapacks/`.
fn scan_datapacks(game: &Path, meta: &ContentMeta, out: &mut Vec<ContentItem>) {
    let Ok(rd) = std::fs::read_dir(game.join("saves")) else {
        return;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if dir.is_dir() {
            scan_dir(&dir.join("datapacks"), "dp", game, meta, out);
        }
    }
}

fn scan(game: &Path, meta: &ContentMeta) -> Res<Vec<ContentItem>> {
    let mut out: Vec<ContentItem> = Vec::new();
    for (folder, kind) in CONTENT_DIRS {
        scan_dir(&game.join(folder), kind, game, meta, &mut out);
    }
    scan_datapacks(game, meta, &mut out);
    out.sort_by_cached_key(|item| (item.kind.clone(), item.name.to_lowercase()));
    Ok(out)
}

pub(crate) async fn read_content_meta(id: &str) -> ContentMeta {
    store::read_json::<ContentMeta>(&paths::instance_content_json(id))
        .await
        .unwrap_or_default()
}

/// Читает `content.json` профиля (что установлено через каталог).
pub async fn load_meta(id: &str) -> ContentMeta {
    read_content_meta(id).await
}

/// Пишет `content.json` профиля.
pub async fn save_meta(id: &str, meta: &ContentMeta) -> Res<()> {
    store::write_json_atomic(&paths::instance_content_json(id), meta).await
}

/// Список установленного контента профиля.
pub async fn list(id: &str) -> Res<Vec<ContentItem>> {
    let game = paths::instance_minecraft_dir(id);
    let meta = read_content_meta(id).await;
    tokio::task::spawn_blocking(move || scan(&game, &meta)).await?
}

// ---------------------------------------------------------------------------
// Включение, выключение, удаление
// ---------------------------------------------------------------------------

/// Помечает файл как изолируемый или снимает пометку.
pub async fn set_isolated(id: &str, file: &str, isolated: bool) -> Res<()> {
    let file = safe_rel(strip_disabled(file)).ok_or_else(|| crate::error::AppError::Msg("Недопустимый путь файла".into()))?;
    let key = rel_slash(&file);
    let mut meta: ContentMeta = store::read_json(&paths::instance_content_json(id)).await?;
    if isolated {
        meta.isolated.insert(key);
    } else {
        meta.isolated.remove(&key);
    }
    save_meta(id, &meta).await
}

/// Включает или выключает файл: `enabled=false` → `X` становится `X.disabled`,
/// `enabled=true` → суффикс `.disabled` убирается.
pub async fn toggle(id: &str, file: &str, enabled: bool) -> Res<()> {
    let game = paths::instance_minecraft_dir(id);
    let on = safe_join(&game, strip_disabled(file))?;
    let off = with_disabled(&on);

    tokio::task::spawn_blocking(move || -> Res<()> {
        if on.is_file() && off.is_file() {
            return err("Есть активная и выключенная копии файла. Сначала устраните дубликат.");
        }
        if enabled {
            if off.is_file() {
                std::fs::rename(&off, &on)?;
            } else if !on.is_file() {
                return err("Файл не найден");
            }
        } else if on.is_file() {
            std::fs::rename(&on, &off)?;
        } else if !off.is_file() {
            return err("Файл не найден");
        }
        Ok(())
    })
    .await?
}

/// Удаляет именно выбранное состояние файла. Для старого вызова без состояния
/// допускается только единственная копия; в неоднозначном случае профиль не меняется.
pub async fn remove(id: &str, file: &str, enabled: Option<bool>) -> Res<()> {
    let game = paths::instance_minecraft_dir(id);
    let rel = safe_rel(strip_disabled(file))
        .ok_or_else(|| crate::error::AppError::Msg("Недопустимый путь файла".into()))?;
    let key = rel_slash(&rel);
    let path = game.join(rel);
    let disabled_path = with_disabled(&path);
    let on = existing_file(&path)?;
    let off = existing_file(&disabled_path)?;
    let selected = match (enabled, on, off) {
        (Some(true), true, _) | (None, true, false) => key.clone(),
        (Some(false), _, true) | (None, false, true) => format!("{key}.disabled"),
        (None, true, true) => return err("Есть две копии файла. Выберите конкретную строку в списке контента."),
        _ => return err("Выбранный файл не найден"),
    };

    let metadata = paths::instance_content_json(id);
    let mut meta: ContentMeta = store::read_json(&metadata).await?;
    tokio::task::spawn_blocking(move || {
        if on && off {
            let (removed, other) = if enabled == Some(true) { (path, disabled_path) } else { (disabled_path, path) };
            if let Some(entry) = meta.files.get(&key) {
                if !receipt_matches(&other, entry)? || receipt_matches(&removed, entry)? {
                    meta.files.remove(&key);
                }
            }
        } else {
            meta.files.remove(&key);
            meta.isolated.remove(&key);
        }
        transaction::Transaction::new(&game)?.commit(
            BTreeSet::from([selected]), &metadata, &meta,
        )
    }).await?
}

// ---------------------------------------------------------------------------
// Миры
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct LevelDat {
    #[serde(rename = "Data")]
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    #[serde(rename = "LevelName", default)]
    name: String,
    #[serde(rename = "GameType", default)]
    game_type: i32,
    #[serde(rename = "LastPlayed", default)]
    last_played: i64,
    #[serde(rename = "hardcore", default)]
    hardcore: i8,
    #[serde(default)]
    difficulty_settings: Option<DifficultySettings>,
}

#[derive(Deserialize)]
struct DifficultySettings {
    #[serde(default)]
    hardcore: Option<i8>,
}

fn mode_label(game_type: i32, hardcore: i8) -> &'static str {
    if hardcore != 0 {
        return "Хардкор";
    }
    match game_type {
        1 => "Креатив",
        2 => "Приключение",
        3 => "Наблюдатель",
        _ => "Выживание",
    }
}

/// Предел распакованного `level.dat`: защита от gzip-бомбы (миры приходят в
/// том числе из `overrides/` публичных сборок).
const MAX_LEVEL_DAT: u64 = 64 * 1024 * 1024;

/// Читает один `level.dat` (gzip-NBT).
fn read_level(dir: &Path, level: &Path) -> Res<Option<World>> {
    let f = match std::fs::File::open(level) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let gz = flate2::read::GzDecoder::new(std::io::BufReader::new(f));
    let mut buf = Vec::new();
    if let Err(e) = gz.take(MAX_LEVEL_DAT).read_to_end(&mut buf) {
        use std::io::ErrorKind::{InvalidData, InvalidInput, UnexpectedEof};
        // Damaged gzip may still have a vanilla recovery copy.
        if matches!(e.kind(), InvalidData | InvalidInput | UnexpectedEof) { return Ok(None); }
        return Err(e.into());
    }
    if buf.len() as u64 >= MAX_LEVEL_DAT {
        return Ok(None);
    }
    let Ok(lvl) = fastnbt::from_bytes::<LevelDat>(&buf) else { return Ok(None); };

    let Some(dir_name) = dir.file_name() else { return Ok(None); };
    let dir_name = dir_name.to_string_lossy().to_string();
    let name = if lvl.data.name.trim().is_empty() {
        dir_name.clone()
    } else {
        lvl.data.name
    };
    Ok(Some(World {
        dir: dir_name,
        name,
        mode: mode_label(lvl.data.game_type, lvl.data.difficulty_settings.and_then(|s| s.hardcore).unwrap_or(lvl.data.hardcore)).to_string(),
        last_played_ms: lvl.data.last_played,
        recovery_required: false,
        metadata_unreadable: false,
    }))
}

fn unreadable_world(dir: &Path) -> World {
    let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    World { dir: name.clone(), name, mode: String::new(), last_played_ms: 0,
        recovery_required: false, metadata_unreadable: true }
}

fn read_worlds(game: &Path) -> Res<Vec<World>> {
    let mut out: Vec<World> = Vec::new();
    let saves = game.join("saves");
    let rd = match std::fs::read_dir(&saves) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A dangling link is an unreadable saves folder, not a new game.
            match std::fs::symlink_metadata(&saves) {
                Err(m) if m.kind() == std::io::ErrorKind::NotFound => return Ok(out),
                Err(m) => return Err(m.into()),
                Ok(_) => return Err(e.into()),
            }
        }
        Err(e) => return Err(e.into()),
    };
    for entry in rd {
        let dir = entry?.path();
        match std::fs::metadata(&dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => continue,
            Err(e) => {
                match std::fs::symlink_metadata(&dir) {
                    // A broken/unreadable link is a problem with this one
                    // save, not with the whole saves folder.
                    Ok(meta) if meta.is_symlink() || meta.is_dir() => out.push(unreadable_world(&dir)),
                    Err(missing) if e.kind() == std::io::ErrorKind::NotFound
                        && missing.kind() == std::io::ErrorKind::NotFound => {}
                    _ => return Err(e.into()),
                }
                continue;
            }
        }
        let primary = dir.join("level.dat");
        let backup = dir.join("level.dat_old");
        if let Ok(Some(w)) = read_level(&dir, &primary) {
            out.push(w);
            continue;
        }
        if let Ok(Some(mut w)) = read_level(&dir, &backup) {
            // Expose vanilla recovery without replacing damaged/missing user data.
            w.recovery_required = true;
            out.push(w);
            continue;
        }
        // Keep a recognisable save visible but not playable even when neither
        // metadata file is readable. Empty/unrelated folders remain ignored.
        if [&primary, &backup, &dir.join("region")].iter().any(|file| {
            match std::fs::symlink_metadata(file) {
                Ok(_) => true,
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            }
        }) {
            out.push(unreadable_world(&dir));
        }

    }
    out.sort_by(|a, b| b.last_played_ms.cmp(&a.last_played_ms));
    Ok(out)
}

/// Only an intact primary level may be quick-launched. Resolve the name as
/// one folder, never as a path supplied by the frontend.
pub(crate) fn require_playable_world(game: &Path, world: &str) -> Res<()> {
    use std::path::Component;
    let mut parts = Path::new(world).components();
    if !matches!(parts.next(), Some(Component::Normal(name)) if name == std::ffi::OsStr::new(world)) ||
        parts.next().is_some() || world.contains(['/', '\\']) {
        return crate::error::err("Некорректное имя папки мира");
    }
    let dir = game.join("saves").join(world);
    match read_level(&dir, &dir.join("level.dat"))? {
        Some(_) => Ok(()),
        None => crate::error::err("Нет рабочего level.dat. Восстановите мир в Minecraft."),
    }
}

/// Миры профиля, свежие сверху.
pub async fn worlds(id: &str) -> Res<Vec<World>> {
    let profile = crate::store::read_instance(id).await?;
    let game = paths::instance_minecraft_dir(id);
    tokio::task::spawn_blocking(move || {
        crate::gamedir::require_readable_game_binding(&game, profile.game_dir.as_deref())?;
        read_worlds(&game)
    }).await?
}

// ---------------------------------------------------------------------------
// Скриншоты
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Shot {
    pub file: String,
    pub size: u64,
    pub modified: i64,
}

/// Скриншоты профиля: `minecraft/screenshots/*.png|jpg|jpeg`, свежие сверху.
pub async fn screenshots(id: &str) -> Res<Vec<Shot>> {
    let dir = paths::instance_minecraft_dir(id).join("screenshots");
    let mut out: Vec<Shot> = Vec::new();
    let mut rd = match tokio::fs::read_dir(&dir).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    while let Some(entry) = rd.next_entry().await? {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let ext = path
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        out.push(Shot {
            file: name.to_string(),
            size: meta.len(),
            modified,
        });
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.file.cmp(&b.file)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_saves_directory_is_an_empty_list() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        assert!(read_worlds(root).unwrap().is_empty());
        std::fs::write(root.join("saves"), b"preserve me").unwrap();
        assert!(read_worlds(root).is_err());
        assert_eq!(std::fs::read(root.join("saves")).unwrap(), b"preserve me");
    }

    #[cfg(unix)]
    #[test]
    fn dangling_world_link_keeps_its_warning_and_other_playable_saves() {
        use std::{io::Write, os::unix::fs::symlink};
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let good = root.join("saves/healthy");
        std::fs::create_dir_all(&good).unwrap();
        let data = fastnbt::Value::Compound(std::collections::HashMap::from([
            ("Data".into(), fastnbt::Value::Compound(Default::default())),
        ]));
        let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(good.join("level.dat")).unwrap(), flate2::Compression::fast());
        gz.write_all(&fastnbt::to_bytes(&data).unwrap()).unwrap();
        gz.finish().unwrap();
        let link = root.join("saves/world-link");
        symlink("missing-folder", &link).unwrap();
        let worlds = read_worlds(root).unwrap();
        assert_eq!(worlds.len(), 2);
        assert!(worlds.iter().find(|w| w.dir == "world-link").unwrap().metadata_unreadable);
        assert!(!worlds.iter().find(|w| w.dir == "healthy").unwrap().metadata_unreadable);
        assert!(require_playable_world(root, "healthy").is_ok());
        assert!(require_playable_world(root, "world-link").is_err());
        assert_eq!(std::fs::read_link(link).unwrap(), Path::new("missing-folder"));
    }

    #[test]
    fn backup_worlds_are_listed_without_restoring_and_modern_hardcore_wins() {
        use fastnbt::Value as N;
        use std::{collections::HashMap, io::Write as _};
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = root.join("saves/fixture");
        std::fs::create_dir_all(&dir).unwrap();
        let data = |legacy, modern: Option<i8>| {
            let mut fields = HashMap::from([("hardcore".into(), N::Byte(legacy))]);
            if let Some(flag) = modern {
                fields.insert("difficulty_settings".into(), N::Compound(HashMap::from([("hardcore".into(), N::Byte(flag))])));
            }
            let nbt = N::Compound(HashMap::from([("Data".into(), N::Compound(fields))]));
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(&fastnbt::to_bytes(&nbt).unwrap()).unwrap();
            gz.finish().unwrap()
        };
        std::fs::write(dir.join("level.dat_old"), data(0,Some(1))).unwrap();
        let worlds = read_worlds(&root).unwrap();
        assert_eq!(worlds.len(),1);
        assert!(worlds[0].recovery_required);
        assert!(require_playable_world(&root, "fixture").is_err());
        assert!(require_playable_world(&root, "../fixture").is_err());
        assert_eq!(worlds[0].mode,"Хардкор");
        assert!(!dir.join("level.dat").exists());
        std::fs::write(dir.join("level.dat"), data(1,None)).unwrap();
        assert_eq!(read_worlds(&root).unwrap()[0].mode,"Хардкор");
        std::fs::write(dir.join("level.dat"), data(1,Some(0))).unwrap();
        let w = &read_worlds(&root).unwrap()[0];
        assert!(!w.recovery_required);
        assert!(require_playable_world(&root, "fixture").is_ok());
        assert_eq!(w.mode,"Выживание");
        std::fs::write(dir.join("level.dat"), b"broken").unwrap();
        assert!(read_worlds(&root).unwrap()[0].recovery_required);
        assert!(require_playable_world(&root, "fixture").is_err());
        assert_eq!(std::fs::read(dir.join("level.dat")).unwrap(), b"broken");
        std::fs::remove_file(dir.join("level.dat")).unwrap();
        std::fs::create_dir(dir.join("level.dat")).unwrap();
        assert!(read_worlds(&root).unwrap()[0].recovery_required);
        assert!(dir.join("level.dat").is_dir());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn damaged_world_is_not_hidden_alongside_playable_and_empty_folders() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path();
        let damaged = game.join("saves/damaged");
        let healthy = game.join("saves/healthy");
        for child in [&damaged, &healthy, &game.join("saves/unrelated")] {
            std::fs::create_dir_all(child).unwrap();
        }
        let primary = damaged.join("level.dat");
        let backup = damaged.join("level.dat_old");
        std::fs::write(&primary, b"damaged primary").unwrap();
        std::fs::write(&backup, b"damaged backup").unwrap();
        let nbt = fastnbt::Value::Compound(std::collections::HashMap::from([
            ("Data".into(), fastnbt::Value::Compound(Default::default())),
        ]));
        let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(healthy.join("level.dat")).unwrap(), flate2::Compression::fast());
        use std::io::Write;
        gz.write_all(&fastnbt::to_bytes(&nbt).unwrap()).unwrap();
        gz.finish().unwrap();
        let worlds = read_worlds(game).unwrap();
        assert_eq!(worlds.len(), 2);
        let invalid = worlds.iter().find(|w| w.dir == "damaged").unwrap();
        assert!(invalid.metadata_unreadable && !invalid.recovery_required);
        assert!(!worlds.iter().find(|w| w.dir == "healthy").unwrap().metadata_unreadable);
        assert!(require_playable_world(game, "damaged").is_err());
        assert!(require_playable_world(game, "healthy").is_ok());
        assert_eq!(std::fs::read(primary).unwrap(), b"damaged primary");
        assert_eq!(std::fs::read(backup).unwrap(), b"damaged backup");
    }

    #[test]
    fn world_picker_matches_full_scan_for_physical_and_legacy_datapacks() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        let mut meta = ContentMeta::default();
        for world in ["active", "disabled", "legacy", "stale", "mixed", "ambiguous", "missing"] {
            let rel = format!("saves/{world}/datapacks/example.zip");
            let path = game.join(&rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if world != "missing" {
                std::fs::write(&path, if world == "stale" { "changed" } else { "original" }).unwrap();
            }
            match world {
                "disabled" => std::fs::rename(&path, with_disabled(&path)).unwrap(),
                "mixed" => std::fs::write(with_disabled(&path), "other").unwrap(),
                "ambiguous" => std::fs::write(with_disabled(&path), "original").unwrap(),
                _ => {}
            }
            meta.files.insert(rel, Entry {
                source: "modrinth".into(), project_id: "one".into(),
                sha1: if world == "legacy" { String::new() } else { hex::encode(Sha1::digest(b"original")) },
                ..Entry::default()
            });
        }
        let expected = scan(game, &meta).unwrap().into_iter()
            .filter(|item| item.project_id.as_deref() == Some("one"))
            .map(|item| item.file.split('/').nth(1).unwrap().to_string()).collect::<BTreeSet<_>>();
        assert_eq!(expected, BTreeSet::from(["active", "disabled", "legacy", "mixed"].map(String::from)));
        assert_eq!(installed_datapack_worlds(game, &meta, "modrinth", "one"), expected);
        assert!(installed_datapack_worlds(game, &meta, "curseforge", "one").is_empty());
        assert!(installed_datapack_worlds(game, &meta, "modrinth", "other").is_empty());
    }

    #[test]
    fn safe_join_rejects_escape() {
        let game = Path::new("C:/data/instances/x/minecraft");
        assert!(safe_join(game, "../other/file.jar").is_err());
        assert!(safe_join(game, "mods/../../file.jar").is_err());
        assert!(safe_join(game, "C:/Windows/system32").is_err());
        assert!(safe_join(game, "mods/a.jar:stream").is_err());
        assert!(safe_join(game, "").is_err());
    }

    #[test]
    fn safe_join_keeps_normal_path() {
        let game = Path::new("C:/data/instances/x/minecraft");
        let p = safe_join(game, "mods/sodium.jar").unwrap_or_default();
        let rel = p.strip_prefix(game).unwrap_or(Path::new(""));
        assert_eq!(rel_slash(rel), "mods/sodium.jar");
    }

    #[test]
    fn safe_join_rejects_windows_normalized_components() {
        let game = Path::new("C:/data/instances/x/minecraft");
        // Windows схлопывает завершающие пробелы и точки, поэтому ".. " == "..".
        assert!(safe_join(game, ".. /.. /evil.jar").is_err());
        assert!(safe_join(game, "mods/.. /evil.jar").is_err());
        assert!(safe_join(game, ".../evil.jar").is_err());
        assert!(safe_join(game, "mods/sodium.jar").is_ok());
    }

    #[test]
    fn bad_component_matches_windows_normalization() {
        assert!(bad_component(".."));
        assert!(bad_component(".. "));
        assert!(bad_component(".. ."));
        assert!(bad_component("..."));
        assert!(bad_component("a:b"));
        assert!(bad_component("x\0y"));
        assert!(!bad_component("mods"));
        assert!(!bad_component("sodium-1.0.jar"));
    }

    #[test]
    fn safe_rel_neutralizes_absolute_and_unc() {
        let slash = |p: PathBuf| p.to_string_lossy().replace('\\', "/");
        // Абсолютные и UNC-пути становятся относительными внутри каталога.
        assert_eq!(safe_rel("/etc/passwd").map(slash), Some("etc/passwd".to_string()));
        assert_eq!(
            safe_rel("\\\\server\\share\\x.jar").map(slash),
            Some("server/share/x.jar".to_string())
        );
        // Диск и ADS отвергаются.
        assert!(safe_rel("C:/Windows/x").is_none());
        assert!(safe_rel("a.jar:stream").is_none());
        assert!(safe_rel("").is_none());
    }

    #[test]
    fn disabled_suffix_round_trip() {
        let p = Path::new("mods/a.jar");
        let d = with_disabled(p);
        assert_eq!(d.file_name().and_then(|s| s.to_str()), Some("a.jar.disabled"));
        assert_eq!(strip_disabled("a.jar.disabled"), "a.jar");
        assert_eq!(strip_disabled("a.jar"), "a.jar");
    }

    #[test]
    fn lightweight_queries_match_content_types_without_opening_archives() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        assert!(is_empty_profile(game).unwrap());
        assert_eq!(enabled_mod_count(game).unwrap(), 0);
        std::fs::create_dir_all(game.join("mods/folder.jar")).unwrap();
        std::fs::write(game.join("mods/README.txt"), []).unwrap();
        assert!(is_empty_profile(game).unwrap());
        for (rel, enabled) in [
            ("mods/a.JAR", 1), ("mods/a.jar.disabled", 0), ("resourcepacks/r.ZIP", 0),
            ("shaderpacks/s.zip.disabled", 0), ("saves/one/datapacks/d.jar", 0),
            ("saves/two/datapacks/d.ZIP.disabled", 0),
        ] {
            let path = game.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"not a zip").unwrap();
            assert!(!is_empty_profile(game).unwrap(), "{rel}");
            assert_eq!(enabled_mod_count(game).unwrap(), enabled, "{rel}");
            std::fs::remove_file(path).unwrap();
        }
        assert!(is_empty_profile(game).unwrap());
        std::fs::write(game.join("mods/a.jar"), []).unwrap();
        std::fs::write(game.join("mods/b.jar"), []).unwrap();
        std::fs::write(game.join("mods/c.jar.disabled"), []).unwrap();
        assert_eq!(enabled_mod_count(game).unwrap(), 2);
    }

    #[test]
    fn unavailable_directories_are_not_empty_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        assert!(is_empty_profile(&game.join("unavailable")).is_err());
        std::fs::write(game.join("mods"), []).unwrap();
        assert!(is_empty_profile(game).is_err());
        assert!(enabled_mod_count(game).is_err());
    }

    #[test]
    fn content_kinds_by_extension() {
        assert!(is_content("mod", "sodium.jar"));
        assert!(!is_content("mod", "sodium.zip"));
        assert!(is_content("rp", "faithful.zip"));
        assert!(is_content("sh", "bsl.zip"));
        assert!(is_content("dp", "tweak.zip"));
        assert!(is_content("dp", "tweak.jar"));
    }

    #[test]
    fn mode_labels() {
        assert_eq!(mode_label(0, 0), "Выживание");
        assert_eq!(mode_label(1, 0), "Креатив");
        assert_eq!(mode_label(2, 0), "Приключение");
        assert_eq!(mode_label(3, 0), "Наблюдатель");
        assert_eq!(mode_label(0, 1), "Хардкор");
    }

    #[test]
    fn icon_from_string() {
        let v = serde_json::json!("assets/icon.png");
        assert_eq!(icon_from_json(&v).as_deref(), Some("assets/icon.png"));
    }

    #[test]
    fn icon_from_size_map_picks_largest() {
        let v = serde_json::json!({ "32": "a.png", "128": "b.png", "64": "c.png" });
        assert_eq!(icon_from_json(&v).as_deref(), Some("b.png"));
    }

    #[test]
    fn icon_absent_is_none() {
        assert!(icon_from_json(&serde_json::Value::Null).is_none());
        assert!(icon_from_json(&serde_json::json!({})).is_none());
        assert!(icon_from_json(&serde_json::json!({ "not-a-size": "a.png" })).is_none());
    }

    #[test]
    fn icon_key_changes_with_content() {
        assert_eq!(icon_key("mods/a.jar", 10, 1), icon_key("mods/a.jar", 10, 1));
        assert_ne!(icon_key("mods/a.jar", 10, 1), icon_key("mods/a.jar", 11, 1));
        assert_ne!(icon_key("mods/a.jar", 10, 1), icon_key("mods/a.jar", 10, 2));
        assert_ne!(icon_key("mods/a.jar", 10, 1), icon_key("mods/b.jar", 10, 1));
    }

    /// Небольшой PNG: важна только сигнатура, картинку никто не рисует.
    const PNG_STUB: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x00";

    /// Собирает zip во временном файле.
    fn write_zip(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        use std::io::Write as _;
        let path = std::env::temp_dir().join(name);
        let Ok(f) = std::fs::File::create(&path) else {
            panic!("не удалось создать {path:?}");
        };
        let mut w = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (n, data) in files {
            if let Err(e) = w.start_file(*n, opts) {
                panic!("start_file: {e}");
            }
            if let Err(e) = w.write_all(data) {
                panic!("write: {e}");
            }
        }
        if let Err(e) = w.finish() {
            panic!("finish: {e}");
        }
        path
    }

    #[test]
    fn icon_from_fabric_mod_json() {
        let path = write_zip(
            "arbuz_icon_fabric.zip",
            &[
                ("fabric.mod.json", br#"{"id":"x","icon":"assets/x.png"}"#),
                ("assets/x.png", PNG_STUB),
            ],
        );
        assert_eq!(archive_details(&path, true).1.as_deref(), Some(PNG_STUB));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mixed_loader_icon_fallback_does_not_change_the_first_manifest_name() {
        let path = write_zip("arbuz_mixed_icon.zip", &[
            ("fabric.mod.json", br#"{"name":"Fabric name","version":"2","icon":"absent.png"}"#),
            ("quilt.mod.json", br#"{"quilt_loader":{"metadata":{"name":"Quilt name","icon":{"64":"q.png"}}}}"#),
            ("q.png", PNG_STUB),
        ]);
        let (meta, icon) = archive_details(&path, true);
        assert_eq!(meta, ("Fabric name".into(), "2".into()));
        assert_eq!(meta, read_meta(&path));
        assert_eq!(icon.as_deref(), Some(PNG_STUB));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn forge_display_name_and_icon_are_read_from_one_manifest() {
        let path = write_zip("arbuz_forge_icon.zip", &[
            ("META-INF/mods.toml", br#"[[mods]]
displayName = "Forge name"
version = "${file.jarVersion}"
logoFile = "forge.png"
"#),
            ("forge.png", PNG_STUB),
        ]);
        let (meta, icon) = archive_details(&path, true);
        assert_eq!(meta, ("Forge name".into(), String::new()));
        assert_eq!(meta, read_meta(&path));
        assert_eq!(icon.as_deref(), Some(PNG_STUB));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn icon_falls_back_to_pack_png() {
        let path = write_zip(
            "arbuz_icon_pack.zip",
            &[("pack.mcmeta", b"{}"), ("pack.png", PNG_STUB)],
        );
        assert_eq!(archive_details(&path, true).1.as_deref(), Some(PNG_STUB));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn icon_absent_in_archive_is_none() {
        let path = write_zip("arbuz_icon_none.zip", &[("readme.txt", b"no icon here")]);
        assert!(archive_details(&path, true).1.is_none());
        let _ = std::fs::remove_file(&path);
    }
}
