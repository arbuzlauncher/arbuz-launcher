//! Установка сборок: `.mrpack` (Modrinth) и CurseForge `.zip` (ТЗ §11).
//!
//! Тип сборки определяется по содержимому архива: есть `modrinth.index.json`
//! — это mrpack, есть `manifest.json` — CurseForge. Профиль создаётся без
//! скачивания Minecraft: игра докачивается при первом нажатии «Играть».

use crate::catalog::curseforge;
use crate::catalog::PACK_ID;
use crate::content::{self, transaction::{ScratchDir, Transaction}};
use crate::error::{err, AppError, Res};
use crate::ftb;
use crate::http::{download_all, Dl, Progress};
use crate::models::{default_java, Instance, Loader};
use crate::paths;
use crate::state::AppState;
use crate::store;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter};
use uuid::Uuid;

const BIOMES: [&str; 5] = ["plains", "taiga", "desert", "nether", "snow"];
const API_MR: &str = "https://api.modrinth.com/v2";

/// Лимиты распаковки сборки: защита от zip-bomb (один файл и суммарно).
const MAX_UNPACK_FILE: u64 = 512 * 1024 * 1024;
const MAX_UNPACK_TOTAL: u64 = 8 * 1024 * 1024 * 1024;
/// Предел размера `modrinth.index.json`/`manifest.json` при чтении из архива.
const MAX_INDEX_JSON: u64 = 32 * 1024 * 1024;

/// Число профилей на диске — для выбора биома по кругу.
async fn count_instances() -> usize {
    let mut n = 0usize;
    if let Ok(mut rd) = tokio::fs::read_dir(paths::instances_dir()).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            if paths::validate_instance_id(&entry.file_name().to_string_lossy()).is_ok() {
                n += 1;
            }
        }
    }
    n
}

/// Стейджинг в том же каталоге: профиль виден только после сборки и публикации.
pub(crate) async fn stage_profile(
    name: &str,
    mc: &str,
    loader: Loader,
    loader_version: Option<String>,
) -> Res<(Instance, ScratchDir)> {
    let count = count_instances().await;
    let id = Uuid::new_v4().simple().to_string();
    let instance = Instance {
        id: id.clone(),
        name: name.to_string(),
        mc_version: mc.to_string(),
        loader,
        loader_version,
        biome: BIOMES[count % BIOMES.len()].to_string(),
        icon: None,
        icon_preset: None,
        wallpaper: None,
        ram_min_mb: 1024,
        ram_max_mb: 4096,
        java_major: default_java(mc),
        java_path: None,
        jvm_args: String::new(),
        width: 1280,
        height: 720,
        fullscreen: false,
        playtime_sec: 0,
        playtime_days: BTreeMap::new(),
        last_played: None,
        scanner_mode: None,
        created: chrono::Utc::now().timestamp(),
        pack: None,
        game_dir: None,
    };
    let work = ScratchDir::new(&paths::instances_dir(), "profile")?;
    let game = work.path().join("minecraft");
    for sub in ["mods", "config", "saves", "resourcepacks", "shaderpacks", "logs"] {
        tokio::fs::create_dir_all(game.join(sub)).await?;
    }
    Ok((instance, work))
}

pub(crate) async fn publish_profile(instance: Instance, work: ScratchDir) -> Res<Instance> {
    store::write_json_atomic(&work.path().join("instance.json"), &instance).await?;
    tokio::fs::rename(work.path(), paths::instance_dir(&instance.id)).await?;
    Ok(instance)
}

// ---------------------------------------------------------------------------
// Zip-хелперы
// ---------------------------------------------------------------------------

/// Читает JSON-файл из архива; `None`, если файла в архиве нет.
/// Размер ограничен, чтобы запись-бомба не съела память.
fn zip_json(path: &Path, name: &str) -> Res<Option<Value>> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f)?;
    let out = match z.by_name(name) {
        Ok(e) => {
            if e.size() > MAX_INDEX_JSON {
                return err("Индекс сборки слишком большой");
            }
            let mut buf = Vec::new();
            e.take(MAX_INDEX_JSON).read_to_end(&mut buf)?;
            Some(serde_json::from_slice(&buf)?)
        }
        Err(zip::result::ZipError::FileNotFound) => None,
        Err(e) => return Err(e.into()),
    };
    Ok(out)
}

/// Распаковывает содержимое папок `prefixes` архива в `dest`.
/// Пути с `..`, префиксом диска или Windows-нормализуемыми компонентами
/// пропускаются; объём распаковки ограничен (защита от zip-bomb).
fn extract_dirs(path: &Path, prefixes: &[&str], dest: &Path) -> Res<()> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f)?;
    let mut total: u64 = 0;
    // Общее, затем клиентское: порядок записей ZIP не определяет приоритет.
    for prefix in prefixes {
        let prefix = format!("{prefix}/");
        for i in 0..z.len() {
            let e = z.by_index(i)?;
            let raw = e.name().replace('\\', "/");
            let Some(rest) = raw.strip_prefix(&prefix) else { continue };
            let Some(rel) = content::safe_rel(rest) else { continue };
            let out = dest.join(rel);
            if e.is_dir() {
                std::fs::create_dir_all(&out)?;
                continue;
            }
            let declared = e.size();
            if declared > MAX_UNPACK_FILE || total.saturating_add(declared) > MAX_UNPACK_TOTAL {
                return err("Содержимое сборки слишком большое");
            }
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut w = std::fs::File::create(&out)?;
            let copied = std::io::copy(&mut e.take(MAX_UNPACK_FILE + 1), &mut w)?;
            total = total.saturating_add(copied);
            if copied != declared || copied > MAX_UNPACK_FILE || total > MAX_UNPACK_TOTAL {
                return err("Размер записи не совпадает с индексом архива");
            }
        }
    }
    Ok(())
}

