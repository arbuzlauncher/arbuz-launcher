//! Установка сборок: `.mrpack` (Modrinth) и CurseForge `.zip` (ТЗ §11).
//!
//! Тип сборки определяется по содержимому архива: есть `modrinth.index.json`
//! — это mrpack, есть `manifest.json` — CurseForge. Профиль создаётся без
//! скачивания Minecraft: игра докачивается при первом нажатии «Играть».

use crate::catalog::curseforge;
use crate::catalog::PACK_ID;
use crate::content::file_sha1;
use crate::content::{self, transaction::{ObservedFiles, ScratchDir, Transaction}};
use crate::error::{err, AppError, Res};
use crate::ftb;
use crate::http::{download_all, Dl, Progress};
use crate::models::{default_java, Instance, Loader};
use crate::paths;
use crate::state::AppState;
use crate::store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use crate::content::transaction::checked_destination;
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
        game_dir_binding: None,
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
pub(crate) fn extract_dirs(path: &Path, prefixes: &[&str], dest: &Path) -> Res<()> {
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
        let (dls, paths, mirrors) = if self.mrpack {
            index_files(stage, &self.data)?
        } else {
            let (downloads, paths) = cf_manifest_files(state, &self.data, stage).await?;
            (downloads, paths, BTreeMap::new())
        };
        if !dls.is_empty() {
            crate::http::download_all_with_mirrors(app, &state.http, PACK_ID, dls, &mirrors, 0.0, 90.0).await?;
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
        reference.hashes = staged_hashes(&work.path().join("minecraft"))?;
    }
    if !index.mrpack {
        restore_archived_sidecar(zip, work.path()).await?;
    }
    instance.pack = reference;
    let instance = publish_profile(instance, work).await?;
    let _ = app.emit("progress", Progress { id: PACK_ID.into(), pct: 100.0 });
    Ok(instance)
}

async fn restore_archived_sidecar(zip: &Path, stage: &Path) -> Res<()> {
    let zip = zip.to_owned();
    let bytes = tokio::task::spawn_blocking(move || -> Res<Option<Vec<u8>>> {
        let mut archive = zip::ZipArchive::new(std::fs::File::open(zip)?)?;
        let file = match archive.by_name("pack.json") {
            Ok(f) => f, Err(zip::result::ZipError::FileNotFound) => return Ok(None), Err(e) => return Err(e.into())
        };
        if file.size() > crate::studio::MAX_SIDECAR { return Ok(None); }
        let mut bytes = Vec::new();
        file.take(crate::studio::MAX_SIDECAR + 1).read_to_end(&mut bytes)?;
        Ok(((bytes.len() as u64) <= crate::studio::MAX_SIDECAR).then_some(bytes))
    }).await??;
    if let Some(bytes) = bytes { crate::studio::import_sidecar(stage, &bytes).await?; }
    Ok(())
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
type DownloadMirrors = BTreeMap<PathBuf,Vec<String>>;
fn index_files(game: &Path, index: &Value) -> Res<(Vec<Dl>, Vec<String>, DownloadMirrors)> {
    let mut mirrors = BTreeMap::new();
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
        let mut urls = file.get("downloads").and_then(Value::as_array).into_iter().flatten()
            .filter_map(Value::as_str).filter(|url| crate::http::validate_url(url).is_ok());
        let url = urls.next().ok_or_else(|| AppError::Msg(format!("В индексе Modrinth нет допустимого адреса для {}",rel.display())))?;
        mirrors.insert(game.join(&rel), urls.filter(|other| *other != url).map(str::to_owned).collect());
        let key = content::rel_slash(&rel);
        if !paths.insert(key.clone()) {
            return err(format!("Файл {key} дважды указан в индексе сборки"));
        }
        let sha1 = file.pointer("/hashes/sha1").and_then(Value::as_str)
            .filter(|s| !s.is_empty()).map(str::to_string);
        if sha1.as_deref().is_none_or(|h|h.len()!=40 || !h.bytes().all(|b|b.is_ascii_hexdigit())) {
            return err(format!("Не указана корректная SHA-1 для {key}"));
        }
        dls.push(Dl {
            url: url.to_string(),
            path: game.join(rel),
            sha1,
            sha256: None,
            size: file.get("fileSize").and_then(Value::as_u64).unwrap_or(0),
        });
    }
    Ok((dls, paths.into_iter().collect(), mirrors))
}

#[derive(Clone, Copy)]
struct CfRef { project_id: i64, required: bool }

fn cf_required_files(manifest: &Value) -> Res<BTreeMap<i64, CfRef>> {
    let files = manifest.get("files").and_then(Value::as_array)
        .ok_or_else(|| AppError::Msg("В манифесте CurseForge нет списка файлов".into()))?;
    let mut result = BTreeMap::<i64, CfRef>::new();
    for file in files {
        let needed = file.get("required").and_then(Value::as_bool).unwrap_or(true);
        let id = |k: &str| file[k].as_i64().filter(|n| *n > 0);
        let (Some(fid), Some(pid)) = (id("fileID"), id("projectID")) else {
            if needed { return err("Не указана пара projectID/fileID обязательного файла CurseForge"); }
            continue;
        };
        let entry = result.entry(fid).or_insert(CfRef { project_id: pid, required: false });
        if entry.project_id != pid { return err(format!("Файл CurseForge {fid} указан для разных проектов")); }
        entry.required |= needed;
    }
    Ok(result)
}

/// Собирает точный список до загрузки файлов. Отсутствие обязательного ID
/// в неполном ответе CurseForge не означает успешную установку.
async fn cf_manifest_files(
    state: &AppState,
    manifest: &Value,
    game: &Path,
) -> Res<(Vec<Dl>, Vec<String>)> {
    let (api, key) = curseforge::endpoint(state).await;
    cf_manifest_files_at(state, manifest, game, &api, &key).await
}