/// Распаковывает архив целиком, сохраняя структуру (импорт MultiMC/Prism).
fn extract_all(path: &Path, dest: &Path) -> Res<()> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f)?;
    let mut total: u64 = 0;
    for i in 0..z.len() {
        let e = z.by_index(i)?;
        let raw = e.name().replace('\\', "/");
        let Some(rel) = content::safe_rel(&raw) else {
            continue;
        };
        let out = dest.join(rel);
        if e.is_dir() {
            std::fs::create_dir_all(&out)?;
            continue;
        }
        let declared = e.size();
        if declared > MAX_UNPACK_FILE || total.saturating_add(declared) > MAX_UNPACK_TOTAL {
            return err("Содержимое сборки слишком большое");
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut w = std::fs::File::create(&out)?;
        let copied = std::io::copy(&mut e.take(MAX_UNPACK_FILE), &mut w)?;
        total = total.saturating_add(copied);
        if total > MAX_UNPACK_TOTAL {
            return err("Содержимое сборки слишком большое");
        }
    }
    Ok(())
}

/// Загрузчик сборки из `dependencies` mrpack-индекса.
fn loader_from_deps(deps: &Value) -> (Loader, Option<String>) {
    for (key, loader) in [
        ("fabric-loader", Loader::Fabric),
        ("quilt-loader", Loader::Quilt),
        ("forge", Loader::Forge),
        ("neoforge", Loader::Neoforge),
    ] {
        if let Some(v) = deps.get(key).and_then(|x| x.as_str()) {
            if !v.is_empty() {
                return (loader, Some(v.to_string()));
            }
        }
    }
    (Loader::Vanilla, None)
}

/// Forge хранится с MC-префиксом внутри профиля и без него в манифестах.
pub(crate) fn forge_short<'a>(mc: &str, version: &'a str) -> &'a str {
    let prefix = format!("{mc}-");
    let mut short = version.trim();
    while let Some(rest) = short.strip_prefix(&prefix) {
        short = rest;
    }
    short
}

pub(crate) fn forge_version(mc: &str, loader: Loader, v: Option<String>) -> Option<String> {
    match (loader, v) {
        (Loader::Forge, Some(v)) => {
            let short = forge_short(mc, &v);
            (!short.is_empty()).then(|| format!("{mc}-{short}"))
        }
        (_, v) => v.filter(|v| !v.trim().is_empty()),
    }
}

struct ArchiveIndex {
    mrpack: bool,
    data: Value,
}

impl ArchiveIndex {
    async fn read(zip: &Path) -> Res<Option<Self>> {
        let zip = zip.to_path_buf();
        tokio::task::spawn_blocking(move || {
            if let Some(data) = zip_json(&zip, "modrinth.index.json")? {
                return Ok(Some(Self { mrpack: true, data }));
            }
            Ok(zip_json(&zip, "manifest.json")?.map(|data| Self { mrpack: false, data }))
        })
        .await?
    }

    fn runtime(&self) -> Res<(String, Loader, Option<String>)> {
        let path = if self.mrpack { "/dependencies/minecraft" } else { "/minecraft/version" };
        let mc = self.data.pointer(path).and_then(Value::as_str)
            .map(str::trim).filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Msg("В сборке не указана версия Minecraft".into()))?;
        let (loader, lv) = if self.mrpack {
            loader_from_deps(self.data.get("dependencies").unwrap_or(&Value::Null))
        } else {
            let declared = self.data.pointer("/minecraft/modLoaders").and_then(Value::as_array);
            let id = declared.and_then(|items| items.iter()
                .find(|m| m.get("primary").and_then(Value::as_bool) == Some(true))
                .or_else(|| items.first()))
                .and_then(|m| m.get("id").and_then(Value::as_str));
            match id {
                Some(id) => {
                    let Some((name, version)) = id.split_once('-') else {
                        return err("В сборке указан некорректный загрузчик");
                    };
                    let loader = match name {
                        "forge" => Loader::Forge,
                        "fabric" => Loader::Fabric,
                        "quilt" => Loader::Quilt,
                        "neoforge" => Loader::Neoforge,
                        _ => return err(format!("Неизвестный загрузчик сборки: {name}")),
                    };
                    (loader, Some(version.to_string()))
                }
                None => (Loader::Vanilla, None),
            }
        };
        let lv = forge_version(mc, loader, lv);
        Ok((mc.to_string(), loader, lv))
    }

    async fn stage(&self, app: &AppHandle, state: &AppState, zip: &Path, stage: &Path) -> Res<Vec<String>> {
        let (dls, paths) = if self.mrpack {
            index_files(stage, &self.data)?
        } else {
            cf_manifest_files(state, &self.data, stage).await?
        };
        if !dls.is_empty() {
            download_all(app, &state.http, PACK_ID, dls, 0.0, 90.0).await?;
        }
        let prefixes = if self.mrpack {
            vec!["overrides".to_string(), "client-overrides".to_string()]
        } else {
            let prefix = self.data.get("overrides").and_then(Value::as_str)
                .unwrap_or("overrides").replace('\\', "/");
            // Пустой путь здесь означает, что слоя overrides нет.
            let prefix = prefix.trim_end_matches('/');
            if prefix.is_empty() { Vec::new() } else { vec![prefix.to_string()] }
        };
        let zip = zip.to_path_buf();
        let stage = stage.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let refs: Vec<_> = prefixes.iter().map(String::as_str).collect();
            extract_dirs(&zip, &refs, &stage)
        })
        .await??;
        Ok(paths)
    }
}

/// Определяет формат архива и публикует только целиком импортированный профиль.
pub async fn import_pack(app: &AppHandle, state: &AppState, path: &str) -> Res<Instance> {
    let zip = PathBuf::from(path);
    if !zip.is_file() {
        return err("Файл сборки не найден");
    }
    if let Some(index) = ArchiveIndex::read(&zip).await? {
        return install_archive(app, state, &zip, index, None).await;
    }

    let probe = zip.clone();
    if tokio::task::spawn_blocking(move || zip_has(&probe, "mmc-pack.json")).await?? {
        return import_multimc(&zip).await;
    }
    err("Это не сборка Modrinth (.mrpack), CurseForge или MultiMC (.zip)")
}

async fn install_archive(
    app: &AppHandle,
    state: &AppState,
    zip: &Path,
    index: ArchiveIndex,
    mut reference: Option<crate::models::PackRef>,
) -> Res<Instance> {
    let name = index.data.get("name").and_then(Value::as_str)
        .map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Сборка");
    let (mc, loader, version) = index.runtime()?;
    let (mut instance, work) = stage_profile(name, &mc, loader, version).await?;
    let paths = index.stage(app, state, zip, &work.path().join("minecraft")).await?;
    if let Some(reference) = reference.as_mut() {
        reference.files = paths;
    }
    instance.pack = reference;
    let instance = publish_profile(instance, work).await?;
    let _ = app.emit("progress", Progress { id: PACK_ID.into(), pct: 100.0 });
    Ok(instance)
}

/// Есть ли в архиве запись с таким именем.
fn zip_has(path: &Path, name: &str) -> Res<bool> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f)?;
    let found = z.by_name(name).is_ok();
    Ok(found)
}

/// MultiMC / Prism: архив распаковывается во временную папку и читается
/// тем же кодом, что и обычный импорт инстанса из папки.
async fn import_multimc(zip: &Path) -> Res<Instance> {
    let tmp = ScratchDir::new(&paths::tmp_dir(), "mmc")?;
    let zip = zip.to_path_buf();
    let dest = tmp.path().to_path_buf();
    tokio::task::spawn_blocking(move || extract_all(&zip, &dest)).await??;
    crate::prism::import(&tmp.path().to_string_lossy()).await
}

/// Файлы из `modrinth.index.json`: что скачать и какие пути они займут.
fn index_files(game: &Path, index: &Value) -> Res<(Vec<Dl>, Vec<String>)> {
    let files = index.get("files").and_then(Value::as_array)
        .ok_or_else(|| AppError::Msg("В индексе Modrinth нет списка файлов".into()))?;
    let mut dls = Vec::new();
    let mut paths = BTreeSet::new();
    for file in files {
        if file.pointer("/env/client").and_then(Value::as_str) == Some("unsupported") {
            continue;
        }
        let rel = file.get("path").and_then(Value::as_str).and_then(content::safe_rel)
            .ok_or_else(|| AppError::Msg("В индексе Modrinth недопустимый путь файла".into()))?;
        let url = file.pointer("/downloads/0").and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Msg(format!("В индексе Modrinth нет адреса для {}", rel.display())))?;
        let key = content::rel_slash(&rel);
        if !paths.insert(key.clone()) {
            return err(format!("Файл {key} дважды указан в индексе сборки"));
        }
        let sha1 = file.pointer("/hashes/sha1").and_then(Value::as_str)
            .filter(|s| !s.is_empty()).map(str::to_string);
        dls.push(Dl {
            url: url.to_string(),
            path: game.join(rel),
            sha1,
            sha256: None,
            size: file.get("fileSize").and_then(Value::as_u64).unwrap_or(0),
        });
    }
    Ok((dls, paths.into_iter().collect()))
}

fn cf_required_files(manifest: &Value) -> Res<BTreeMap<i64, bool>> {
    let files = manifest.get("files").and_then(Value::as_array)
        .ok_or_else(|| AppError::Msg("В манифесте CurseForge нет списка файлов".into()))?;
    let mut required = BTreeMap::new();
    for file in files {
        let needed = file.get("required").and_then(Value::as_bool).unwrap_or(true);
        match file.get("fileID").and_then(Value::as_i64).filter(|id| *id > 0) {
            Some(id) => {
                let need: &mut bool = required.entry(id).or_default();
                *need |= needed;
            }
            None if needed => return err("Не указан ID обязательного файла CurseForge"),
            None => {}
        }
    }
    Ok(required)
}

/// Собирает точный список до загрузки файлов. Отсутствие обязательного ID
/// в неполном ответе CurseForge не означает успешную установку.
async fn cf_manifest_files(
    state: &AppState,
    manifest: &Value,
    game: &Path,
) -> Res<(Vec<Dl>, Vec<String>)> {
    let required = cf_required_files(manifest)?;
    let ids: Vec<_> = required.keys().copied().collect();
    let (api, key) = curseforge::endpoint(state).await;
    let mut dls = Vec::new();
    let mut paths = BTreeSet::new();
    let mut resolved = BTreeSet::new();
    for chunk in ids.chunks(50) {
        let result: Value = curseforge::post(state, &format!("{api}/mods/files"), &key)
            .json(&serde_json::json!({ "fileIds": chunk }))
            .send().await?.error_for_status()?.json().await?;
        let Some(files) = result.get("data").and_then(Value::as_array) else { continue };
        for file in files {
            let Some(id) = file.get("id").and_then(Value::as_i64).filter(|id| chunk.contains(id)) else { continue };
            let Some(name) = file.get("fileName").and_then(Value::as_str)
                .filter(|s| !s.contains(['/', '\\']) && !content::bad_component(s)) else { continue };
            if !resolved.insert(id) {
                continue;
            }
            let rel = format!("mods/{name}");
            if !paths.insert(rel.clone()) {
                return err(format!("Несколько файлов CurseForge претендуют на {rel}"));
            }
            let url = match file.get("downloadUrl").and_then(Value::as_str) {
                Some(u) if !u.is_empty() && (key.is_some() || curseforge::is_cdn_url(u)) => u.to_string(),
                _ => curseforge::forgecdn_url(id, name),
            };
            let sha1 = file.get("hashes").and_then(Value::as_array)
                .and_then(|items| items.iter().find(|h| h.get("algo").and_then(Value::as_u64) == Some(1)))
                .and_then(|h| h.get("value").and_then(Value::as_str))
                .filter(|s| !s.is_empty()).map(str::to_string);
            dls.push(Dl {
                url,
                path: content::safe_join(game, &rel)?,
                sha1,
                sha256: None,
                size: file.get("fileLength").and_then(Value::as_u64).unwrap_or(0),
            });
        }
    }
    validate_cf_files(&required, &resolved)?;
    Ok((dls, paths.into_iter().collect()))
}