async fn cf_manifest_files_at(
    state: &AppState, manifest: &Value, game: &Path, api: &str, key: &Option<String>,
) -> Res<(Vec<Dl>, Vec<String>)> {
    let required = cf_required_files(manifest)?;
    let ids: Vec<_> = required.keys().copied().collect();
    let mut dls = Vec::new();
    let mut paths = BTreeSet::new();
    let mut resolved = BTreeSet::new();
    for chunk in ids.chunks(50) {
        let result: Value = curseforge::post(state, &format!("{api}/mods/files"), key)
            .json(&serde_json::json!({ "fileIds": chunk }))
            .send().await?.error_for_status()?.json().await?;
        let Some(files) = result.get("data").and_then(Value::as_array) else { continue };
        // Validate the manifest's project/file pair before using a provider item
        // for classification, filenames, downloads or ownership.
        let mut matched = Vec::new();
        for file in files {
            let Some(id) = file["id"].as_i64().filter(|id| chunk.contains(id)) else { continue; };
            let wanted = &required[&id];
            if file["modId"].as_i64() != Some(wanted.project_id) {
                if wanted.required {
                    return err(format!("Файл CurseForge {id} не соответствует проекту {} в манифесте", wanted.project_id));
                }
                continue;
            }
            matched.push(file);
        }
        let mod_ids: BTreeSet<_> = matched.iter().filter_map(|f| f["modId"].as_i64()).collect();
        let mut classes = BTreeMap::new();
        if !mod_ids.is_empty() {
            let detail:Value=curseforge::post(state,&format!("{api}/mods"),key)
                .json(&serde_json::json!({"modIds":mod_ids})).send().await?.error_for_status()?.json().await?;
            for project in detail["data"].as_array().into_iter().flatten() {
                if let (Some(pid),Some(class))=(project["id"].as_i64(),project["classId"].as_u64()) { classes.insert(pid,class); }
            }
        }
        for file in matched {
            let Some(id) = file.get("id").and_then(Value::as_i64).filter(|id| chunk.contains(id)) else { continue };
            let Some(name) = file.get("fileName").and_then(Value::as_str)
                .filter(|s| !s.contains(['/', '\\']) && !content::bad_component(s)) else { continue };
            if !resolved.insert(id) {
                continue;
            }
            let Some(folder) = file["modId"].as_i64().and_then(|id|classes.get(&id)).and_then(|id|cf_folder(*id)) else {
                if required[&id].required {return err(format!("Не определена папка для обязательного файла CurseForge {id}")); }
                continue;
            };
            let rel = format!("{folder}/{name}");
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

fn cf_folder(class:u64)->Option<&'static str>{
    match class {6=>Some("mods"),12=>Some("resourcepacks"),6552=>Some("shaderpacks"),_=>None}
}

fn validate_cf_files(required: &BTreeMap<i64, CfRef>, resolved: &BTreeSet<i64>) -> Res<()> {
    let missing: Vec<_> = required.iter().filter(|(id, r)| r.required && !resolved.contains(id))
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
    // Display retains a legacy primary tag. Compatibility uses all targets.
    pub mc_versions: Vec<String>,
    pub loaders: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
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
    let mut list = ftb::versions(state, project_id).await?;
    // The chooser defaults to the first row. Keep stable first, without
    // removing previews from the same explicit version picker.
    list.sort_by_key(|v| !v.stable());
    Ok(list
        .into_iter()
        .map(|v| PackVersion {
            id: v.id,
            name: v.name,
            mc_versions: vec![v.mc_version.clone()],
            loaders: vec![v.loader.label().to_string()],
            mc_version: v.mc_version,
            loader: v.loader.label().to_string(),
            date: v.date,
            channel: Some(v.kind),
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
                mc_versions: crate::catalog::str_arr(ver, "game_versions"),
                loaders: crate::catalog::str_arr(ver, "loaders"),
                channel: None,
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

    Ok(v["data"].as_array().into_iter().flatten().map(cf_version).collect())
}

/// Keep all compatible runtime targets independently of API tag order.
fn cf_version(file: &Value) -> PackVersion {
    let tags = file["gameVersions"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let mut games = Vec::new();
    let mut loaders = Vec::new();
    for tag in tags {
        if tag.starts_with(|c: char| c.is_ascii_digit()) {
            games.push(tag.to_owned());
        } else if ["Forge","Fabric","Quilt","NeoForge","Vanilla"].iter().any(|l| tag.eq_ignore_ascii_case(l)) {
            loaders.push(tag.to_owned());
        }
    }
    PackVersion {
        id: file["id"].as_i64().map(|n| n.to_string()).unwrap_or_default(),
        name: file["displayName"].as_str().unwrap_or("").into(),
        date: file["fileDate"].as_str().unwrap_or("").into(),
        mc_version: games.first().cloned().unwrap_or_default(),
        loader: loaders.first().cloned().unwrap_or_default(),
        mc_versions: games, loaders, channel: None,
    }
}

fn cf_supports(v: &PackVersion, inst: &Instance) -> bool {
    v.mc_versions.iter().any(|mc| mc == &inst.mc_version)
        && match inst.loader {
            Loader::Vanilla => v.loaders.is_empty() || v.loaders.iter().any(|l| l.eq_ignore_ascii_case("vanilla")),
            l => v.loaders.iter().any(|tag| tag.eq_ignore_ascii_case(cf_loader_name(l))),
        }
}

/// The catalogue explicitly advertised this runtime. If the single canonical
/// manifest describes a different target, never copy its game or loader pin
/// over the player's already matching alt-target (e.g. Forge MC prefixes).
fn cf_update_runtime(inst: &Instance, archive: (String, Loader, Option<String>)) -> (String, Loader, Option<String>) {
    if archive.0 == inst.mc_version && archive.1 == inst.loader { archive }
    else { (inst.mc_version.clone(), inst.loader, inst.loader_version.clone()) }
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
            let size = f.get("size").and_then(Value::as_u64).unwrap_or(0);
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
    existing: Option<&Instance>,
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
    if fid <= 0 || version_id.is_some_and(|id| id.parse::<i64>().ok() != Some(fid))
        || f["modId"].as_i64().is_some_and(|pid| project_id.parse::<i64>().ok() != Some(pid)) {
        return err("CurseForge вернул другой проект или файл сборки");
    }
    if existing.is_some_and(|inst| !cf_supports(&cf_version(&f), inst)) {
        return err("Выбранный файл сборки несовместим с игрой или загрузчиком профиля");
    }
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
        "curseforge" => curseforge_pack(state, project_id, version_id.as_deref(), None).await?,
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
        ownership_recorded: true,
        hashes: BTreeMap::new(),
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
    let version = ftb::select_install(&list, version_id.as_deref())
        .ok_or_else(|| AppError::Msg(if version_id.is_some() {
            "Версия сборки FTB не найдена".into()
        } else {
            "У сборки FTB нет доступных версий".into()
        }))?;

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
        hashes: staged_hashes(&game)?,
        ownership_recorded: true,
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
    let list = detail.get("files").and_then(Value::as_array).filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Msg("FTB не вернул полный список файлов; сборка не изменена".into()))?;
    if detail.get("status").and_then(Value::as_str).is_some_and(|s|s.eq_ignore_ascii_case("error")) ||
        detail.get("success").and_then(Value::as_bool)==Some(false) {return err("FTB вернул ошибку вместо манифеста");}
    let mut seen = BTreeSet::new();

    for f in list {
        if f.get("serveronly").and_then(|x| x.as_bool()).unwrap_or(false) {
            continue;
        }
        if f.get("optional").and_then(|x| x.as_bool()).unwrap_or(false) {
            continue;
        }
        let size = f.get("size").and_then(Value::as_u64)
            .ok_or_else(|| AppError::Msg("FTB: неизвестен размер обязательного файла".into()))?;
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
        let dest = content::safe_join(game, &rel)?;
        if !seen.insert(dest.clone()) {
            return err(format!("FTB: повторяющийся путь {rel}"));
        }
        let url = f.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Msg(format!("FTB не дал ссылку на обязательный файл {rel}")))?;
        crate::http::validate_url(url)?;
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
        if sha1.as_deref().is_some_and(|s|s.len()!=40 || !s.bytes().all(|b|b.is_ascii_hexdigit())) {
            return err(format!("FTB: повреждена контрольная сумма для {rel}"));
        }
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
    if dls.is_empty(){return err("FTB не вернул ни одного обязательного клиентского файла");}
    Ok((dls, files))
}

/// The provider has no independently declared file count. A syntactically valid
/// but truncated manifest must not silently replace an existing pack with a fraction
/// of its files. A genuine drastic redesign can be installed as a separate profile.
fn validate_ftb_inventory(old: &[String], next: &[String]) -> Res<()> {
    for mods_only in [false, true] {
        let count = |files: &[String]| files.iter().filter(|p| !mods_only || p.split('/').next().is_some_and(|p|p.eq_ignore_ascii_case("mods"))).count();
        let (before,after)=(count(old),count(next));
        if (mods_only && before>0 && after==0) || (before>=3 && after.saturating_mul(2)<=before) {
            let category=if mods_only {"модов"} else {"файлов"};
            return err(format!("FTB сообщил резкое сокращение {category}: {before} → {after}. Профиль не изменён. Если это ожидаемо, установите новую версию отдельным профилем."));
        }
    }
    Ok(())
}

// Worlds and player state are never taken over by pack updates, even if a pack ships a copy.
fn player_owned(rel: &str) -> bool {
    let name = rel.split('/').next().unwrap_or("").to_ascii_lowercase();
    matches!(name.as_str(), "saves" | "screenshots" | "backups" | "logs" | "crash-reports" | "replays"
        | "servers.dat" | "servers.dat_old" | "options.txt" | "optionsof.txt" | "optionsshaders.txt" | ".arbuz")
        || name.starts_with(".arbuz-")
}

fn staged_hashes(stage: &Path) -> Res<BTreeMap<String, String>> {
    let mut hashes = BTreeMap::new();
    for entry in walkdir::WalkDir::new(stage) {
        let entry = entry.map_err(|e| AppError::Msg(e.to_string()))?;
        if entry.file_type().is_file() {
            let path = entry.path();
            let rel = content::rel_slash(path.strip_prefix(stage).map_err(|e| AppError::Msg(e.to_string()))?);
            hashes.insert(rel, file_sha1(path)?);
        }
    }
    Ok(hashes)
}

// Copy, never hardlink: overrides can truncate a staged path and must not mutate live bytes.
async fn reuse_ftb(dls: Vec<Dl>, game: &Path, stage: &Path) -> Res<Vec<Dl>> {
    let mut remaining = Vec::new();
    for d in dls {
        let rel = content::rel_slash(d.path.strip_prefix(stage).map_err(|e| AppError::Msg(e.to_string()))?);
        let mut reused = false;
        if let Some(sha) = d.sha1.as_deref().filter(|s| s.len()==40 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
            for name in [&rel, &format!("{rel}.disabled")] {
                let src = checked_destination(game, name)?;
                if src.is_file() && tokio::fs::metadata(&src).await?.len() == d.size {
                    // Verify the actual copied bytes, not a possibly changing source.
                    if let Some(parent) = d.path.parent() { tokio::fs::create_dir_all(parent).await?; }
                    tokio::fs::copy(&src, &d.path).await?;
                    if crate::http::sha1_file(&d.path).await?.eq_ignore_ascii_case(sha) {
                        reused = true;
                        break;
                    }
                    tokio::fs::remove_file(&d.path).await?;
                }
            }
        }
        if !reused { remaining.push(d); }
    }
    Ok(remaining)
}

fn owned_paths(old: &crate::models::PackRef) -> BTreeSet<&String> {
    let mut paths: BTreeSet<_> = old.hashes.keys().collect();
    if !old.ownership_recorded { paths.extend(old.files.iter()); }
    paths
}

/// Infer filename changes only from unambiguous archive-declared mod IDs.
fn renamed_disabled(game: &Path, stage: &Path, old: &crate::models::PackRef, next: &BTreeMap<String,String>) -> Res<BTreeSet<String>> {
    let old_paths: BTreeSet<_> = owned_paths(old);
    let jar = |rel: &str| rel.starts_with("mods/") && rel.to_ascii_lowercase().ends_with(".jar");
    let mut previous = Vec::new();
    for rel in &old_paths {
        if jar(rel) && !next.contains_key(*rel) {
            let path = checked_destination(game, &format!("{rel}.disabled"))?;
            if path.is_file() { previous.push((*rel, path)); }
        }
    }
    let mut disabled = BTreeSet::new();
    if previous.is_empty() { return Ok(disabled); }
    let mut added = Vec::new();
    for rel in next.keys().filter(|rel| jar(rel) && !old_paths.contains(*rel)) {
        let path = content::safe_join(stage,rel)?;
        added.push((rel,crate::studio::declared_mod_ids(&path)));
    }
    if added.is_empty() { return Ok(disabled); }
    for (old_rel, old_path) in previous {
        let ids = crate::studio::declared_mod_ids(&old_path);
        let ambiguous = || AppError::Msg(format!("Нельзя надёжно сопоставить выключенный {old_rel} с файлами обновления. Профиль не изменён. Установите новую версию в отдельный профиль."));
        if ids.is_empty() { return Err(ambiguous()); }
        let mut matched = None;
        for (rel,new_ids) in &added {
            if ids.is_disjoint(new_ids) { continue; }
            if &ids != new_ids || matched.replace(*rel).is_some() { return Err(ambiguous()); }
        }
        if let Some(rel) = matched {
            if !disabled.insert(rel.clone()) || checked_destination(game,rel)?.exists() ||
                checked_destination(game,&format!("{rel}.disabled"))?.exists() ||
                content::safe_join(stage,&format!("{rel}.disabled"))?.exists() { return Err(ambiguous()); }
        } else if added.iter().any(|(_,ids)|ids.is_empty()) {
            return Err(ambiguous());
        }
    }
    Ok(disabled)
}

#[derive(Debug, Default)]
struct CuratedUpdate {
    hashes: BTreeMap<String, String>,
    removed: BTreeSet<String>,
    observed: ObservedFiles,
}

fn curate_update(game: &Path, stage: &Path, old: &crate::models::PackRef) -> Res<CuratedUpdate> {
    let mut next = staged_hashes(stage)?;
    let offered: BTreeSet<_> = next.keys().cloned().collect();
    let old_paths = owned_paths(old);
    let mut observed = ObservedFiles::default();
    for rel in offered.iter().chain(old_paths.iter().copied()) {
        if !player_owned(rel) {
            observed.observe(game, rel)?;
            observed.observe(game, &format!("{rel}.disabled"))?;
        }
    }
    let renamed = renamed_disabled(game,stage,old,&next)?;
    let legacy: BTreeSet<_> = old.files.iter().collect();
    let mut remove = BTreeSet::new();
    // Only overwrite or remove bytes the old pack still owns. Legacy profiles have no
    // baseline: identical bytes are only adoptable for an explicitly tracked former path.
    // A distribution providing a new path is not evidence that it owns a pre-existing copy.
    for (rel, hash) in next.clone() {
        let incoming = content::safe_join(stage, &rel)?;
        if player_owned(&rel) {
            std::fs::remove_file(incoming)?;
            next.remove(&rel);
            continue;
        }
        let disabled = format!("{rel}.disabled");
        let primary_hash = observed.get(&rel);
        let disabled_hash = observed.get(&disabled);
        if primary_hash.is_some() && disabled_hash.is_some() { return err(format!("Две копии {rel}; разберите конфликт перед обновлением")); }
        let Some(present) = disabled_hash.or(primary_hash) else {
            if renamed.contains(&rel) {
                std::fs::rename(incoming,content::safe_join(stage,&disabled)?)?;
            }
            continue;
        };
        if present == &hash {
            let tracked = match old.hashes.get(&rel) {
                Some(baseline) => baseline == present,
                None => !old.ownership_recorded && legacy.contains(&rel),
            };
            if !tracked { next.remove(&rel); }
            std::fs::remove_file(incoming)?;
            continue;
        }
        if old.hashes.get(&rel) != Some(present) {
            // Editable configuration and overrides are explicitly preserved. A conflicting
            // binary would leave the profile in a mixed state, so abort before publishing.
            if ["mods/","resourcepacks/","shaderpacks/"].iter().any(|d| rel.starts_with(d)) {
                return err(format!("Файл {rel} изменён или не принадлежит сборке. Сохраните свою копию перед обновлением."));
            }
            std::fs::remove_file(incoming)?;
            // The kept file is player-owned. Do not retain the incoming (unwritten) baseline.
            next.remove(&rel);
        } else if disabled_hash.is_some() {
            std::fs::rename(incoming,content::safe_join(stage,&disabled)?)?;
        }
    }
    for rel in old_paths {
        if offered.contains(rel) || player_owned(rel) { continue; }
        let disabled = format!("{rel}.disabled");
        let on = observed.get(rel);
        let off = observed.get(&disabled);
        if on.is_some() && off.is_some() {
            return err(format!("Сборка больше не использует {rel}, но найдены две отдельные копии. Уберите дубликат из папки игры перед обновлением. Профиль не изменён."));
        }
        for (physical, hash) in [(rel.to_owned(), on), (disabled, off)] {
            let Some(present) = hash else { continue; };
            if let Some(expected)=old.hashes.get(rel) {
                if present == expected { remove.insert(physical); }
                else if rel.starts_with("mods/") { return err(format!("Сборка больше не использует изменённый {rel}; переместите его перед обновлением")); }
            } else if rel.starts_with("mods/") {
                return err(format!("Устаревший профиль без контрольной суммы {rel}. Переместите старый мод перед обновлением."));
            }
        }
    }
    Ok(CuratedUpdate { hashes: next, removed: remove, observed })
}

/// Keep the final graph check and file/instance commit on the same path under
/// the profile operation lock. No changes are made to the live profile on refusal.
fn commit_pack_update(
    game: &Path, tx: Transaction, plan: CuratedUpdate, meta: &Path,
    before: &crate::studio::ModRuntime, inst: &Instance,
) -> Res<()> {
    let after = crate::studio::ModRuntime::from(inst);
    crate::studio::check_staged_mod_dependencies(game, tx.stage(), &plan.removed, before, &after)
        .map_err(|e| AppError::Msg(format!("{e} Новую сборку можно установить в отдельный профиль.")))?;
    tx.commit_checked(plan.removed, meta, inst, &plan.observed)
}

/// State of the profile the user checked. A version ID is meaningful only
/// together with its source, installed receipt, runtime and game folder.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PackUpdateBase {
    profile_id: String,
    source: String,
    project_id: String,
    current_version_id: String,
    mc_version: String,
    loader: Loader,
    loader_version: Option<String>,
    game_dir: Option<String>,
}

impl PackUpdateBase {
    fn from_instance(inst: &Instance, pack: &crate::models::PackRef) -> Self {
        Self {
            profile_id: inst.id.clone(),
            source: pack.source.clone(),
            project_id: pack.project_id.clone(),
            current_version_id: pack.version_id.clone(),
            mc_version: inst.mc_version.clone(),
            loader: inst.loader,
            loader_version: inst.loader_version.clone(),
            game_dir: inst.game_dir.clone(),
        }
    }
}

/// Доступное обновление сборки.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PackUpdate {
    pub version_id: String,
    pub version_name: String,
    pub changelog: String,
    pub date: String,
    pub basis: PackUpdateBase,
}

fn validate_pack_update(
    inst: &Instance, pack: &crate::models::PackRef, version_id: &str, basis: Option<&PackUpdateBase>,
) -> Res<()> {
    if !basis.is_some_and(|basis| *basis == PackUpdateBase::from_instance(inst, pack)) {
        return err("Профиль или установленная сборка изменились. Проверьте обновления ещё раз.");
    }
    if version_id == pack.version_id || version_id.trim().is_empty() {
        return err("Эта версия сборки уже установлена или не выбрана. Проверьте обновления ещё раз.");
    }
    if pack.source == "curseforge" && !cf_file_newer(version_id, &pack.version_id) {
        return err("Выбранный файл CurseForge не новее установленного. Для старой версии создайте отдельный профиль.");
    }
    Ok(())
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

fn cf_file_newer(candidate: &str, installed: &str) -> bool {
    match (candidate.parse::<u64>(), installed.parse::<u64>()) {
        (Ok(next), Ok(current)) => current > 0 && next > current,
        _ => false,
    }
}

fn latest_cf_update(list: Vec<PackVersion>, installed: &str, inst: &Instance) -> Option<PackVersion> {
    list.into_iter()
        .filter(|v| cf_file_newer(&v.id, installed) && cf_supports(v, inst))
        .max_by_key(|v| v.id.parse::<u64>().unwrap_or_default())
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
        let Some(v) = ftb::compatible_update(&list, &pack.version_id, &inst.mc_version, inst.loader) else {
            return Ok(None);
        };
        let version_name = if v.name.trim().is_empty() {
            format!("#{}", v.id)
        } else {
            v.name
        };
        let changelog = ftb::changelog(state, &pack.project_id, &v.id).await;
        return Ok(Some(PackUpdate {
            basis: PackUpdateBase::from_instance(&inst, &pack),
            version_id: v.id,
            version_name,
            changelog,
            date: v.date,
        }));
    }
    if pack.source == "curseforge" {
        let list = curseforge_versions(state, &pack.project_id).await?;
        let Some(v) = latest_cf_update(list, &pack.version_id, &inst) else {
            return Ok(None);
        };
        let changelog = curseforge_changelog(state, &pack.project_id, &v.id).await;
        let version_name = if v.name.trim().is_empty() {
            format!("#{}", v.id)
        } else {
            v.name
        };
        return Ok(Some(PackUpdate {
            basis: PackUpdateBase::from_instance(&inst, &pack),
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
            basis: PackUpdateBase::from_instance(&inst, &pack),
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
    basis: Option<&PackUpdateBase>,
) -> Res<Instance> {
    let operation = state.lock_profile_operation(id).await;
    if state.running.lock().await.contains_key(id) {
        return err("Завершите игру перед обновлением сборки");
    }
    let mut inst = store::read_instance(id).await?;
    let Some(mut pack) = inst.pack.clone() else {
        return err("Профиль создан не из сборки — обновлять нечего");
    };
    if pack.project_id.is_empty() {
        return err("У сборки не записан проект каталога — обновите её вручную");
    }
    validate_pack_update(&inst, &pack, version_id, basis)?;

    let game = paths::instance_minecraft_dir(id);
    let tx = Transaction::new(&game)?;
    let (files, mc, loader, loader_version, java, version_id, version_name) =
        if pack.source == "ftb" {
            let list = ftb::versions(state, &pack.project_id).await?;
            let Some(version) = list.into_iter().find(|v| v.id == version_id) else {
                return err("Версия сборки FTB не найдена");
            };
            let detail = ftb::version_json(state, &pack.project_id, version_id).await?;
            // Adopt distribution hashes for profiles installed before baselines were
            // recorded. Never infer ownership from a filename or the live file alone.
            if !pack.ownership_recorded && pack.hashes.is_empty() && !pack.version_id.is_empty() {
                if let Ok(previous)=ftb::version_json(state,&pack.project_id,&pack.version_id).await {
                    if let Ok((old,_))=ftb_downloads(&previous,tx.stage()) {
                        let tracked:BTreeSet<_>=pack.files.iter().collect();
                        for d in old {
                            if let (Ok(path),Some(hash))=(d.path.strip_prefix(tx.stage()),d.sha1) {
                                let key=content::rel_slash(path);
                                if tracked.contains(&key) {pack.hashes.insert(key,hash.to_ascii_lowercase());}
                            }
                        }
                    }
                }
            }
            let (dls, files) = ftb_downloads(&detail, tx.stage())?;
            validate_ftb_inventory(&pack.files,&files)?;
            let dls = reuse_ftb(dls, &game, tx.stage()).await?;
            if !dls.is_empty() {
                download_all(app, &state.http, PACK_ID, dls, 0.0, 90.0).await?;
            }
            let lv = forge_version(&version.mc_version, version.loader, version.loader_version);
            (files, version.mc_version, version.loader, lv, version.java_major, version.id, version.name)
        } else {
            let f = match pack.source.as_str() {
                "modrinth" => modrinth_pack(state, &pack.project_id, Some(version_id)).await?,
                "curseforge" => curseforge_pack(state, &pack.project_id, Some(version_id), Some(&inst)).await?,
                _ => return err("Неизвестный источник сборки"),
            };
            let (zip, _download) = save_pack_file(app, state, &f).await?;
            let index = ArchiveIndex::read(&zip).await?
                .ok_or_else(|| AppError::Msg("Манифест новой версии сборки не найден".into()))?;
            let runtime = index.runtime()?;
            let (mc, loader, lv) = if pack.source == "curseforge" {
                cf_update_runtime(&inst, runtime)
            } else { runtime };
            let files = index.stage(app, state, &zip, tx.stage()).await?;
            (files, mc, loader, lv, None, f.version_id, f.version_name)
        };

    let old_runtime = crate::studio::ModRuntime::from(&inst);
    let plan = {
        let game = game.clone();
        let stage = tx.stage().to_path_buf();
        let old = pack.clone();
        tokio::task::spawn_blocking(move || curate_update(&game, &stage, &old)).await??
    };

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
        // Keep the full provider inventory for truncation checks; only hashes are owned.
        files,
        ownership_recorded: true,
        hashes: plan.hashes.clone(),
    });
    let meta = paths::instance_json(id);
    let instance = tokio::task::spawn_blocking(move || {
        let _operation = operation;
        commit_pack_update(&game, tx, plan, &meta, &old_runtime, &inst)?;
        Ok::<_, AppError>(inst)
    }).await??;
    let _ = app.emit("progress", Progress { id: PACK_ID.into(), pct: 100.0 });
    Ok(instance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pack_update_lease_rejects_repeat_stale_profile_and_folder_changes() {
        let (mut inst, _stage) = stage_profile("Fixture", "1.21.1", Loader::Fabric, None).await.unwrap();
        let mut pack = crate::models::PackRef {
            source: "modrinth".into(), project_id: "fixture".into(), version_id: "v1".into(), ..Default::default()
        };
        let original = PackUpdateBase::from_instance(&inst, &pack);
        assert!(validate_pack_update(&inst, &pack, "v2", Some(&original)).is_ok());
        assert!(validate_pack_update(&inst, &pack, "v2", None).is_err());
        assert!(validate_pack_update(&inst, &pack, "v1", Some(&original)).is_err());

        inst.id = "different-profile".into();
        assert!(validate_pack_update(&inst, &pack, "v2", Some(&original)).is_err());
        inst.id = original.profile_id.clone();
        inst.game_dir = Some("/fixture/other minecraft".into());
        assert!(validate_pack_update(&inst, &pack, "v2", Some(&original)).is_err());
        inst.game_dir = None;
        inst.mc_version = "1.20.1".into();
        assert!(validate_pack_update(&inst, &pack, "v2", Some(&original)).is_err());
        inst.mc_version = "1.21.1".into();
        pack.source = "ftb".into();
        assert!(validate_pack_update(&inst, &pack, "v2", Some(&original)).is_err());
        pack.source = "modrinth".into();
        pack.version_id = "v2".into();
        assert!(validate_pack_update(&inst, &pack, "v2", Some(&original)).is_err());
        assert!(validate_pack_update(&inst, &pack, "v3", Some(&PackUpdateBase::from_instance(&inst, &pack))).is_ok());
    }

    #[tokio::test]
    async fn full_update_rejects_each_intervening_edit_and_keeps_all_player_bytes() {
        use std::fs;
        let (old_instance, _scratch) = stage_profile("Fixture", "1.21.1", Loader::Vanilla, None).await.unwrap();
        let before = crate::studio::ModRuntime::from(&old_instance);
        let retained = "config/overwrite.cfg";
        let retired = "config/retire.cfg";
        let added = "config/new.cfg";
        let alias = "config/new.cfg.disabled";
        for edited in [Some(retained), Some(retired), Some(added), Some(alias), None] {
            let outer = tempfile::tempdir().unwrap();
            let game = outer.path().join("game");
            fs::create_dir_all(game.join("config")).unwrap();
            fs::write(game.join(retained), b"pack v1").unwrap();
            fs::write(game.join(retired), b"pack v1 retired").unwrap();
            let old = crate::models::PackRef {
                ownership_recorded: true,
                hashes: [retained, retired].into_iter()
                    .map(|r| (r.into(), file_sha1(&game.join(r)).unwrap())).collect(),
                ..Default::default()
            };
            let tx = Transaction::new(&game).unwrap();
            fs::create_dir_all(tx.stage().join("config")).unwrap();
            fs::write(tx.stage().join(retained), b"pack v2").unwrap();
            fs::write(tx.stage().join(added), b"pack v2 added").unwrap();
            let plan = curate_update(&game, tx.stage(), &old).unwrap();
            assert_eq!(plan.removed, BTreeSet::from([retired.to_owned()]));
            let metadata = outer.path().join("instance.json");
            fs::write(&metadata, b"v1 receipt sentinel").unwrap();
            let mut next = old_instance.clone();
            next.pack = Some(crate::models::PackRef {
                version_id: "v2".into(), ownership_recorded: true,
                hashes: plan.hashes.clone(), ..Default::default()
            });
            if let Some(edited) = edited {
                fs::write(game.join(edited), b"intervening player bytes").unwrap();
                let got = commit_pack_update(&game, tx, plan, &metadata, &before, &next);
                assert!(got.unwrap_err().to_string().contains("изменился"), "{edited}");
                for (relative, original) in [(retained, Some(b"pack v1".as_slice())), (retired, Some(b"pack v1 retired".as_slice())), (added, None), (alias, None)] {
                    let actual = fs::read(game.join(relative)).ok();
                    let expected = if relative == edited { Some(b"intervening player bytes".as_slice()) } else { original };
                    assert_eq!(actual.as_deref(), expected, "intervening {edited}, check {relative}");
                }
                assert_eq!(fs::read(&metadata).unwrap(), b"v1 receipt sentinel");
            } else {
                commit_pack_update(&game, tx, plan, &metadata, &before, &next).unwrap();
                assert!(!game.join(retired).exists() && !game.join(alias).exists());
                let saved: Instance = serde_json::from_slice(&fs::read(&metadata).unwrap()).unwrap();
                assert_eq!(saved.pack.as_ref().unwrap().version_id, "v2");
                for rel in [retained, added] {
                    assert_eq!(saved.pack.as_ref().unwrap().hashes[rel], file_sha1(&game.join(rel)).unwrap());
                }
            }
        }
    }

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
                { "path": "./config", "name": "a.toml", "size": 10, "url": "https://x/a", "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" },
                { "path": "./config", "name": ".gitkeep", "size": 0, "url": "https://x/0" },
                { "path": "./mods", "name": "b.jar", "size": 20, "url": "https://x/b", "serveronly": true },
                { "path": "./mods", "name": "c.jar", "size": 30, "url": "https://x/c", "sha1": "dddddddddddddddddddddddddddddddddddddddd" }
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
            {"projectID":7,"fileID":11,"required":true},
            {"projectID":7,"fileID":12,"required":false},
            {"projectID":7,"fileID":13}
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
    #[test]
    fn valid_but_drastically_truncated_ftb_inventory_cannot_prune_an_existing_profile() {
        let paths=|s:&[&str]|s.iter().map(|p|p.to_string()).collect::<Vec<_>>();
        let old=paths(&["mods/a.jar","mods/b.jar","config/1","config/2","config/3","config/4"]);
        assert!(validate_ftb_inventory(&old,&paths(&["mods/a.jar","config/1"])).is_err());
        assert!(validate_ftb_inventory(&old,&paths(&["config/1","config/2","config/3","config/4"])).is_err());
        assert!(validate_ftb_inventory(&old,&old[1..]).is_ok());
    }
    #[test]
    fn incomplete_ftb_replies_and_duplicate_paths_fail_closed() {
        let valid=serde_json::json!({"name":"a.jar","path":"mods","size":12,"url":"https://cdn.example/a"});
        for bad in [serde_json::json!({}),serde_json::json!({"files":[]}),
            serde_json::json!({"files":[valid.clone(),{"path":"mods","name":"b.jar","size":5}]}),
            serde_json::json!({"files":[valid.clone(),valid.clone()]}),
            serde_json::json!({"status":"error","files":[valid]}),
            serde_json::json!({"files":[{"serveronly":true}]})] {
            assert!(ftb_downloads(&bad,Path::new("game")).is_err());
        }
    }

    fn put(root:&Path,rel:&str,bytes:&[u8]) {
        let p=root.join(rel);std::fs::create_dir_all(p.parent().unwrap()).unwrap();std::fs::write(p,bytes).unwrap();
    }
    #[test]
    fn update_transactions_preserve_saves_personal_edits_and_disabled_mods() {
        let temp=ScratchDir::new(&std::env::temp_dir(),"pack-own-test").unwrap();
        let game=temp.path().join("game");
        for (rel,b) in [("mods/main.jar","v1"),("config/keep.toml","default"),("saves/Played/level.dat","old world"),("config/removed","old")] {
            put(&game,rel,b.as_bytes());
        }
        let old=crate::models::PackRef{hashes:staged_hashes(&game).unwrap(),..Default::default()};
        std::fs::rename(game.join("mods/main.jar"),game.join("mods/main.jar.disabled")).unwrap();
        put(&game,"config/keep.toml",b"edited");put(&game,"saves/Played/level.dat",b"played");put(&game,"options.txt",b"my controls");
        let tx=Transaction::new(&game).unwrap();
        for (rel,b) in [("mods/main.jar","v2"),("config/keep.toml","new default"),("saves/Played/level.dat","new world"),("options.txt","new controls")] {
            put(tx.stage(),rel,b.as_bytes());
        }
        let CuratedUpdate { hashes, removed: remove, .. }=curate_update(&game,tx.stage(),&old).unwrap();
        assert!(!hashes.contains_key("saves/Played/level.dat"));
        tx.commit(remove,&temp.path().join("instance.json"),&hashes).unwrap();
        assert_eq!(std::fs::read(game.join("mods/main.jar.disabled")).unwrap(),b"v2");
        assert!(!game.join("mods/main.jar").exists());
        assert_eq!(std::fs::read(game.join("config/keep.toml")).unwrap(),b"edited");
        assert_eq!(std::fs::read(game.join("saves/Played/level.dat")).unwrap(),b"played");
        assert_eq!(std::fs::read(game.join("options.txt")).unwrap(),b"my controls");
        assert!(!game.join("config/removed").exists());
    }
    #[tokio::test]
    async fn ftb_reuse_copies_verified_disabled_files_without_mutating_the_live_profile() {
        let tmp=ScratchDir::new(&std::env::temp_dir(),"ftb-reuse").unwrap();
        let game=tmp.path().join("game");let stage=tmp.path().join("stage");
        put(&game,"mods/a.jar.disabled",b"demo");
        let src=game.join("mods/a.jar.disabled");
        let d=Dl{url:"https://cdn.example/a".into(),path:stage.join("mods/a.jar"),size:4,sha256:None,sha1:Some(file_sha1(&src).unwrap())};
        assert!(reuse_ftb(vec![d.clone()],&game,&stage).await.unwrap().is_empty());
        put(&stage,"mods/a.jar",b"next");
        assert_eq!(std::fs::read(src).unwrap(),b"demo");
        let mut bad=d;bad.sha1=Some("f".repeat(40));
        assert_eq!(reuse_ftb(vec![bad],&game,&stage).await.unwrap().len(),1);
    }
    #[test]
    fn mrpack_index_retains_fallback_urls_and_cf_types_are_preserved(){
        let index=serde_json::json!({"files":[{"path":"mods/a.jar","hashes":{"sha1":"a".repeat(40)},
            "downloads":["http://bad.example","https://first.example/a","https://second.example/a"],"fileSize":5}]});
        let root=Path::new("game");
        let (d,_,mirrors)=index_files(root,&index).unwrap();
        assert_eq!(d[0].url,"https://first.example/a");assert_eq!(mirrors[&d[0].path],["https://second.example/a"]);
        assert_eq!(cf_folder(12),Some("resourcepacks"));assert_eq!(cf_folder(6552),Some("shaderpacks"));assert_eq!(cf_folder(999),None);
    }
    /// Optional smoke with a real provider response downloaded separately; never download or run its contents.
    #[test]
    #[ignore="requires ARBUZ_FTB_MANIFEST pointing at a public pack version response"]
    fn validate_real_ftb_manifest_without_downloading_game_files(){
        let path=std::env::var("ARBUZ_FTB_MANIFEST").unwrap();
        let data:Value=serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let (files,_)=ftb_downloads(&data,Path::new("dry-run")).unwrap();
        assert!(!files.is_empty());
    }

}
#[cfg(test)]
mod update_disabled_state_tests {
    use super::*;
    fn jar(path:&Path,ver:&str) {
        use std::io::Write;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut z=zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        z.start_file("fabric.mod.json",zip::write::SimpleFileOptions::default()).unwrap();
        write!(z,"{{\"schemaVersion\":1,\"id\":\"same_example\",\"name\":\"Example\",\"version\":\"{ver}\"}}").unwrap();
        z.finish().unwrap();
    }
    #[test]
    fn pack_update_checks_final_roster_and_runtime_before_publishing() {
        use std::io::Write;
        let temp=ScratchDir::new(&std::env::temp_dir(),"pack-update-graph").unwrap();
        let game=temp.path().join("game");
        let meta=temp.path().join("instance.json");
        let original: Instance=serde_json::from_value(serde_json::json!({"id":"fixture","name":"Fixture","mcVersion":"1.21.1","loader":"fabric","biome":"plains","ramMinMb":128,"ramMaxMb":512,"javaMajor":21,"jvmArgs":"","width":640,"height":480,"fullscreen":false,"playtimeSec":0,"playtimeDays":{},"created":0})).unwrap();
        let before=crate::studio::ModRuntime::from(&original);
        let original_json=serde_json::to_vec(&original).unwrap();
        std::fs::write(&meta,&original_json).unwrap();
        let lib=game.join("mods/library.jar");
        jar(&lib,"1");
        let old=crate::models::PackRef{hashes:staged_hashes(&game).unwrap(),files:vec!["mods/library.jar".into()],..Default::default()};
        let addon=game.join("mods/manual.jar");
        let mut z=zip::ZipWriter::new(std::fs::File::create(&addon).unwrap());
        z.start_file("fabric.mod.json",zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(br#"{"id":"manual_addon","name":"Manual Addon","version":"1","depends":{"same_example":">=1","minecraft":"1.21.1"}}"#).unwrap();
        z.finish().unwrap();
        let addon_bytes=std::fs::read(&addon).unwrap();
        let tx=Transaction::new(&game).unwrap();
        let plan=curate_update(&game,tx.stage(),&old).unwrap();
        assert_eq!(plan.removed,BTreeSet::from(["mods/library.jar".into()]));
        let err=commit_pack_update(&game,tx,plan,&meta,&before,&original).unwrap_err().to_string();
        assert!(err.contains("same_example") && err.contains("отдельный профиль"),"{err}");
        assert_eq!(std::fs::read(&meta).unwrap(),original_json);
        assert!(lib.is_file()); assert_eq!(std::fs::read(&addon).unwrap(),addon_bytes);

        // No staged mod files at all: a runtime-only change can still break the manual addon.
        let mut next=original.clone(); next.mc_version="1.22".into();
        let tx=Transaction::new(&game).unwrap();
        assert!(commit_pack_update(&game,tx,CuratedUpdate::default(),&meta,&before,&next).unwrap_err().to_string().contains("minecraft"));
        assert_eq!(std::fs::read(&meta).unwrap(),original_json);

        // A renamed compatible replacement satisfies the active client.
        let tx=Transaction::new(&game).unwrap();
        jar(&tx.stage().join("mods/library-new.jar"),"2");
        let plan=curate_update(&game,tx.stage(),&old).unwrap();
        let hashes=plan.hashes.clone();
        commit_pack_update(&game,tx,plan,&meta,&before,&original).unwrap();
        assert!(!lib.exists()); assert!(game.join("mods/library-new.jar").is_file());

        // Disabling the manual consumer permits a later pure removal.
        std::fs::rename(&addon,game.join("mods/manual.jar.disabled")).unwrap();
        let tx=Transaction::new(&game).unwrap();
        let updated=crate::models::PackRef{hashes, ..Default::default()};
        let plan=curate_update(&game,tx.stage(),&updated).unwrap();
        commit_pack_update(&game,tx,plan,&meta,&before,&original).unwrap();
        assert!(!game.join("mods/library-new.jar").exists());
    }
    #[test]
    fn updated_disabled_mod_with_new_filename_stays_disabled() {
        let tmp=ScratchDir::new(&std::env::temp_dir(),"reaudit-rename").unwrap(); let game=tmp.path().join("game");
        jar(&game.join("mods/Example-1.0.jar"),"1.0");
        let old=crate::models::PackRef{hashes:staged_hashes(&game).unwrap(),files:vec!["mods/Example-1.0.jar".into()],..Default::default()};
        std::fs::rename(game.join("mods/Example-1.0.jar"),game.join("mods/Example-1.0.jar.disabled")).unwrap();
        let tx=Transaction::new(&game).unwrap(); jar(&tx.stage().join("mods/Example-2.0.jar"),"2.0");
        let CuratedUpdate { hashes, removed: remove, .. }=curate_update(&game,tx.stage(),&old).unwrap(); tx.commit(remove,&tmp.path().join("profile.json"),&hashes).unwrap();
        assert!(!game.join("mods/Example-1.0.jar.disabled").exists());
        assert!(!game.join("mods/Example-2.0.jar").is_file());
        assert!(game.join("mods/Example-2.0.jar.disabled").is_file());
    }
    #[test]
    fn ambiguous_replacements_do_not_publish() {
        let tmp=ScratchDir::new(&std::env::temp_dir(),"ambiguous-renamed-mod").unwrap();
        let game=tmp.path().join("game");
        jar(&game.join("mods/before.jar"),"1");
        let old=crate::models::PackRef{hashes:staged_hashes(&game).unwrap(),..Default::default()};
        std::fs::rename(game.join("mods/before.jar"),game.join("mods/before.jar.disabled")).unwrap();
        let tx=Transaction::new(&game).unwrap();
        for rel in ["mods/new-a.jar","mods/new-b.jar"] {jar(&tx.stage().join(rel),"2");}
        assert!(curate_update(&game,tx.stage(),&old).is_err());
        assert!(game.join("mods/before.jar.disabled").is_file());
    }
}

#[cfg(test)]
mod studio_import_regressions {
    use super::*;
    #[tokio::test]
    async fn native_round_trip_retains_mmc_and_curseforge_sidecar_metadata() {
        let tmp=tempfile::tempdir().unwrap();
        let (source,work)=stage_profile("Original","1.21.1",Loader::Vanilla,None).await.unwrap();
        std::fs::write(work.path().join("minecraft/config/local.json"), b"{}").unwrap();
        let source=publish_profile(source,work).await.unwrap();
        let m=crate::studio::PackManifest{name:"Saved pack".into(),version:"2.5.0".into(),author:"Example".into(),
            summary:"Short".into(),description:"Keep this".into(),icon:Some("not-exported.png".into())};
        let state=AppState::default();
        for kind in ["mmc","zip"] {
            let dest=tmp.path().join(format!("{kind}.zip"));
            crate::studio::export(&state,&source.id,dest.to_str().unwrap(),kind,Some(m.clone())).await.unwrap();
            let imported=if kind=="mmc" {
                let profile=import_multimc(&dest).await.unwrap();
                assert!(paths::instance_minecraft_dir(&profile.id).join("config/local.json").is_file());
                store::read_json::<crate::studio::PackManifest>(&paths::instance_dir(&profile.id).join("pack.json")).await.unwrap()
            } else {
                let stage=tempfile::tempdir().unwrap();
                restore_archived_sidecar(&dest,stage.path()).await.unwrap();
                store::read_json(&stage.path().join("pack.json")).await.unwrap()
            };
            assert_eq!((imported.name,imported.version,imported.author,imported.summary,imported.description,imported.icon),
                (m.name.clone(),m.version.clone(),m.author.clone(),m.summary.clone(),m.description.clone(),None));
        }
    }
}

#[cfg(test)]
mod ownership_and_provider_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    fn archive(path: &Path, description: &str) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        zip.start_file("pack.mcmeta", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(serde_json::json!({"pack":{"pack_format":34,"description":description}}).to_string().as_bytes()).unwrap();
        zip.finish().unwrap();
        std::fs::read(path).unwrap()
    }

    #[tokio::test]
    async fn remove_exact_content_row_preserves_other_bytes_and_receipt() {
        let (p, stage) = stage_profile("dual", "1.21.1", Loader::Vanilla, None).await.unwrap();
        let p = publish_profile(p, stage).await.unwrap();
        let rel = "resourcepacks/art.zip";
        let game = paths::instance_minecraft_dir(&p.id);
        let on = game.join(rel);
        let off = game.join(format!("{rel}.disabled"));
        let original = archive(&on, "active");
        assert_ne!(original, archive(&off, "different disabled pack"));
        let mut receipt = content::ContentMeta::default();
        receipt.files.insert(rel.into(), content::Entry {
            project_id: "fixture".into(), sha1: file_sha1(&on).unwrap(), ..Default::default()
        });
        receipt.isolated.insert(rel.into());
        content::save_meta(&p.id, &receipt).await.unwrap();
        let rows = content::list(&p.id).await.unwrap();
        assert_eq!(rows.len(), 2);
        let row = rows.iter().find(|r| !r.enabled).unwrap();
        assert!(content::remove(&p.id, &row.file, None).await.is_err());
        assert!(on.exists() && off.exists());
        content::remove(&p.id, &row.file, Some(row.enabled)).await.unwrap();
        assert_eq!(std::fs::read(&on).unwrap(), original);
        assert!(!off.exists());
        assert!(content::remove(&p.id, &row.file, Some(false)).await.is_err());
        let meta = content::load_meta(&p.id).await;
        assert!(meta.files.contains_key(rel) && meta.isolated.contains(rel));
        content::remove(&p.id, rel, Some(true)).await.unwrap();
        let meta = content::load_meta(&p.id).await;
        assert!(!on.exists() && !meta.files.contains_key(rel) && !meta.isolated.contains(rel));
    }

    #[tokio::test]
    async fn a_removed_catalogue_copy_cannot_give_its_receipt_to_a_personal_sibling() {
        for vendor_on in [true, false] {
            let (p, stage) = stage_profile("Split copies", "1.21.1", Loader::Vanilla, None).await.unwrap();
            let p = publish_profile(p, stage).await.unwrap();
            let rel = "resourcepacks/art.zip";
            let game = paths::instance_minecraft_dir(&p.id);
            let on = game.join(rel);
            let off = game.join(format!("{rel}.disabled"));
            let (vendor, personal) = if vendor_on { (&on,&off) } else { (&off,&on) };
            archive(vendor, "original distributor");
            let private = archive(personal, "player's distinct pack");
            let mut receipt = content::ContentMeta::default();
            receipt.files.insert(rel.into(), content::Entry {
                source:"modrinth".into(), project_id:"fixture-art".into(), version_id:"vendor-v1".into(),
                sha1:file_sha1(vendor).unwrap(), ..Default::default()
            });
            content::save_meta(&p.id,&receipt).await.unwrap();
            let rows = content::list(&p.id).await.unwrap();
            assert!(rows.iter().any(|r| r.enabled == vendor_on && r.project_id.as_deref() == Some("fixture-art")));
            assert!(rows.iter().any(|r| r.enabled != vendor_on && r.project_id.is_none()));
            let list = crate::modlists::save(&p.id,"One proven version").await.unwrap();
            assert_eq!(list.mods.len(), 1);
            assert_eq!(list.mods[0].enabled, vendor_on);
            content::remove(&p.id, rel, Some(vendor_on)).await.unwrap();
            assert!(!vendor.exists());
            assert_eq!(std::fs::read(personal).unwrap(), private);
            assert!(!content::load_meta(&p.id).await.files.contains_key(rel));
            assert!(content::list(&p.id).await.unwrap()[0].project_id.is_none());
            assert!(crate::modlists::save(&p.id, "No proven version").await.is_err());
        }
    }

    #[tokio::test]
    async fn retiring_pack_content_cannot_delete_two_byte_identical_physical_copies() {
        let (p, stage) = stage_profile("Pack and personal backup", "1.21.1", Loader::Vanilla, None).await.unwrap();
        let mut p = publish_profile(p, stage).await.unwrap();
        let game = paths::instance_minecraft_dir(&p.id);
        let rel = "resourcepacks/art.zip";
        let on = game.join(rel);
        let off = game.join(format!("{rel}.disabled"));
        let bytes = archive(&on,"original from vendor");
        let old = crate::models::PackRef { version_id:"1".into(), ownership_recorded:true,
            hashes:BTreeMap::from([(rel.into(),file_sha1(&on).unwrap())]), ..Default::default() };
        p.pack = Some(old.clone()); store::write_instance(&p).await.unwrap();
        let meta = paths::instance_json(&p.id);
        let saved = std::fs::read(&meta).unwrap();
        std::fs::copy(&on, &off).unwrap();
        let world = game.join("saves/Fixture/level.dat");
        std::fs::create_dir_all(world.parent().unwrap()).unwrap();
        std::fs::write(&world,b"world sentinel").unwrap();
        let tx = Transaction::new(&game).unwrap();
        assert!(curate_update(&game,tx.stage(),&old).unwrap_err().to_string().contains("две отдельные копии"));
        assert_eq!(std::fs::read(&on).unwrap(),bytes);
        assert_eq!(std::fs::read(&off).unwrap(),bytes);
        assert_eq!(std::fs::read(&meta).unwrap(),saved);
        drop(tx);

        // A genuine single disabled copy can be retired, once the player
        // moves their separate copy out of the way.
        std::fs::rename(&on, game.join("private-backup.zip")).unwrap();
        let tx = Transaction::new(&game).unwrap();
        let plan = curate_update(&game,tx.stage(),&old).unwrap();
        let hashes = plan.hashes.clone();
        assert_eq!(plan.removed, BTreeSet::from([format!("{rel}.disabled")]));
        let before = crate::studio::ModRuntime::from(&p);
        p.pack = Some(crate::models::PackRef { hashes,version_id:"2".into(),ownership_recorded:true,..Default::default() });
        commit_pack_update(&game,tx,plan,&meta,&before,&p).unwrap();
        assert!(!off.exists());
        assert_eq!(std::fs::read(game.join("private-backup.zip")).unwrap(),bytes);
        assert_eq!(std::fs::read(world).unwrap(),b"world sentinel");
    }

    #[tokio::test]
    async fn curseforge_pack_update_must_be_strictly_newer_even_if_current_row_is_missing() {
        let (p, _) = stage_profile("Current 3000", "1.21.1", Loader::Fabric, None).await.unwrap();
        let version = |id, game| cf_version(&serde_json::json!({"id":id,"gameVersions":[game,"Fabric"]}));
        let fits = |id| version(id,"1.21.1");
        assert!(latest_cf_update(vec![fits(2000)],"3000",&p).is_none());
        assert!(latest_cf_update(vec![fits(3000)],"3000",&p).is_none());
        let next = latest_cf_update(vec![fits(3500),fits(4000),version(5000,"1.22"),fits(2000)], "3000",&p).unwrap();
        assert_eq!(next.id,"4000");
        assert!(!cf_file_newer("2000","3000"));
        assert!(!cf_file_newer("3000","3000"));
        assert!(cf_file_newer("4000","3000"));
        assert!(!cf_file_newer("4000","undetermined"));
    }

    #[tokio::test]
    async fn all_pack_exports_require_evidence_for_the_current_loader_and_minecraft_version() {
        let (p, stage) = stage_profile("Changed Minecraft", "1.21.1", Loader::Fabric, None).await.unwrap();
        let mut p = publish_profile(p, stage).await.unwrap();
        let game = paths::instance_minecraft_dir(&p.id);
        std::fs::write(game.join("config/sample.json"),b"{}").unwrap();
        let log = game.join("logs/latest.log");
        std::fs::write(&log,b"[12:00:00] Loading Minecraft 1.20.1 with Fabric Loader 0.14.21\n").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let formats = [("mrpack","test.mrpack"),("zip","cf.zip"),("mmc","prism.zip")];
        for (f,n) in formats {
            let path = temp.path().join(n);
            let failure = crate::studio::export(&state,&p.id,path.to_str().unwrap(),f,None).await.err().unwrap();
            assert!(failure.to_string().contains("версию загрузчика"),"{failure}");
            assert!(!path.exists());
        }

        std::fs::write(&log,b"[12:00:00] Loading Minecraft 1.21.1 with Fabric Loader 0.16.4\n").unwrap();
        for (f,n) in formats {
            let path = temp.path().join(n);
            crate::studio::export(&state,&p.id,path.to_str().unwrap(),f,None).await.unwrap();
            let pair = if f == "mmc" {
                let restored = import_multimc(&path).await.unwrap();
                (restored.mc_version, restored.loader, restored.loader_version)
            } else {
                ArchiveIndex::read(&path).await.unwrap().unwrap().runtime().unwrap()
            };
            assert_eq!(pair,("1.21.1".into(), Loader::Fabric, Some("0.16.4".into())));
        }

        // An explicit choice wins over any historic log. A vanilla export
        // does not acquire a modloader merely because a previous run had one.
        p.loader_version = Some("0.17.1".into()); store::write_instance(&p).await.unwrap();
        let explicit = temp.path().join("explicit.mrpack");
        crate::studio::export(&state,&p.id,explicit.to_str().unwrap(),"mrpack",None).await.unwrap();
        assert_eq!(ArchiveIndex::read(&explicit).await.unwrap().unwrap().runtime().unwrap().2.as_deref(),Some("0.17.1"));
        p.loader = Loader::Vanilla; p.loader_version = None; store::write_instance(&p).await.unwrap();
        let vanilla = temp.path().join("vanilla.mrpack");
        crate::studio::export(&state,&p.id,vanilla.to_str().unwrap(),"mrpack",None).await.unwrap();
        assert_eq!(ArchiveIndex::read(&vanilla).await.unwrap().unwrap().runtime().unwrap().1,Loader::Vanilla);
    }

    #[tokio::test]
    async fn two_updates_never_acquire_then_delete_a_players_matching_file() {
        let (p, stage) = stage_profile("Pack", "1.21.1", Loader::Vanilla, None).await.unwrap();
        let mut p = publish_profile(p, stage).await.unwrap();
        let game = paths::instance_minecraft_dir(&p.id);
        let live_user = "config/handmade.txt";
        let owned = "config/owned.txt";
        std::fs::write(game.join(live_user), b"shared defaults").unwrap();
        std::fs::write(game.join(owned), b"pack owned").unwrap();
        std::fs::write(game.join("config/sibling.txt"), b"unrelated").unwrap();
        p.pack = Some(crate::models::PackRef {
            version_id: "v1".into(), files: vec![owned.into()],
            hashes: BTreeMap::from([(owned.into(),file_sha1(&game.join(owned)).unwrap())]), ..Default::default()
        });
        store::write_instance(&p).await.unwrap();
        let old_runtime = crate::studio::ModRuntime::from(&p);
        for (ver, entries) in [
            ("v2", vec![(live_user,"shared defaults"), (owned,"pack owned")]),
            ("v3", vec![("config/new.txt", "a new file")])
        ] {
            let tx = Transaction::new(&game).unwrap();
            std::fs::create_dir_all(tx.stage().join("config")).unwrap();
            for (relative, bytes) in &entries { std::fs::write(tx.stage().join(relative),bytes).unwrap(); }
            let old = store::read_instance(&p.id).await.unwrap().pack.unwrap();
            let plan = curate_update(&game, tx.stage(), &old).unwrap();
            let hashes = plan.hashes.clone();
            assert!(!hashes.contains_key(live_user) && !plan.removed.contains(live_user));
            p.pack = Some(crate::models::PackRef { version_id: ver.into(), files: entries.iter().map(|(name,_)| name.to_string()).collect(),
                hashes, ownership_recorded: true, ..Default::default() });
            commit_pack_update(&game, tx, plan, &paths::instance_json(&p.id), &old_runtime, &p).unwrap();
        }
        assert!(!game.join(owned).exists());
        assert_eq!(std::fs::read(game.join(live_user)).unwrap(), b"shared defaults");
        assert_eq!(std::fs::read(game.join("config/sibling.txt")).unwrap(), b"unrelated");
    }

    #[tokio::test]
    async fn curseforge_pack_accepts_secondary_game_and_loader_without_switching_runtime() {
        let (inst, _stage) = stage_profile("multi", "1.21.1", Loader::Fabric, Some("0.16.0".into())).await.unwrap();
        for tags in [vec!["Forge","1.21","Fabric","1.21.1"],vec!["1.21.1","Fabric","1.21","Forge"]] {
            let file = cf_version(&serde_json::json!({"id":1001, "gameVersions":tags}));
            assert!(cf_supports(&file, &inst));
            let (mc, loader, lv) = cf_update_runtime(&inst, ("1.21".into(), Loader::Forge, Some("1.21-51".into())));
            assert_eq!(mc, "1.21.1"); assert_eq!(loader, Loader::Fabric); assert_eq!(lv.as_deref(), Some("0.16.0"));
            assert_eq!(cf_update_runtime(&inst, (mc, loader, Some("0.16.1".into()))).2.as_deref(),Some("0.16.1"));
        }
        for tags in [vec!["1.21", "Fabric"], vec!["1.21.1","NeoForge"]] {
            assert!(!cf_supports(&cf_version(&serde_json::json!({"gameVersions":tags})), &inst));
        }
    }

    // Only the endpoint is injected: the bulk response parser, identity check
    // and destination planning are the actual import implementation.
    fn local_json(responses: Vec<Value>) -> (String, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let job = std::thread::spawn(move || {
            for response in responses {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream,_)) => break stream,
                        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock && std::time::Instant::now()<deadline =>
                            std::thread::sleep(std::time::Duration::from_millis(5)),
                        Err(e) => panic!("missing local fixture request: {e}"),
                    }
                };
                stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap()==0 || line.trim().is_empty() { break; }
                    if let Some((hdr,val))=line.split_once(':') {
                        if hdr.eq_ignore_ascii_case("content-length") { len=val.trim().parse().unwrap(); }
                    }
                }
                std::io::Read::read_exact(&mut reader, &mut vec![0;len]).unwrap();
                let body=response.to_string();
                write!(stream,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        (base,job)
    }

    #[tokio::test]
    async fn curseforge_bulk_validates_project_file_pairs_before_planning() {
        use serde_json::json;
        let temp=tempfile::tempdir().unwrap();
        let mut state=AppState::default(); state.http=reqwest::Client::builder().no_proxy().build().unwrap();
        for (owner, needed) in [(777,true), (777,false), (888,true)] {
            let manifest=json!({"files":[{"projectID":777,"fileID":1001,"required":needed}]});
            let mut replies=vec![json!({"data":[{"id":1001,"modId":owner,"fileName":"art.zip"}]})];
            if owner==777 { replies.push(json!({"data":[{"id":777,"classId":12}]})); }
            let (base,worker)=local_json(replies);
            let result=cf_manifest_files_at(&state,&manifest,temp.path(),&base,&None).await;
            worker.join().unwrap();
            if owner==777 {
                let (dls, paths)=result.unwrap();
                assert_eq!(dls.len(),1); assert_eq!(paths,vec!["resourcepacks/art.zip"]);
            } else {
                let msg=result.err().expect("required wrong pair must fail").to_string();
                assert!(msg.contains("777") && msg.contains("1001"));
                assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(),0);
            }
        }
        let (base,worker)=local_json(vec![json!({"data":[{"id":1001,"modId":888}]})]);
        let result=cf_manifest_files_at(&state,&json!({"files":[{"projectID":777,"fileID":1001,"required":false}]}),temp.path(),&base,&None).await.unwrap();
        worker.join().unwrap(); assert!(result.0.is_empty() && result.1.is_empty());
    }
}