fn validate_cf_files(required: &BTreeMap<i64, bool>, resolved: &BTreeSet<i64>) -> Res<()> {
    let missing: Vec<_> = required.iter().filter(|(id, needed)| **needed && !resolved.contains(id))
        .map(|(id, _)| id.to_string()).collect();
    if missing.is_empty() { Ok(()) } else {
        err(format!("CurseForge не отдал обязательные файлы: {}", missing.join(", ")))
    }
}

/// Версия сборки, доступная к установке (ТЗ §11).
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PackVersion {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: String,
    /// ISO-8601.
    pub date: String,
}

/// Список версий проекта в каталоге.
pub async fn list_versions(state: &AppState, source: &str, project_id: &str) -> Res<Vec<PackVersion>> {
    match source {
        "modrinth" => modrinth_versions(state, project_id).await,
        "curseforge" => curseforge_versions(state, project_id).await,
        "ftb" => ftb_versions(state, project_id).await,
        _ => err("Неизвестный источник"),
    }
}

async fn ftb_versions(state: &AppState, project_id: &str) -> Res<Vec<PackVersion>> {
    let list = ftb::versions(state, project_id).await?;
    Ok(list
        .into_iter()
        .map(|v| PackVersion {
            id: v.id,
            name: v.name,
            mc_version: v.mc_version,
            loader: v.loader.label().to_string(),
            date: v.date,
        })
        .collect())
}

/// Есть ли в версии файл `.mrpack`.
fn has_mrpack(v: &Value) -> bool {
    v.get("files")
        .and_then(|x| x.as_array())
        .map(|fs| {
            fs.iter().any(|f| {
                f.get("filename")
                    .and_then(|x| x.as_str())
                    .map(|n| n.ends_with(".mrpack"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// Версии Modrinth, у которых есть `.mrpack`.
async fn modrinth_versions(state: &AppState, project_id: &str) -> Res<Vec<PackVersion>> {
    let v: Value = state
        .http
        .get(format!("{API_MR}/project/{project_id}/version"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let mut out = Vec::new();
    if let Some(arr) = v.as_array() {
        for ver in arr {
            if !has_mrpack(ver) {
                continue;
            }
            let first = |key: &str| {
                ver.get(key)
                    .and_then(|x| x.as_array())
                    .and_then(|a| a.first())
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            out.push(PackVersion {
                id: ver.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                name: ver.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                mc_version: first("game_versions"),
                loader: first("loaders"),
                date: ver
                    .get("date_published")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    Ok(out)
}

/// Версии CurseForge.
async fn curseforge_versions(state: &AppState, project_id: &str) -> Res<Vec<PackVersion>> {
    let (api, key) = curseforge::endpoint(state).await;
    let v: Value = curseforge::get(state, &format!("{api}/mods/{project_id}/files?pageSize=50"), &key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let mut out = Vec::new();
    if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
        for f in arr {
            // `gameVersions` — смесь версий игры и названий загрузчиков.
            let gv = f.get("gameVersions").and_then(|x| x.as_array());
            let names: Vec<&str> = gv
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            let mc = names
                .iter()
                .find(|s| s.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))
                .copied()
                .unwrap_or("");
            let loader = names
                .iter()
                .find(|s| matches!(**s, "Forge" | "Fabric" | "Quilt" | "NeoForge"))
                .copied()
                .unwrap_or("");
            out.push(PackVersion {
                id: f.get("id").and_then(|x| x.as_i64()).map(|x| x.to_string()).unwrap_or_default(),
                name: f.get("displayName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                mc_version: mc.to_string(),
                loader: loader.to_string(),
                date: f.get("fileDate").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Установка сборки из каталога
// ---------------------------------------------------------------------------

/// Файл сборки, выбранный в каталоге.
struct PackFile {
    url: String,
    sha1: Option<String>,
    size: u64,
    filename: String,
    version_id: String,
    version_name: String,
}

/// Файл `.mrpack` выбранной версии (или последней, если версия не задана).
async fn modrinth_pack(
    state: &AppState,
    project_id: &str,
    version_id: Option<&str>,
) -> Res<PackFile> {
    let v: Value = state
        .http
        .get(format!("{API_MR}/project/{project_id}/version"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let empty = Vec::new();
    let arr = v.as_array().unwrap_or(&empty);
    for ver in arr {
        if let Some(want) = version_id {
            if ver.get("id").and_then(|x| x.as_str()) != Some(want) {
                continue;
            }
        }
        let Some(files) = ver.get("files").and_then(|x| x.as_array()) else {
            continue;
        };
        for f in files {
            let fname = f.get("filename").and_then(|x| x.as_str()).unwrap_or("");
            if !fname.ends_with(".mrpack") {
                continue;
            }
            let url = f.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if url.is_empty() {
                continue;
            }
            let sha1 = f
                .pointer("/hashes/sha1")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let size = f.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
            let vid = ver.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let vname = ver
                .get("version_number")
                .and_then(|x| x.as_str())
                .unwrap_or(&vid)
                .to_string();
            return Ok(PackFile {
                url,
                sha1,
                size,
                filename: fname.to_string(),
                version_id: vid,
                version_name: vname,
            });
        }
    }
    err("У выбранной версии нет файла .mrpack")
}

/// Файл сборки CurseForge: конкретная версия или последняя.
async fn curseforge_pack(
    state: &AppState,
    project_id: &str,
    version_id: Option<&str>,
) -> Res<PackFile> {
    let (api, key) = curseforge::endpoint(state).await;
    let url = match version_id {
        Some(id) => format!("{api}/mods/{project_id}/files/{id}"),
        None => format!("{api}/mods/{project_id}/files?pageSize=1"),
    };
    let v: Value = curseforge::get(state, &url, &key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let f = match version_id {
        Some(_) => v.get("data").cloned().unwrap_or(Value::Null),
        None => v
            .get("data")
            .and_then(|x| x.as_array())
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(Value::Null),
    };
    if f.is_null() {
        return err("У проекта нет файлов");
    }

    let fid = f.get("id").and_then(|x| x.as_i64()).unwrap_or(0);
    let fname = f.get("fileName").and_then(|x| x.as_str()).unwrap_or("").to_string();
    if fname.is_empty() {
        return err("У файла нет имени");
    }
    let url = match f.get("downloadUrl").and_then(|x| x.as_str()) {
        Some(u) if !u.is_empty() && (key.is_some() || curseforge::is_cdn_url(u)) => u.to_string(),
        _ => curseforge::forgecdn_url(fid, &fname),
    };
    let sha1 = f
        .get("hashes")
        .and_then(|x| x.as_array())
        .and_then(|a| a.iter().find(|h| h.get("algo").and_then(|x| x.as_u64()) == Some(1)))
        .and_then(|h| h.get("value").and_then(|x| x.as_str()))
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let size = f.get("fileLength").and_then(|x| x.as_u64()).unwrap_or(0);
    let vname = f
        .get("displayName")
        .and_then(|x| x.as_str())
        .unwrap_or(&fname)
        .to_string();
    Ok(PackFile {
        url,
        sha1,
        size,
        filename: fname,
        version_id: fid.to_string(),
        version_name: vname,
    })
}

/// Скачивает файл сборки во временную папку.
async fn save_pack_file(app: &AppHandle, state: &AppState, f: &PackFile) -> Res<(PathBuf, ScratchDir)> {
    let work = ScratchDir::new(&paths::tmp_dir(), "download")?;
    // Имя файла приходит из ответа каталога — берём только basename.
    let fname = Path::new(&f.filename)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if fname.is_empty() || content::bad_component(fname) {
        return err("Недопустимое имя файла сборки");
    }
    let file = work.path().join(fname);
    download_all(
        app,
        &state.http,
        PACK_ID,
        vec![Dl {
            url: f.url.clone(),
            path: file.clone(),
            sha1: f.sha1.clone(),
            sha256: None,
            size: f.size,
        }],
        0.0,
        100.0,
    )
    .await?;
    Ok((file, work))
}

/// Скачивает выбранную (или последнюю) версию сборки и импортирует её.
pub async fn install_modpack(
    app: &AppHandle,
    state: &AppState,
    source: &str,
    project_id: &str,
    version_id: Option<String>,
) -> Res<Instance> {
    if source == "ftb" {
        return install_ftb(app, state, project_id, version_id).await;
    }

    let f = match source {
        "modrinth" => modrinth_pack(state, project_id, version_id.as_deref()).await?,
        "curseforge" => curseforge_pack(state, project_id, version_id.as_deref()).await?,
        _ => return err("Неизвестный источник"),
    };

    let (file, _work) = save_pack_file(app, state, &f).await?;
    let index = ArchiveIndex::read(&file).await?
        .ok_or_else(|| AppError::Msg("В архиве отсутствует манифест сборки".into()))?;
    let reference = crate::models::PackRef {
        source: source.to_string(),
        project_id: project_id.to_string(),
        version_id: f.version_id,
        version_name: f.version_name,
        files: Vec::new(),
    };
    install_archive(app, state, &file, index, Some(reference)).await
}

/// Установка сборки FTB: API отдаёт не архив, а список файлов версии.
async fn install_ftb(
    app: &AppHandle,
    state: &AppState,
    project_id: &str,
    version_id: Option<String>,
) -> Res<Instance> {
    let list = ftb::versions(state, project_id).await?;
    let version = match version_id.as_deref() {
        Some(id) => match list.iter().find(|v| v.id == id) {
            Some(v) => v.clone(),
            None => return err("Версия сборки FTB не найдена"),
        },
        None => match list.first() {
            Some(v) => v.clone(),
            None => return err("У сборки FTB нет доступных версий"),
        },
    };

    let pack = ftb::pack_json(state, project_id).await?;
    let pack_name = pack
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim();
    let profile_name = if pack_name.is_empty() {
        version.name.as_str()
    } else {
        pack_name
    };
    let (mut inst, work) = stage_profile(
        profile_name,
        &version.mc_version,
        version.loader,
        forge_version(&version.mc_version, version.loader, version.loader_version.clone()),
    )
    .await?;
    let detail = ftb::version_json(state, project_id, &version.id).await?;
    let game = work.path().join("minecraft");
    let (dls, files) = ftb_downloads(&detail, &game)?;
    if !dls.is_empty() {
        download_all(app, &state.http, PACK_ID, dls, 0.0, 90.0).await?;
    }

    if let Some(java) = version.java_major {
        inst.java_major = java;
    }
    inst.pack = Some(crate::models::PackRef {
        source: "ftb".into(),
        project_id: project_id.to_string(),
        version_id: version.id,
        version_name: version.name,
        files,
    });
    let inst = publish_profile(inst, work).await?;
    let _ = app.emit(
        "progress",
        Progress {
            id: PACK_ID.into(),
            pct: 100.0,
        },
    );
    Ok(inst)
}

/// Список файлов версии FTB. Серверные и необязательные файлы пропускаем:
/// клиентская сборка ставится без них, как это делает FTB App.
fn ftb_downloads(detail: &Value, game: &Path) -> Res<(Vec<Dl>, Vec<String>)> {
    let mut dls = Vec::new();
    let mut files = Vec::new();
    let Some(list) = detail.get("files").and_then(|x| x.as_array()) else {
        return Ok((dls, files));
    };

    for f in list {
        if f.get("serveronly").and_then(|x| x.as_bool()).unwrap_or(false) {
            continue;
        }
        if f.get("optional").and_then(|x| x.as_bool()).unwrap_or(false) {
            continue;
        }
        let size = f.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
        // Пустые файлы в FTB — обычно служебные `.gitkeep`; качать их незачем.
        if size == 0 {
            continue;
        }
        let dir = f
            .get("path")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .trim_start_matches("./")
            .trim_start_matches('/')
            .trim_end_matches('/');
        let name = f
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .trim_start_matches('/');
        let rel = if name.is_empty() {
            dir.to_string()
        } else if dir.is_empty() {
            name.to_string()
        } else if dir.ends_with(&format!("/{name}")) || dir == name {
            dir.to_string()
        } else {
            format!("{dir}/{name}")
        };
        if rel.is_empty() {
            continue;
        }
        let Ok(dest) = content::safe_join(game, &rel) else {
            continue;
        };
        let url = f.get("url").and_then(|x| x.as_str()).unwrap_or("");
        if url.is_empty() {
            continue;
        }
        let sha1 = f
            .get("sha1")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                f.pointer("/hashes/sha1")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let clean = dest
            .strip_prefix(game)
            .unwrap_or(Path::new(&rel))
            .to_string_lossy()
            .replace('\\', "/");
        files.push(clean);
        dls.push(Dl {
            url: url.to_string(),
            path: dest,
            sha1,
            sha256: None,
            size,
        });
    }
    Ok((dls, files))
}

/// Доступное обновление сборки.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PackUpdate {
    pub version_id: String,
    pub version_name: String,
    pub changelog: String,
    pub date: String,
}

fn loader_tag(l: Loader) -> &'static str {
    match l {
        Loader::Vanilla => "vanilla",
        Loader::Fabric => "fabric",
        Loader::Forge => "forge",
        Loader::Neoforge => "neoforge",
        Loader::Quilt => "quilt",
    }
}

/// Название загрузчика так, как его пишет CurseForge в `gameVersions`.
fn cf_loader_name(l: Loader) -> &'static str {
    match l {
        Loader::Vanilla => "",
        Loader::Fabric => "Fabric",
        Loader::Forge => "Forge",
        Loader::Neoforge => "NeoForge",
        Loader::Quilt => "Quilt",
    }
}

/// Список изменений версии CurseForge (HTML → простой текст).
async fn curseforge_changelog(state: &AppState, project_id: &str, file_id: &str) -> String {
    let (api, key) = curseforge::endpoint(state).await;
    let url = format!("{api}/mods/{project_id}/files/{file_id}/changelog");
    let Ok(resp) = curseforge::get(state, &url, &key).send().await else {
        return String::new();
    };
    let Ok(v) = resp.json::<Value>().await else {
        return String::new();
    };
    let raw = v.get("data").and_then(|x| x.as_str()).unwrap_or("");
    html_text(raw)
}

/// Грубо превращает HTML из changelog в текст, понятный Markdown-рендереру.
fn html_text(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut tag = false;
    let mut buf = String::new();
    for ch in src.chars() {
        match ch {
            '<' => tag = true,
            '>' => {
                tag = false;
                let t = buf.trim().to_ascii_lowercase();
                if t.starts_with("br")
                    || t.starts_with("/p")
                    || t.starts_with("/li")
                    || t.starts_with("/h")
                    || t.starts_with("/div")
                {
                    out.push('\n');
                } else if t.starts_with("li") {
                    out.push_str("- ");
                }
                buf.clear();
            }
            _ if tag => buf.push(ch),
            _ => out.push(ch),
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    let mut text = String::new();
    let mut blank = 0;
    for line in decoded.lines() {
        let l = line.trim_end();
        if l.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        text.push_str(l);
        text.push('\n');
    }
    text.trim().to_string()
}

/// Есть ли для профиля более новая версия сборки (та же игра и загрузчик).
pub async fn check_pack(state: &AppState, id: &str) -> Res<Option<PackUpdate>> {
    let inst = store::read_instance(id).await?;
    let Some(pack) = inst.pack.clone() else {
        return Ok(None);
    };
    if pack.project_id.is_empty() {
        return Ok(None);
    }
    if pack.source == "ftb" {
        let list = ftb::versions(state, &pack.project_id).await?;
        let found = list.into_iter().find(|v| {
            v.mc_version == inst.mc_version && v.loader == inst.loader
        });
        let Some(v) = found else {
            return Ok(None);
        };
        if v.id == pack.version_id {
            return Ok(None);
        }
        let version_name = if v.name.trim().is_empty() {
            format!("#{}", v.id)
        } else {
            v.name
        };
        let changelog = ftb::changelog(state, &pack.project_id, &v.id).await;
        return Ok(Some(PackUpdate {
            version_id: v.id,
            version_name,
            changelog,
            date: v.date,
        }));
    }
    if pack.source == "curseforge" {
        let list = curseforge_versions(state, &pack.project_id).await?;
        let want = cf_loader_name(inst.loader);
        let found = list.into_iter().find(|v| {
            !v.id.is_empty()
                && v.mc_version == inst.mc_version
                && (want.is_empty() || v.loader == want)
        });
        let Some(v) = found else {
            return Ok(None);
        };
        if v.id == pack.version_id {
            return Ok(None);
        }
        let changelog = curseforge_changelog(state, &pack.project_id, &v.id).await;
        let version_name = if v.name.trim().is_empty() {
            format!("#{}", v.id)
        } else {
            v.name
        };
        return Ok(Some(PackUpdate {
            version_id: v.id,
            version_name,
            changelog,
            date: v.date,
        }));
    }
    if pack.source != "modrinth" {
        return Ok(None);
    }
    let v: Value = state
        .http
        .get(format!("{API_MR}/project/{}/version", pack.project_id))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let empty = Vec::new();
    let arr = v.as_array().unwrap_or(&empty);
    let loader = loader_tag(inst.loader);
    for ver in arr {
        let vid = ver.get("id").and_then(|x| x.as_str()).unwrap_or("");
        if vid.is_empty() || !has_mrpack(ver) {
            continue;
        }
        let games = ver
            .get("game_versions")
            .and_then(|x| x.as_array())
            .unwrap_or(&empty);
        let loaders = ver.get("loaders").and_then(|x| x.as_array()).unwrap_or(&empty);
        let ok_game = games
            .iter()
            .any(|g| g.as_str() == Some(inst.mc_version.as_str()));
        let ok_loader = loaders.iter().any(|l| l.as_str() == Some(loader));
        if !ok_game || !ok_loader {
            continue;
        }
        if vid == pack.version_id {
            return Ok(None);
        }
        return Ok(Some(PackUpdate {
            version_id: vid.to_string(),
            version_name: ver
                .get("version_number")
                .and_then(|x| x.as_str())
                .unwrap_or(vid)
                .to_string(),
            changelog: ver
                .get("changelog")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            date: ver
                .get("date_published")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        }));
    }
    Ok(None)
}

/// Ставит новую версию сборки поверх профиля: докачивает изменённые файлы,
/// распаковывает overrides и убирает то, чего в новой версии больше нет.
pub async fn apply_update(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    version_id: &str,
) -> Res<Instance> {
    let operation = state.lock_profile_operation(id).await;
    if state.running.lock().await.contains_key(id) {
        return err("Завершите игру перед обновлением сборки");
    }
    let mut inst = store::read_instance(id).await?;
    let Some(pack) = inst.pack.clone() else {
        return err("Профиль создан не из сборки — обновлять нечего");
    };
    if pack.project_id.is_empty() {
        return err("У сборки не записан проект каталога — обновите её вручную");
    }

    let game = paths::instance_minecraft_dir(id);
    let tx = Transaction::new(&game)?;
    let (files, mc, loader, loader_version, java, version_id, version_name) =
        if pack.source == "ftb" {
            let list = ftb::versions(state, &pack.project_id).await?;
            let Some(version) = list.into_iter().find(|v| v.id == version_id) else {
                return err("Версия сборки FTB не найдена");
            };
            let detail = ftb::version_json(state, &pack.project_id, version_id).await?;
            let (dls, files) = ftb_downloads(&detail, tx.stage())?;
            if !dls.is_empty() {
                download_all(app, &state.http, PACK_ID, dls, 0.0, 90.0).await?;
            }
            let lv = forge_version(&version.mc_version, version.loader, version.loader_version);
            (files, version.mc_version, version.loader, lv, version.java_major, version.id, version.name)
        } else {
            let f = match pack.source.as_str() {
                "modrinth" => modrinth_pack(state, &pack.project_id, Some(version_id)).await?,
                "curseforge" => curseforge_pack(state, &pack.project_id, Some(version_id)).await?,
                _ => return err("Неизвестный источник сборки"),
            };
            let (zip, _download) = save_pack_file(app, state, &f).await?;
            let index = ArchiveIndex::read(&zip).await?
                .ok_or_else(|| AppError::Msg("Манифест новой версии сборки не найден".into()))?;
            let (mc, loader, lv) = index.runtime()?;
            let files = index.stage(app, state, &zip, tx.stage()).await?;
            (files, mc, loader, lv, None, f.version_id, f.version_name)
        };

    let mut removed = BTreeSet::new();
    let incoming: BTreeSet<_> = files.iter().cloned().collect();
    for key in &pack.files {
        let key = content::rel_slash(&content::safe_rel(key)
            .ok_or_else(|| AppError::Msg("Недопустимый путь в установленной сборке".into()))?);
        if !incoming.contains(&key) {
            removed.insert(key.clone());
            removed.insert(format!("{key}.disabled"));
        }
    }
    // Preserve a user's disabled choice when the archive retains the same entry.
    for key in &files {
        let disabled = format!("{key}.disabled");
        let live = content::safe_join(&game, &disabled)?;
        if live.is_file() && !content::safe_join(&game, key)?.is_file() {
            let source = content::safe_join(tx.stage(), key)?;
            tokio::fs::rename(source, content::safe_join(tx.stage(), &disabled)?).await?;
        }
    }

    if let Some(java) = java {
        inst.java_major = java;
    } else if inst.mc_version != mc && inst.java_path.is_none() {
        inst.java_major = default_java(&mc);
    }
    inst.mc_version = mc;
    inst.loader = loader;
    inst.loader_version = loader_version;
    inst.pack = Some(crate::models::PackRef {
        source: pack.source,
        project_id: pack.project_id,
        version_id,
        version_name,
        files,
    });
    let meta = paths::instance_json(id);
    let instance = tokio::task::spawn_blocking(move || {
        let _operation = operation;
        tx.commit(removed, &meta, &inst)?;
        Ok::<_, AppError>(inst)
    }).await??;
    let _ = app.emit("progress", Progress { id: PACK_ID.into(), pct: 100.0 });
    Ok(instance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_html_becomes_text() {
        let s = html_text(
            "<p>Fixed <b>bugs</b></p><ul><li>One</li><li>Two</li></ul><br>Thanks &amp; enjoy",
        );
        assert!(s.contains("Fixed bugs"));
        assert!(s.contains("- One"));
        assert!(s.contains("Thanks & enjoy"));
        assert!(!s.contains('<'));
    }

    #[test]
    fn zip_rel_rejects_escape() {
        assert!(content::safe_rel("../evil.jar").is_none());
        assert!(content::safe_rel("mods/../../evil.jar").is_none());
        assert!(content::safe_rel("C:/Windows/x.dll").is_none());
        assert!(content::safe_rel("a.jar:stream").is_none());
        assert!(content::safe_rel("").is_none());
        assert!(content::safe_rel("./").is_none());
        // Windows схлопывает завершающие пробелы и точки: ".. " == "..".
        assert!(content::safe_rel(".. /evil.jar").is_none());
        assert!(content::safe_rel("mods/.. /evil.jar").is_none());
    }

    #[test]
    fn zip_rel_keeps_normal_path() {
        assert_eq!(
            content::safe_rel("mods/sodium.jar"),
            Some(PathBuf::from("mods").join("sodium.jar"))
        );
        assert_eq!(
            content::safe_rel("./config/a.toml"),
            Some(PathBuf::from("config").join("a.toml"))
        );
    }

    #[test]
    fn loader_deps_mapping() {
        let deps = serde_json::json!({ "minecraft": "1.20.1", "fabric-loader": "0.15.0" });
        let (loader, v) = loader_from_deps(&deps);
        assert_eq!(loader, Loader::Fabric);
        assert_eq!(v.as_deref(), Some("0.15.0"));
        assert_eq!(forge_version("1.20.1", Loader::Fabric, v), Some("0.15.0".into()));
    }

    #[test]
    fn ftb_files_join_dir_and_name() {
        let v = serde_json::json!({
            "files": [
                { "path": "./config", "name": "a.toml", "size": 10, "url": "https://x/a", "sha1": "abc" },
                { "path": "./config", "name": ".gitkeep", "size": 0, "url": "https://x/0" },
                { "path": "./mods", "name": "b.jar", "size": 20, "url": "https://x/b", "serveronly": true },
                { "path": "./mods", "name": "c.jar", "size": 30, "url": "https://x/c", "sha1": "def" }
            ]
        });
        let (dls, files) = ftb_downloads(&v, Path::new("game")).unwrap();
        assert_eq!(files, vec!["config/a.toml".to_string(), "mods/c.jar".to_string()]);
        assert_eq!(dls.len(), 2);
        assert_eq!(dls[0].path, Path::new("game/config/a.toml"));
    }

    #[test]
    fn curseforge_bulk_requires_reference_set() {
        let manifest = serde_json::json!({"files":[
            {"fileID":11,"required":true},
            {"fileID":12,"required":false},
            {"fileID":13}
        ]});
        let files = cf_required_files(&manifest).unwrap();
        assert!(validate_cf_files(&files, &BTreeSet::from([11, 12])).unwrap_err().to_string().contains("13"));
        assert!(validate_cf_files(&files, &BTreeSet::from([11, 13])).is_ok());
    }

    #[test]
    fn client_override_wins_even_if_first_in_zip() {
        use std::io::Write;
        let temp = ScratchDir::new(&std::env::temp_dir(), "override-test").unwrap();
        let zip = temp.path().join("test.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        for (path, contents) in [
            ("client-overrides/config/sample.txt", b"client".as_slice()),
            ("overrides/config/sample.txt", b"global".as_slice()),
            ("custom/config/other.txt", b"custom".as_slice()),
        ] {
            writer.start_file(path, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap();
        let profile = temp.path().join("game");
        extract_dirs(&zip, &["overrides", "client-overrides"], &profile).unwrap();
        assert_eq!(std::fs::read(profile.join("config/sample.txt")).unwrap(), b"client");
        extract_dirs(&zip, &["custom"], &profile).unwrap();
        assert_eq!(std::fs::read(profile.join("config/other.txt")).unwrap(), b"custom");
    }

    #[test]
    fn forge_pack_export_id_is_short_and_normalization_is_idempotent() {
        assert_eq!(forge_short("1.20.1", "1.20.1-47.2.0"), "47.2.0");
        assert_eq!(forge_version("1.20.1", Loader::Forge, Some("1.20.1-1.20.1-47.2.0".into())),
            Some("1.20.1-47.2.0".into()));
        let index = ArchiveIndex { mrpack: false, data: serde_json::json!({
            "minecraft":{"version":"1.20.1","modLoaders":[{"id":"forge-47.2.0","primary":true}]}
        })};
        assert_eq!(index.runtime().unwrap(), ("1.20.1".into(), Loader::Forge, Some("1.20.1-47.2.0".into())));
    }

    #[test]
    fn forge_loader_version_gets_mc_prefix() {
        let deps = serde_json::json!({ "minecraft": "1.20.1", "forge": "47.2.0" });
        let (loader, v) = loader_from_deps(&deps);
        assert_eq!(loader, Loader::Forge);
        assert_eq!(forge_version("1.20.1", loader, v).as_deref(), Some("1.20.1-47.2.0"));
    }
}
