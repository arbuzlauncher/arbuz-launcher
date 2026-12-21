//! Установка `.aplug` и архивов `.arbz` (обычный zip с несколькими плагинами).

use crate::error::{err, Res};
use crate::paths;
use crate::plugins::manifest::{self, Manifest};
use crate::plugins::manager::{self, PluginInfo};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_FILES: usize = 5000;
const MAX_PREVIEW_FILE: usize = 140_000;
const MAX_PREVIEW_TOTAL: usize = 420_000;

/// Файл внутри плагина для предпросмотра кода.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewFile {
    pub name: String,
    pub size: u64,
    pub binary: bool,
    pub code: Option<String>,
}

/// Предупреждение о возможностях/рисках плагина до установки.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewWarning {
    pub level: String,
    pub code: String,
    pub message: String,
}

/// Полное превью `.aplug`/`.arbz` до установки: манифест, права, код и риски.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPreview {
    pub path: String,
    pub file_name: String,
    pub size: u64,
    pub sha256: String,
    pub kind: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub api: u32,
    pub permissions: Vec<String>,
    pub hooks: Vec<String>,
    pub files: Vec<PreviewFile>,
    pub warnings: Vec<PreviewWarning>,
    pub network: bool,
    pub obfuscated: bool,
    pub dangerous: bool,
    pub risk: String,
}

fn valid_rel(name: &str) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    if name.is_empty()
        || name.starts_with('/')
        || name.contains(':')
        || name
            .split('/')
            .any(|p| p == ".." || p == "." || p.is_empty())
    {
        return None;
    }
    Some(PathBuf::from(name))
}

pub(super) fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !id.starts_with('.')
}

// A failed preview, decompression or manifest validation never touches the installed tree.
struct Stage(PathBuf);
impl Stage {
    fn new(root: &Path) -> Res<Self> {
        std::fs::create_dir_all(root)?;
        let p = root.join(format!(".arbuz-stage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&p)?;
        Ok(Self(p))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
const INVENTORY: &str = ".arbuz-package.json";
// Kept separate so existing ownership receipts remain readable after an app rollback.
const DATA_ORIGINS: &str = ".arbuz-package-data-v1.json";
// The filename and currently installed entries are not the original pack
// identity after a member was explicitly removed.
const PACK_MEMBERS: &str = ".arbuz-package-members-v1.json";

fn member_entry(root: &Path, entry: &Path) -> Option<String> {
    Some(entry.strip_prefix(root).ok()?.to_str()?.replace('\\', "/"))
}

fn package_data(rel: &Path) -> bool {
    rel.components().any(|c| c.as_os_str() == "data")
}

fn file_sha256(path: &Path) -> Res<String> {
    let mut file = std::fs::File::open(path)?;
    let mut sha = Sha256::new();
    let mut buf = [0; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        sha.update(&buf[..n]);
    }
    Ok(format!("{:x}", sha.finalize()))
}

fn data_origins(root: &Path) -> Res<BTreeMap<String, String>> {
    let file = root.join(DATA_ORIGINS);
    match std::fs::symlink_metadata(&file) {
        Ok(meta) if meta.is_file() => Ok(serde_json::from_slice(&std::fs::read(file)?)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
        _ => err("Некорректная запись о происхождении файлов пакета"),
    }
}

fn write_data_origins(stage: &Path, owned: &[String]) -> Res<()> {
    let mut origins = BTreeMap::new();
    for name in owned {
        let rel = Path::new(name);
        if package_data(rel) {
            origins.insert(name, file_sha256(&stage.join(rel))?);
        }
    }
    if !origins.is_empty() {
        std::fs::write(stage.join(DATA_ORIGINS), serde_json::to_vec(&origins)?)?;
    }
    Ok(())
}

fn is_original_data(path: &Path, name: &str, origins: &BTreeMap<String, String>) -> Res<bool> {
    match origins.get(name) {
        Some(sha) => Ok(*sha == file_sha256(path)?),
        None => Ok(false),
    }
}
fn unpack(path: &Path, dir: &Path) -> Res<Vec<String>> {
    if std::fs::metadata(path)?.len() > MAX_ARCHIVE_BYTES {
        return err("Архив слишком большой");
    }
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
    if zip.len() > MAX_FILES {
        return err("В архиве слишком много файлов");
    }
    let mut files = Vec::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let rel = valid_rel(entry.name())
            .ok_or_else(|| crate::error::AppError::Msg("В архиве небезопасный путь".into()))?;
        if rel.to_string_lossy().len() > 1024
            || rel.components().count() > 16
            || rel.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
                [INVENTORY, DATA_ORIGINS, PACK_MEMBERS, "storage.json"]
                    .iter().any(|reserved| s.eq_ignore_ascii_case(reserved))
            })
        {
            return err("Архив содержит зарезервированный или слишком длинный путь");
        }
        let size = entry.size();
        if size > 64 * 1024 * 1024 || total.saturating_add(size) > MAX_ARCHIVE_BYTES {
            return err("Распакованный архив слишком большой");
        }
        let p = dir.join(&rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p)?;
        if std::io::copy(&mut (&mut entry).take(size + 1), &mut out)? != size {
            return err("Размер файла архива не совпадает");
        }
        total += size;
        files.push(rel.to_string_lossy().replace('\\', "/"));
    }
    Ok(files)
}

/// Preserve user-owned additions, including storage.json; never copy a symlink into new code.
/// On legacy packages there is no inventory: preserve standard SDK state in place and keep
/// the whole previous tree in plugin-backups for any other private data.
fn carry_data(old: &Path, new: &Path) -> Res<()> {
    let known: Option<HashSet<String>> = match std::fs::read(old.join(INVENTORY)) {
        Ok(v) => Some(serde_json::from_slice(&v)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let origins = data_origins(old)?;
    fn walk(
        root: &Path,
        dir: &Path,
        new: &Path,
        known: Option<&HashSet<String>>,
        origins: &BTreeMap<String, String>,
    ) -> Res<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let p = entry.path();
            let t = entry.file_type()?;
            if t.is_dir() {
                walk(root, &p, new, known, origins)?;
                continue;
            }
            if !t.is_file() {
                continue;
            }
            let rel = p.strip_prefix(root).expect("descendant");
            let name = rel.to_string_lossy().replace('\\', "/");
            let storage = rel.file_name().and_then(|f| f.to_str()) == Some("storage.json");
            let in_data = package_data(rel);
            if name == INVENTORY || name == DATA_ORIGINS || name == PACK_MEMBERS {
                continue;
            }
            let recorded = known.is_some_and(|k| k.contains(&name));
            if !storage && !in_data && !known.is_some_and(|k| !k.contains(&name)) {
                continue;
            }
            // Only verified package bytes can be replaced as publisher defaults.
            // Legacy receipts list file names, not original bytes: don't guess.
            if in_data && !storage && recorded && is_original_data(&p, &name, origins)? {
                continue;
            }
            let target = new.join(rel);
            if target.exists() {
                if in_data && recorded && target.is_file() && file_sha256(&target)? == file_sha256(&p)? {
                    continue;
                }
                return err(&format!("Обновление конфликтует с локальным файлом данных: {name}. Сохраните локальную копию отдельно и повторите обновление."));
            }
            if let Some(d) = target.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::copy(p, target)?;
        }
        Ok(())
    }
    walk(old, old, new, known.as_ref(), &origins)
}

fn commit_package(stage: &Stage, dest: &Path, owned: &[String]) -> Res<()> {
    write_data_origins(&stage.0, owned)?;
    std::fs::write(stage.0.join(INVENTORY), serde_json::to_vec(owned)?)?;
    let backup = if dest.exists() {
        if !std::fs::symlink_metadata(dest)?.is_dir() {
            return err("Каталог плагина недоступен");
        }
        carry_data(dest, &stage.0)?;
        let backups = dest
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| crate::error::AppError::Msg("Нет каталога данных".into()))?
            .join(
                if dest
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|p| p == "themes")
                {
                    "theme-backups"
                } else {
                    "plugin-backups"
                },
            );
        std::fs::create_dir_all(&backups)?;
        let save = backups.join(format!(
            "{}-{}",
            dest.file_name().unwrap_or_default().to_string_lossy(),
            uuid::Uuid::new_v4()
        ));
        std::fs::rename(dest, &save)?;
        Some(save)
    } else {
        None
    };
    if let Err(e) = std::fs::rename(&stage.0, dest) {
        if let Some(b) = backup {
            std::fs::rename(&b, dest).map_err(|why| {
                crate::error::AppError::Msg(format!(
                    "Не удалось восстановить {}: {why}",
                    b.display()
                ))
            })?;
        }
        return Err(e.into());
    }
    Ok(())
}

/// Syntax checking a code object does not execute the plugin, its setup or imports.
fn validate_code(source: &str, file: &Path) -> Res<()> {
    use pyo3::prelude::*;
    Python::with_gil(|py| {
        py.import("builtins")?.getattr("compile")?.call1((
            source,
            file.to_string_lossy().as_ref(),
            "exec",
        ))?;
        Ok::<(), PyErr>(())
    })
    .map_err(|e| crate::error::AppError::Msg(format!("Некорректный Python в плагине: {e}")))
}

fn verify_placement(root: &Path, dest: &Path, ids: &[String], pack: bool) -> Res<()> {
    let installed = manager::discover_at(root, false);
    if installed
        .iter()
        .any(|e| ids.contains(&e.manifest.id) && !e.entry.starts_with(dest))
    {
        return err("Плагин с этим id уже установлен из другого каталога");
    }
    if dest.exists() && !dest.join(INVENTORY).is_file() {
        let local: Vec<_> = installed
            .iter()
            .filter(|e| e.entry.starts_with(dest))
            .collect();
        if local.is_empty() || local.iter().any(|e| !ids.contains(&e.manifest.id)) {
            return err("Выбранный каталог уже содержит другие данные");
        }
    }
    if !pack
        && installed
            .iter()
            .any(|e| e.entry.starts_with(dest) && !ids.contains(&e.manifest.id))
    {
        return err("В каталоге установлен другой плагин");
    }
    Ok(())
}

pub fn install_aplug(path: &Path) -> Res<Vec<String>> {
    if std::fs::metadata(path)?.len() > 64 * 1024 * 1024 {
        return err("Плагин слишком большой");
    }
    let source = std::fs::read_to_string(path)?;
    validate_code(&source, path)?;
    let mut m = manifest::from_source(
        &source,
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("plugin"),
    );
    if !safe_id(&m.id) {
        return err("Некорректный id плагина");
    }
    m.entry = "main.aplug".into();
    let root = paths::plugins_dir();
    std::fs::create_dir_all(&root)?;
    let stage = Stage::new(root.parent().unwrap_or(&root))?;
    std::fs::write(stage.0.join("main.aplug"), source)?;
    std::fs::write(stage.0.join("plugin.json"), serde_json::to_vec_pretty(&m)?)?;
    verify_placement(&root, &root.join(&m.id), std::slice::from_ref(&m.id), false)?;
    commit_package(
        &stage,
        &root.join(&m.id),
        &["main.aplug".into(), "plugin.json".into()],
    )?;
    Ok(vec![m.id])
}

/// Reuse the one existing managed archive proved by installed members and
/// its recorded original membership. Old namelist receipts can still prove
/// an intact pack; they cannot identify an already absent member.
fn exact_managed_pack(root: &Path, ids: &[String]) -> Res<Option<PathBuf>> {
    if ids.len() < 2 { return Ok(None); }
    let installed = manager::discover_at(root, false);
    let matching: Vec<_> = installed.iter().filter(|p| ids.contains(&p.manifest.id)).collect();
    if matching.is_empty()
        || ids.iter().any(|id| matching.iter().filter(|p| p.manifest.id == *id).count() > 1)
    {
        return Ok(None);
    }
    let first = &matching[0].entry;
    let Some(top) = first.strip_prefix(root).ok().and_then(|p| p.components().next())
        .and_then(|c| c.as_os_str().to_str()) else { return Ok(None); };
    if !top.starts_with(".arbz-") { return Ok(None); }
    let dest = root.join(top);
    let receipt = dest.join(INVENTORY);
    if !std::fs::symlink_metadata(&receipt).is_ok_and(|m| m.is_file())
        || installed.iter().filter(|p| p.entry.starts_with(&dest)).count() != matching.len()
    {
        return Ok(None);
    }
    let owned: HashSet<String> = serde_json::from_slice(&std::fs::read(receipt)?)?;
    let present: Option<BTreeMap<_, _>> = matching.iter().map(|p| {
        let rel = member_entry(&dest, &p.entry)?;
        owned.contains(&rel).then_some((p.manifest.id.as_str(), rel))
    }).collect();
    let Some(present) = present else { return Ok(None); };
    let member_receipt = dest.join(PACK_MEMBERS);
    match std::fs::symlink_metadata(&member_receipt) {
        Ok(meta) if meta.is_file() && meta.len() <= 4 * 1024 * 1024 => {
            let original: BTreeMap<String, String> = serde_json::from_slice(&std::fs::read(member_receipt)?)?;
            let exact = original.len() == ids.len()
                && ids.iter().all(|id| original.get(id).is_some_and(|entry| owned.contains(entry)))
                && present.iter().all(|(&id, entry)| original.get(id) == Some(entry));
            Ok(exact.then_some(dest))
        }
        Ok(_) => err("Некорректная запись о составе пакета"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound =>
            Ok((present.len() == ids.len()).then_some(dest)),
        Err(e) => Err(e.into()),
    }
}

pub fn install_archive(path: &Path) -> Res<Vec<String>> {
    install_archive_at(path, &paths::plugins_dir())
}
fn install_archive_at(path: &Path, root: &Path) -> Res<Vec<String>> {
    std::fs::create_dir_all(&root)?;
    let stage = Stage::new(root.parent().unwrap_or(root))?;
    let owned = unpack(path, &stage.0)?;
    let found = manager::discover_at(&stage.0, true);
    let mut ids = Vec::new();
    for e in &found {
        validate_code(&std::fs::read_to_string(&e.entry)?, &e.entry)?;
        if !safe_id(&e.manifest.id) || ids.contains(&e.manifest.id) {
            return err("Пустой или повторяющийся id плагина");
        }
        ids.push(e.manifest.id.clone());
    }
    if ids.is_empty() {
        return err("В архиве нет доступного плагина с объявленной точкой входа");
    }
    let dest = if let Some(installed) = exact_managed_pack(root, &ids)? {
        installed
    } else if ids.len() == 1 {
        root.join(&ids[0])
    } else {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("plugins");
        if !safe_id(stem) {
            return err("Некорректное имя пакета");
        }
        root.join(format!(".arbz-{stem}"))
    };
    verify_placement(root, &dest, &ids, ids.len() > 1)?;
    if ids.len() > 1 {
        let members: Option<BTreeMap<_, _>> = found.iter().map(|p| {
            Some((p.manifest.id.as_str(), member_entry(&stage.0, &p.entry)?))
        }).collect();
        let Some(members) = members else { return err("Не удалось записать состав пакета"); };
        std::fs::write(stage.0.join(PACK_MEMBERS), serde_json::to_vec(&members)?)?;
    }
    commit_package(&stage, &dest, &owned)?;
    Ok(ids)
}

/// Ставит `.aplug` или `.arbz` и возвращает обновлённый список плагинов.
pub(crate) static PACKAGE_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn install(path: &Path) -> Res<Vec<PluginInfo>> {
    let _guard = PACKAGE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    // Installation updates this registry too: fail before replacing any
    // package when the user's enabled/disabled preferences are unreadable.
    manager::check_preferences()?;
    let installed: std::collections::HashSet<_> = manager::discover_at(&paths::plugins_dir(), false)
        .into_iter()
        .map(|p| p.manifest.id)
        .collect();
    let ext = path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ids = match ext.as_str() {
        "aplug" => install_aplug(path)?,
        "arbz" => install_archive(path)?,
        _ => return err("Поддерживаются только .aplug и .arbz"),
    };
    // A genuinely new member still defaults to On, including after a prior
    // uninstall. Updating any already installed member preserves its choice.
    for id in ids.iter().filter(|id| !installed.contains(*id)) {
        manager::set_plugin_enabled(id, true)?;
    }
    let all = manager::scan_installed();
    Ok(all.into_iter().filter(|p| ids.contains(&p.id)).collect())
}

// Receipts describe files, never whole directories. Treat additions and
// replacement symlinks/directories as local data instead of following them.
fn owned_regular_file(root: &Path, rel: &Path) -> Res<bool> {
    let mut path = root.to_path_buf();
    let mut parts = rel.components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if parts.peek().is_none() => return Ok(meta.is_file()),
            Ok(meta) if !meta.is_dir() => return Ok(false),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(false)
}

fn uninstall_owned_package(root: &Path, found: &manager::Installed) -> Res<()> {
    let receipt = root.join(INVENTORY);
    if !std::fs::symlink_metadata(&receipt)?.is_file() {
        return err("Не удалось прочитать список файлов плагина");
    }
    let names: Vec<String> = serde_json::from_slice(&std::fs::read(&receipt)?)?;
    let origins = data_origins(root)?;
    let mut owned = HashSet::new();
    for name in names {
        let rel = valid_rel(&name)
            .ok_or_else(|| crate::error::AppError::Msg("Некорректный список файлов плагина".into()))?;
        if owned_regular_file(root, &rel)? {
            let path = root.join(&rel);
            if path == found.entry
                || !package_data(&rel)
                || is_original_data(&path, &name, &origins)?
            {
                owned.insert(path);
            }
        }
    }
    if !owned.contains(&found.entry) {
        return err("Точка входа не найдена в списке файлов плагина");
    }
    owned.insert(receipt.clone());
    let origins_file = root.join(DATA_ORIGINS);
    if owned_regular_file(root, Path::new(DATA_ORIGINS))? {
        owned.insert(origins_file.clone());
    }
    let dirs: HashSet<_> = owned
        .iter()
        .flat_map(|file| file.ancestors().skip(1).take_while(|dir| *dir != root))
        .map(Path::to_path_buf)
        .collect();

    fn has_private_files(dir: &Path, owned: &HashSet<PathBuf>, dirs: &HashSet<PathBuf>) -> Res<bool> {
        for entry in std::fs::read_dir(dir)? {
            let item = entry?;
            let path = item.path();
            if item.file_type()?.is_dir() && dirs.contains(&path) {
                if has_private_files(&path, owned, dirs)? {
                    return Ok(true);
                }
            } else if !owned.contains(&path) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    if has_private_files(root, &owned, &dirs)? {
        // Keep the receipt so future installs recognise these files as local
        // additions. The original boundary prevents private .aplug helpers
        // from being rediscovered after the entry is gone.
        owned.remove(&receipt);
        owned.remove(&origins_file);
        owned.remove(&found.root.join("plugin.json"));
    }

    // Stage only inventoried files, never the private tree. A failed
    // move restores earlier files so the installed entry does not go stale
    // halfway through an ordinary filesystem error.
    let stage = Stage::new(root.parent().and_then(Path::parent).unwrap_or(root))?;
    let mut moves = Vec::new();
    for file in owned {
        let target = stage.0.join(file.strip_prefix(root).expect("inventoried descendant"));
        std::fs::create_dir_all(target.parent().expect("staged parent"))?;
        moves.push((file, target));
    }
    for (index, (file, target)) in moves.iter().enumerate() {
        if let Err(cause) = std::fs::rename(file, target) {
            let mut rollback_failed = false;
            for (file, target) in moves[..index].iter().rev() {
                let unused = std::fs::symlink_metadata(file)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                rollback_failed |= !unused || std::fs::rename(target, file).is_err();
            }
            if rollback_failed {
                let recovery = stage.0.display().to_string();
                std::mem::forget(stage);
                return err(&format!("Не удалось удалить плагин: {cause}; файлы для восстановления: {recovery}"));
            }
            return Err(cause.into());
        }
    }

    let mut dirs: Vec<_> = dirs.into_iter().collect();
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    // Empty directory cleanup is secondary: the plugin is now uninstalled
    // even if a private file or an empty directory must remain.
    for dir in dirs.into_iter().chain(std::iter::once(root.to_path_buf())) {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

/// Удаляет плагин. Если в папке лежит несколько `.aplug`, удаляется только
/// файл этого плагина, чтобы не снести соседей.
pub fn uninstall(id: &str) -> Res<()> {
    let _guard = PACKAGE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if !safe_id(id) {
        return err("Некорректный id плагина");
    }
    uninstall_at(&paths::plugins_dir(), id)
}
fn uninstall_at(root: &Path, id: &str) -> Res<()> {
    let all = manager::discover_at(root, false);
    let found = all
        .iter()
        .find(|f| f.manifest.id == id)
        .ok_or_else(|| crate::error::AppError::Msg("Плагин не найден".into()))?;
    let parent = found
        .entry
        .parent()
        .ok_or_else(|| crate::error::AppError::Msg("Нет пути плагина".into()))?;
    if !parent.canonicalize()?.starts_with(root.canonicalize()?) {
        return err("Плагин находится вне каталога");
    }
    // Never delete the shared root or the enclosing pack. A legacy loose file owns
    // only itself; for a single managed package use its recorded file inventory.
    let top = root.join(id);
    if found.root.starts_with(&top)
        && top.join(INVENTORY).is_file()
        && all.iter().filter(|x| x.entry.starts_with(&top)).count() == 1
    {
        uninstall_owned_package(&top, found)?;
    } else if found.root != root && found.root.join("plugin.json").is_file() {
        std::fs::remove_file(found.entry.as_path())?;
        // Leave the manifest as a boundary: helper .aplug files are not independent plugins.
    } else {
        std::fs::remove_file(&found.entry)?;
    }
    Ok(())
}

/// Устанавливает тему из `.arbtheme` (папка `themes/<id>`).
pub fn install_theme(path: &Path) -> Res<String> {
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("arbtheme"))
    {
        return err("Поддерживаются только .arbtheme");
    }
    let _guard = PACKAGE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let root = paths::themes_dir();
    std::fs::create_dir_all(&root)?;
    let stage = Stage::new(root.parent().unwrap_or(&root))?;
    let owned = unpack(path, &stage.0)?;
    let mut theme: crate::themes::ThemePack =
        serde_json::from_slice(&std::fs::read(stage.0.join("theme.json"))?)?;
    if !safe_id(&theme.id) {
        return err("В теме нет корректного id");
    }
    let id = theme.id.to_ascii_lowercase();
    theme.sanitize(&id);
    crate::themes::validate_staged_css(&theme, &stage.0)?;
    let dest = match crate::themes::installed_dir(&id) {
        Some(dir) => dir,
        None => {
            let p = root.join(&id);
            if p.exists() {
                return err("Каталог темы занят другими данными");
            }
            p
        }
    };
    commit_package(&stage, &dest, &owned)?;
    Ok(id)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn entropy(data: &[u8]) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for &b in data {
        counts[b as usize] += 1;
    }
    let len = data.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / len;
            -p * p.log2()
        })
        .sum()
}

static B64_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"['"][A-Za-z0-9+/]{120,}={0,2}['"]"#).expect("base64 regex"));
static HEX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:\\x[0-9a-fA-F]{2}){8,}").expect("hex regex"));

fn push_warning(warnings: &mut Vec<PreviewWarning>, level: &str, code: &str, message: &str) {
    if warnings.iter().any(|w| w.code == code) {
        return;
    }
    warnings.push(PreviewWarning {
        level: level.to_string(),
        code: code.to_string(),
        message: message.to_string(),
    });
}

/// Эвристики по исходнику: сеть, обфускация, опасные вызовы.
fn analyze_source(src: &str, warnings: &mut Vec<PreviewWarning>) -> (bool, bool, bool) {
    let lower = src.to_ascii_lowercase();
    let network = [
        "arbuz.http", "http.get", "http.post", "requests", "urllib", "socket", "aiohttp",
        "httpx", "websocket", "smtplib", "ftplib", "paramiko", "telnetlib",
    ]
    .iter()
    .any(|p| lower.contains(p));
    let dangerous = [
        "subprocess",
        "os.system",
        "os.popen",
        "ctypes",
        "winreg",
        "powershell",
        "cmd.exe",
        "shutil.rmtree",
    ]
    .iter()
    .any(|p| lower.contains(p));
    let dynamic = [
        "exec(",
        "eval(",
        "compile(",
        "marshal.loads",
        "pickle.loads",
        "zlib.decompress",
        "codecs.decode",
        "bytes.fromhex",
    ]
    .iter()
    .any(|p| lower.contains(p));
    let base64 = B64_RE.is_match(src)
        || lower.contains("b64decode")
        || lower.contains("b64encode")
        || lower.contains("base64.");
    let hexesc = HEX_RE.is_match(src);
    let long_lines = src.lines().any(|l| l.len() > 2000);
    let high_entropy = src.len() > 4000 && entropy(src.as_bytes()) > 6.0;
    let obfuscated = dynamic || base64 || hexesc || long_lines || high_entropy;

    if network {
        push_warning(
            warnings,
            "warn",
            "network",
            "Код обращается к внешним серверам.",
        );
    }
    if dangerous {
        push_warning(
            warnings,
            "danger",
            "dangerous",
            "Код может запускать программы или обращаться к системным API.",
        );
    }
    if dynamic {
        push_warning(
            warnings,
            "danger",
            "exec",
            "Найден динамический код: exec/eval/compile.",
        );
    }
    if base64 {
        push_warning(
            warnings,
            "warn",
            "base64",
            "Найден длинный base64-блок — код может быть скрыт.",
        );
    }
    if hexesc {
        push_warning(
            warnings,
            "warn",
            "hex",
            "Найдены длинные hex-последовательности — возможна обфускация.",
        );
    }
    if long_lines {
        push_warning(
            warnings,
            "warn",
            "long_lines",
            "Очень длинные строки — код может быть минифицирован.",
        );
    }
    if high_entropy {
        push_warning(
            warnings,
            "warn",
            "entropy",
            "Высокая энтропия кода — возможна обфускация.",
        );
    }
    (network, obfuscated, dangerous)
}

fn is_text_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".aplug", ".py", ".json", ".txt", ".md", ".css", ".js", ".ts", ".toml", ".yml", ".yaml",
        ".ini", ".cfg",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn truncate_code(src: &str, max: usize) -> String {
    if src.len() <= max {
        return src.to_string();
    }
    let mut out: String = src.chars().take(max).collect();
    out.push_str("\n\n# … (код обрезан для предпросмотра)");
    out
}

#[allow(clippy::too_many_arguments)]
fn build_preview(
    path: &Path,
    bytes: &[u8],
    kind: &str,
    mut id: String,
    mut name: String,
    mut version: String,
    author: String,
    description: String,
    api: u32,
    mut permissions: Vec<String>,
    mut hooks: Vec<String>,
    files: Vec<PreviewFile>,
    mut warnings: Vec<PreviewWarning>,
    mut network: bool,
    obfuscated: bool,
    dangerous: bool,
) -> PluginPreview {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("plugin");
    if id.is_empty() {
        id = stem.to_string();
    }
    if name.is_empty() {
        name = id.clone();
    }
    if version.is_empty() {
        version = "0.1.0".into();
    }
    permissions.sort();
    permissions.dedup();
    hooks.sort();
    hooks.dedup();
    if permissions.iter().any(|p| p == "network") {
        network = true;
        push_warning(
            &mut warnings,
            "warn",
            "network_permission",
            "Запрошено право network — плагин может ходить в сеть.",
        );
    }
    if permissions.iter().any(|p| p == "fs") {
        push_warning(
            &mut warnings,
            "info",
            "fs_permission",
            "Запрошено право fs — плагин может читать и писать файлы.",
        );
    }
    if !permissions.is_empty() {
        push_warning(
            &mut warnings,
            "info",
            "permissions",
            &format!("Плагин запрашивает права: {}.", permissions.join(", ")),
        );
    }
    if !hooks.is_empty() {
        push_warning(
            &mut warnings,
            "info",
            "hooks",
            &format!("Плагин подписывается на хуки: {}.", hooks.join(", ")),
        );
    }
    if author.trim().is_empty() {
        push_warning(
            &mut warnings,
            "warn",
            "author_missing",
            "Автор плагина не указан.",
        );
    }
    if api > 1 {
        push_warning(
            &mut warnings,
            "info",
            "api_version",
            &format!("Плагин написан для API {api}, лаунчер поддерживает API 1."),
        );
    }
    if files.iter().any(|f| f.binary) {
        push_warning(
            &mut warnings,
            "warn",
            "binary_files",
            "В плагине есть бинарные файлы — их содержимое не показано.",
        );
    }
    let risk = if dangerous || obfuscated {
        "high"
    } else if network || permissions.iter().any(|p| p == "fs") {
        "medium"
    } else {
        "low"
    };
    PluginPreview {
        path: path.to_string_lossy().to_string(),
        file_name: path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("plugin")
            .to_string(),
        size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
        kind: kind.to_string(),
        id,
        name,
        version,
        author,
        description,
        api,
        permissions,
        hooks,
        files,
        warnings,
        network,
        obfuscated,
        dangerous,
        risk: risk.to_string(),
    }
}

/// Превью `.aplug`: манифест, права, исходник и эвристики.
pub fn inspect_aplug(path: &Path) -> Res<PluginPreview> {
    let bytes = std::fs::read(path)?;
    let source = String::from_utf8_lossy(&bytes).to_string();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("plugin");
    let m = manifest::from_source(&source, stem);
    let mut warnings = Vec::new();
    let (network, obfuscated, dangerous) = analyze_source(&source, &mut warnings);
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("main.aplug")
        .to_string();
    let files = vec![PreviewFile {
        name: file_name,
        size: bytes.len() as u64,
        binary: false,
        code: Some(truncate_code(&source, MAX_PREVIEW_FILE)),
    }];
    Ok(build_preview(
        path,
        &bytes,
        "aplug",
        m.id,
        m.name,
        m.version,
        m.author,
        m.description,
        m.api,
        m.permissions,
        m.hooks,
        files,
        warnings,
        network,
        obfuscated,
        dangerous,
    ))
}

/// Превью `.arbz`: все `.aplug`, манифесты и текстовые файлы.
pub fn inspect_archive(path: &Path) -> Res<PluginPreview> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_ARCHIVE_BYTES {
        return err("Архив слишком большой (максимум 256 МБ)");
    }
    let bytes = std::fs::read(path)?;
    let file = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| crate::error::AppError::Msg(format!("Не удалось открыть архив: {e}")))?;
    if zip.len() > MAX_FILES {
        return err("В архиве слишком много файлов");
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin-pack");
    let mut warnings = Vec::new();
    let mut files = Vec::new();
    let mut permissions = Vec::new();
    let mut hooks = Vec::new();
    let mut id = String::new();
    let mut name = String::new();
    let mut version = String::new();
    let mut author = String::new();
    let mut description = String::new();
    let mut api = 1u32;
    let mut network = false;
    let mut obfuscated = false;
    let mut dangerous = false;
    let mut total_code = 0usize;
    let mut aplugs = 0usize;

    for i in 0..zip.len() {
        let entry = zip
            .by_index(i)
            .map_err(|e| crate::error::AppError::Msg(format!("Ошибка архива: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        let entry_name = entry.name().to_string();
        let size = entry.size();
        let mut buf = Vec::new();
        entry
            .take(2 * 1024 * 1024)
            .read_to_end(&mut buf)
            .map_err(|e| crate::error::AppError::Msg(format!("Ошибка чтения архива: {e}")))?;
        let text = is_text_name(&entry_name);
        if text {
            let src = String::from_utf8_lossy(&buf).to_string();
            let (n, o, d) = analyze_source(&src, &mut warnings);
            network |= n;
            obfuscated |= o;
            dangerous |= d;
            if entry_name.ends_with(".aplug") {
                aplugs += 1;
                let m = manifest::from_source(&src, stem);
                if id.is_empty() {
                    id = m.id;
                }
                if name.is_empty() {
                    name = m.name;
                }
                if version.is_empty() {
                    version = m.version;
                }
                if author.is_empty() {
                    author = m.author;
                }
                if description.is_empty() {
                    description = m.description;
                }
                api = api.max(m.api);
                permissions.extend(m.permissions);
                hooks.extend(m.hooks);
            } else if entry_name.ends_with("plugin.json") {
                if let Ok(m) = serde_json::from_slice::<Manifest>(&buf) {
                    if id.is_empty() {
                        id = m.id;
                    }
                    if name.is_empty() {
                        name = m.name;
                    }
                    if version.is_empty() {
                        version = m.version;
                    }
                    if author.is_empty() {
                        author = m.author;
                    }
                    if description.is_empty() {
                        description = m.description;
                    }
                    api = api.max(m.api);
                    permissions.extend(m.permissions);
                    hooks.extend(m.hooks);
                }
            }
            let remaining = MAX_PREVIEW_TOTAL.saturating_sub(total_code);
            let code = if remaining > 0 {
                let part = truncate_code(&src, MAX_PREVIEW_FILE.min(remaining));
                total_code += part.len();
                Some(part)
            } else {
                None
            };
            files.push(PreviewFile {
                name: entry_name,
                size,
                binary: false,
                code,
            });
        } else {
            files.push(PreviewFile {
                name: entry_name,
                size,
                binary: true,
                code: None,
            });
        }
    }
    let preview_stage = Stage::new(&std::env::temp_dir())?;
    unpack(path, &preview_stage.0)?;
    let declared = manager::discover_at(&preview_stage.0, true);
    if let Some(first) = declared.first() {
        let m = &first.manifest;
        id = m.id.clone();
        name = m.name.clone();
        version = m.version.clone();
        author = m.author.clone();
        description = m.description.clone();
        api = m.api;
        permissions = declared
            .iter()
            .flat_map(|x| x.manifest.permissions.clone())
            .collect();
        hooks = declared
            .iter()
            .flat_map(|x| x.manifest.hooks.clone())
            .collect();
    }
    let _ = aplugs;
    let aplugs = declared.len();
    if aplugs == 0 {
        dangerous = true;
        push_warning(
            &mut warnings,
            "danger",
            "no_plugins",
            "В архиве нет ни одного файла .aplug.",
        );
    }
    Ok(build_preview(
        path,
        &bytes,
        "arbz",
        id,
        name,
        version,
        author,
        description,
        api,
        permissions,
        hooks,
        files,
        warnings,
        network,
        obfuscated,
        dangerous,
    ))
}

/// Превью плагина до установки.
pub fn inspect(path: &Path) -> Res<PluginPreview> {
    if !path.is_file() {
        return err("Файл плагина не найден");
    }
    let ext = path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "aplug" => inspect_aplug(path),
        "arbz" => inspect_archive(path),
        _ => err("Поддерживаются только .aplug и .arbz"),
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn inspects_inline_aplug() {
        let src = r#"# arbuz-plugin: {"id":"test.inline","name":"Inline","version":"1.0.0","author":"Test","description":"Inline test","api":1,"permissions":["ui"],"hooks":["panel.test.render"]}

PANEL_ID = "test"

def render(payload):
    return {"html": "<p>hi</p>"}
"#;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("arbuz-inline-{stamp}.aplug"));
        std::fs::write(&path, src).unwrap();
        let p = inspect(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(p.id, "test.inline");
        assert!(p.permissions.contains(&"ui".to_string()));
        assert!(p.files.iter().any(|f| {
            f.code
                .as_deref()
                .map(|c| c.contains("PANEL_ID"))
                .unwrap_or(false)
        }));
        assert_eq!(p.sha256.len(), 64);
        assert!(!p.dangerous);
        assert_eq!(p.risk, "low");
    }
}

#[cfg(test)]
mod lifecycle_regressions {
    use super::*;

    fn archive(path: &Path, members: &[(&str, &str)]) {
        let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (k, v) in members {
            w.start_file(*k, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(v.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }
    const META: &str = r#"{"id":"demo","name":"Demo","entry":"src/start.aplug"}"#;
    const SOURCE: &str = r#"# arbuz-plugin: {"id":"ignored-source-id"}
value=1
"#;
    #[test]
    fn declared_entry_is_consistent_and_reinstall_preserves_data() {
        let tmp = Stage::new(&std::env::temp_dir()).unwrap();
        let root = tmp.0.join("plugins");
        let file = tmp.0.join("demo.arbz");
        // Source and an unused helper precede the manifest in the ZIP on purpose.
        archive(
            &file,
            &[
                ("helper.aplug", SOURCE),
                ("src/start.aplug", SOURCE),
                ("plugin.json", META),
            ],
        );
        assert_eq!(inspect_archive(&file).unwrap().id, "demo");
        assert_eq!(install_archive_at(&file, &root).unwrap(), ["demo"]);
        let found = manager::discover_at(&root, false);
        assert_eq!(found.len(), 1);
        assert!(found[0].entry.ends_with("src/start.aplug"));
        let state = root.join("demo/storage.json");
        std::fs::write(&state, "saved").unwrap();
        std::fs::write(root.join("demo/custom.bin"), "data").unwrap();
        archive(&file, &[("plugin.json", META)]);
        assert!(install_archive_at(&file, &root).is_err());
        assert!(found[0].entry.is_file());
        assert_eq!(std::fs::read_to_string(&state).unwrap(), "saved");
        archive(&file, &[("plugin.json", META), ("src/start.aplug", SOURCE)]);
        install_archive_at(&file, &root).unwrap();
        assert_eq!(std::fs::read_to_string(state).unwrap(), "saved");
        assert_eq!(
            std::fs::read_to_string(root.join("demo/custom.bin")).unwrap(),
            "data"
        );
        assert!(!root.join("demo/helper.aplug").exists());
    }
    #[test]
    fn update_rejects_bad_source_and_will_not_replace_another_plugin() {
        let tmp = Stage::new(&std::env::temp_dir()).unwrap();
        let root = tmp.0.join("plugins");
        let file = tmp.0.join("demo.arbz");
        archive(&file, &[("plugin.json", META), ("src/start.aplug", SOURCE)]);
        install_archive_at(&file, &root).unwrap();
        let old = root.join("demo/src/start.aplug");
        archive(
            &file,
            &[
                ("plugin.json", META),
                ("src/start.aplug", "not_a_function("),
            ],
        );
        assert!(install_archive_at(&file, &root).is_err());
        assert_eq!(std::fs::read_to_string(&old).unwrap(), SOURCE);
        std::fs::write(
            root.join("elsewhere.aplug"),
            r#"# arbuz-plugin: {"id":"another"}"#,
        )
        .unwrap();
        archive(
            &file,
            &[
                (
                    "plugin.json",
                    r#"{"id":"another","entry":"src/start.aplug"}"#,
                ),
                ("src/start.aplug", SOURCE),
            ],
        );
        assert!(install_archive_at(&file, &root).is_err());
        assert!(root.join("elsewhere.aplug").exists());
        assert!(!root.join("another").exists());
    }
    #[test]
    fn removing_one_loose_plugin_never_removes_the_root_or_neighbor() {
        let tmp = Stage::new(&std::env::temp_dir()).unwrap();
        std::fs::write(tmp.0.join("one.aplug"), r#"# arbuz-plugin: {"id":"one"}"#).unwrap();
        std::fs::create_dir(tmp.0.join("other")).unwrap();
        std::fs::write(tmp.0.join("other/state.json"), "preserved").unwrap();
        uninstall_at(&tmp.0, "one").unwrap();
        assert!(!tmp.0.join("one.aplug").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.0.join("other/state.json")).unwrap(),
            "preserved"
        );
    }
}

#[cfg(test)]
mod package_lifecycle {
    use super::*;
    use std::fs;

    // Data-root and Python plugin state are process-global. Each fixture uses
    // the real public install/uninstall path with a private temporary root.
    fn isolated(name: &str) -> bool {
        if std::env::var("ARBUZ_TEST_PACKAGE_LIFECYCLE").as_deref() == Ok(name) {
            return false;
        }
        let tmp = tempfile::tempdir().unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("plugins::install::package_lifecycle::{name}"),
                "--nocapture",
            ])
            .env("ARBUZ_TEST_PACKAGE_LIFECYCLE", name)
            .env("ARBUZ_DATA_DIR", tmp.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        true
    }

    fn archive(path: &Path, members: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (name, bytes) in members {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn removing_a_theme_archives_current_bytes_and_keeps_other_themes() {
        if isolated("removing_a_theme_archives_current_bytes_and_keeps_other_themes") { return; }
        let path = paths::root().join("mint-local.arbtheme");
        archive(&path, &[("theme.json", br##"{"id":"mint-local","name":"Mint fixture","css":"#win{--fixture:old;}"}"##)]);
        assert_eq!(install_theme(&path).unwrap(), "mint-local");
        let live = paths::themes_dir().join("mint-local");
        let note = live.join("draft.txt");
        fs::write(&note, "earlier draft").unwrap();
        archive(&path, &[("theme.json", br##"{"id":"mint-local","name":"Mint fixture 2","css":"#win{--fixture:new;}"}"##)]);
        install_theme(&path).unwrap();
        assert_eq!(fs::read_to_string(&note).unwrap(), "earlier draft");
        fs::write(&note, "latest personal draft").unwrap();
        let unrelated = paths::themes_dir().join("separate.txt");
        fs::write(&unrelated, "outside").unwrap();

        let saved = crate::themes::remove("mint-local").unwrap();
        assert!(saved.starts_with(paths::root().join("theme-backups")));
        assert!(!live.exists());
        assert!(crate::themes::load("mint-local").is_err());
        assert_eq!(fs::read_to_string(saved.join("draft.txt")).unwrap(), "latest personal draft");
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "outside");
        assert!(saved.join("theme.json").is_file());
    }

    #[test]
    fn updating_a_pack_preserves_each_existing_members_preference() {
        if isolated("updating_a_pack_preserves_each_existing_members_preference") {
            return;
        }
        let path = paths::root().join("fixtures.arbz");
        let v1: &[(&str, &[u8])] = &[
            ("alpha.aplug", b"# arbuz-plugin: {\"id\":\"alpha\",\"version\":\"1\"}\nvalue = 1"),
            ("beta.aplug", b"# arbuz-plugin: {\"id\":\"beta\",\"version\":\"1\"}\nvalue = 1"),
        ];
        archive(&path, v1);
        install(&path).unwrap();
        manager::set_plugin_enabled("alpha", false).unwrap();
        manager::set_plugin_enabled("gamma", false).unwrap(); // stale preference from absent package
        manager::try_reload(true).unwrap();
        assert!(!manager::is_loaded("alpha") && manager::is_loaded("beta"));

        archive(&path, &[
            ("alpha.aplug", b"# arbuz-plugin: {\"id\":\"alpha\",\"version\":\"2\"}\nvalue = 2"),
            ("beta.aplug", b"# arbuz-plugin: {\"id\":\"beta\",\"version\":\"2\"}\nvalue = 2"),
            ("gamma.aplug", b"# arbuz-plugin: {\"id\":\"gamma\",\"version\":\"1\"}\nvalue = 1"),
        ]);
        let list = install(&path).unwrap();
        let alpha = list.iter().find(|p| p.id == "alpha").unwrap();
        assert_eq!(alpha.version, "2");
        assert!(!alpha.enabled);
        manager::try_reload(true).unwrap();
        assert!(!manager::is_loaded("alpha") && manager::is_loaded("beta") && manager::is_loaded("gamma"));
        let preferences: Vec<String> = serde_json::from_slice(
            &fs::read(paths::plugins_dir().join(".disabled.json")).unwrap(),
        ).unwrap();
        assert_eq!(preferences, ["alpha"]);
    }

    #[test]
    fn uninstall_keeps_local_files_even_in_a_single_managed_package() {
        if isolated("uninstall_keeps_local_files_even_in_a_single_managed_package") {
            return;
        }
        let path = paths::root().join("fixture.arbz");
        archive(&path, &[
            ("plugin.json", br#"{"id":"fixture","entry":"src/main.aplug"}"#),
            ("src/main.aplug", b"value = 1"),
            ("assets/example.txt", b"managed asset"),
        ]);
        install(&path).unwrap();
        let dest = paths::plugins_dir().join("fixture");
        let sibling = paths::plugins_dir().join("sibling.aplug");
        fs::write(&sibling, b"value = 1").unwrap();
        fs::write(dest.join("notes.txt"), b"user note").unwrap();
        fs::write(dest.join("src/user.aplug"), b"# helper notes\nvalue = 3").unwrap();
        fs::create_dir(dest.join("private")).unwrap();
        fs::write(dest.join("private/storage.json"), b"local storage").unwrap();
        uninstall("fixture").unwrap();

        assert!(!dest.join("src/main.aplug").exists());
        assert!(!dest.join("assets").exists());
        assert_eq!(fs::read(dest.join("notes.txt")).unwrap(), b"user note");
        assert_eq!(fs::read(dest.join("src/user.aplug")).unwrap(), b"# helper notes\nvalue = 3");
        assert_eq!(fs::read(dest.join("private/storage.json")).unwrap(), b"local storage");
        assert_eq!(fs::read(&sibling).unwrap(), b"value = 1");
        assert_eq!(
            manager::discover_at(&paths::plugins_dir(), false)
                .into_iter().map(|p| p.manifest.id).collect::<Vec<_>>(),
            ["sibling"],
        );
        install(&path).unwrap();
        assert_eq!(fs::read(dest.join("notes.txt")).unwrap(), b"user note");

        let clean = paths::root().join("empty.aplug");
        fs::write(&clean, b"value = 2").unwrap();
        install(&clean).unwrap();
        uninstall("empty").unwrap();
        assert!(!paths::plugins_dir().join("empty").exists());
    }

    #[test]
    fn broken_theme_stylesheet_never_displaces_the_live_theme() {
        if isolated("broken_theme_stylesheet_never_displaces_the_live_theme") {
            return;
        }
        let path = paths::root().join("fixture.arbtheme");
        let first = br#"{"id":"mint","name":"Mint v1","css":"styles/theme.css"}"#;
        let old = b"#win{--fixture:old;}";
        archive(&path, &[("theme.json", first), ("styles/theme.css", old)]);
        assert_eq!(install_theme(&path).unwrap(), "mint");

        let next = br#"{"id":"mint","name":"Mint v2","css":"styles/theme.css"}"#;
        let oversized = vec![b'X'; 100_001];
        let invalid: &[&[(&str, &[u8])]] = &[
            &[("theme.json", next)],
            &[("theme.json", next), ("styles/theme.css", &[0xff])],
            &[("theme.json", next), ("styles/theme.css", &oversized)],
            &[("theme.json", next), ("styles/theme.css/readme.txt", b"not CSS")],
        ];
        for members in invalid {
            archive(&path, members);
            assert!(install_theme(&path).is_err());
            let (theme, css) = crate::themes::load("mint").unwrap();
            assert_eq!(theme.name, "Mint v1");
            assert_eq!(css.as_bytes(), old);
            assert!(!paths::root().join("theme-backups").exists());
        }

        archive(&path, &[("theme.json", next), ("styles/theme.css", b"#win{--fixture:new;}")]);
        assert_eq!(install_theme(&path).unwrap(), "mint");
        let (theme, css) = crate::themes::load("mint").unwrap();
        assert_eq!(theme.name, "Mint v2");
        assert!(css.contains("--fixture:new"));

        for (manifest, expected) in [
            (br#"{"id":"plain","css":""}"#.as_slice(), ""),
            (br##"{"id":"plain","css":"#win{--inline:1;}"}"##.as_slice(), "#win{--inline:1;}"),
        ] {
            archive(&path, &[("theme.json", manifest)]);
            assert_eq!(install_theme(&path).unwrap(), "plain");
            assert_eq!(crate::themes::load("plain").unwrap().1, expected);
        }
    }
}

#[cfg(test)]
mod archive_update_regressions {
    use super::*;
    use std::{fs, io::Write};

    fn zip(path: &Path, entries: &[(&str, &str)]) {
        let mut out = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, value) in entries {
            out.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            out.write_all(value.as_bytes()).unwrap();
        }
        out.finish().unwrap();
    }
    const ALPHA_V1: &str = "# arbuz-plugin: {\"id\":\"fixture-alpha\",\"name\":\"Fixture A\",\"version\":\"1\"}\nvalue=1\n";
    const BETA_V1: &str = "# arbuz-plugin: {\"id\":\"fixture-beta\",\"name\":\"Fixture B\",\"version\":\"1\"}\nvalue=1\n";
    const ALPHA_V2: &str = "# arbuz-plugin: {\"id\":\"fixture-alpha\",\"name\":\"Fixture A\",\"version\":\"2\"}\nvalue=2\n";
    const BETA_V2: &str = "# arbuz-plugin: {\"id\":\"fixture-beta\",\"name\":\"Fixture B\",\"version\":\"2\"}\nvalue=2\n";

    #[test]
    fn versioned_pack_updates_in_place_and_refuses_mixed_owners() {
        let tmp = tempfile::tempdir().unwrap();
        let base=tmp.path();
        let root=base.join("plugins");
        let v1=base.join("AddonPack-1.0.arbz");
        let v2=base.join("AddonPack-2.0.arbz");
        zip(&v1,&[("alpha.aplug",ALPHA_V1),("beta.aplug",BETA_V1)]);
        assert_eq!(install_archive_at(&v1,&root).unwrap().len(),2);
        zip(&v2,&[("alpha.aplug",ALPHA_V2),("beta.aplug",BETA_V2)]);
        let old_dir = root.join(".arbz-AddonPack-1.0");
        fs::write(old_dir.join("note.txt"), "keep local").unwrap();
        // Renamed package can update only its uniquely matching installed group.
        assert_eq!(install_archive_at(&v2,&root).unwrap().len(),2);
        let installed=manager::discover_at(&root,false);
        assert_eq!(installed.len(),2);
        assert!(installed.iter().all(|i|i.manifest.version=="2" && i.entry.starts_with(&old_dir)));
        assert_eq!(fs::read_to_string(old_dir.join("note.txt")).unwrap(), "keep local");
        assert!(!root.join(".arbz-AddonPack-2.0").exists());

        let gamma = "# arbuz-plugin: {\"id\":\"fixture-gamma\"}\nvalue=1\n";
        let solo = base.join("gamma.arbz");
        zip(&solo,&[("gamma.aplug",gamma)]);
        install_archive_at(&solo,&root).unwrap();
        let mixed = base.join("mixed.arbz");
        zip(&mixed,&[("alpha.aplug",ALPHA_V2),("gamma.aplug",gamma)]);
        let e=install_archive_at(&mixed,&root).unwrap_err().to_string();
        assert!(e.contains("уже установлен из другого каталога"),"{e}");
        assert_eq!(manager::discover_at(&root,false).len(),3);
        assert_eq!(fs::read_to_string(old_dir.join("note.txt")).unwrap(),"keep local");
    }

    #[test]
    fn renamed_managed_archive_restores_a_deliberately_removed_member() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("plugins");
        let v1 = tmp.path().join("ThePack-1.arbz");
        let v2 = tmp.path().join("ThePack-2.arbz");
        zip(&v1, &[("alpha.aplug", ALPHA_V1), ("beta.aplug", BETA_V1)]);
        zip(&v2, &[("alpha.aplug", ALPHA_V2), ("beta.aplug", BETA_V2)]);
        assert_eq!(install_archive_at(&v1, &root).unwrap().len(), 2);
        let installed_dir = root.join(".arbz-ThePack-1");
        fs::write(installed_dir.join("my-local-notes.txt"), "preserve").unwrap();
        uninstall_at(&root, "fixture-beta").unwrap();
        assert_eq!(manager::discover_at(&root, false).len(), 1);
        assert!(installed_dir.join(PACK_MEMBERS).is_file());

        let mixed = tmp.path().join("OtherPack.arbz");
        zip(&mixed, &[("alpha.aplug", ALPHA_V2), ("extra.aplug", concat!(r#"# arbuz-plugin: {"id":"not-a-member"}"#, "\npass\n"))]);
        assert!(install_archive_at(&mixed, &root).is_err());
        assert_eq!(manager::discover_at(&root, false).len(), 1);

        assert_eq!(install_archive_at(&v2, &root).unwrap().len(), 2);
        assert!(manager::discover_at(&root, false).iter().all(|member| {
            member.entry.starts_with(&installed_dir) && member.manifest.version == "2"
        }));
        assert!(!root.join(".arbz-ThePack-2").exists());
        assert_eq!(fs::read_to_string(installed_dir.join("my-local-notes.txt")).unwrap(), "preserve");
    }

    #[test]
    fn verified_package_defaults_can_update_but_edits_and_legacy_data_are_preserved() {
        let tmp=tempfile::tempdir().unwrap();
        let base=tmp.path();
        let root=base.join("plugins");
        let pack=base.join("demo.arbz");
        zip(&pack,&[("alpha.aplug",ALPHA_V1),("data/defaults.json","{\"revision\":1}")]);
        install_archive_at(&pack,&root).unwrap();
        let dest=root.join("fixture-alpha");
        let old=dest.join("data/defaults.json");
        let owned: Vec<String>=serde_json::from_slice(&fs::read(dest.join(INVENTORY)).unwrap()).unwrap();
        assert!(owned.iter().any(|v|v=="data/defaults.json"));
        fs::write(dest.join("data/user-note.txt"),"independent user bytes").unwrap();
        zip(&pack,&[("alpha.aplug",ALPHA_V2),("data/defaults.json","{\"revision\":2}")]);
        assert_eq!(install_archive_at(&pack,&root).unwrap(),["fixture-alpha"]);
        assert_eq!(fs::read_to_string(&old).unwrap(),"{\"revision\":2}");
        assert_eq!(fs::read_to_string(dest.join("data/user-note.txt")).unwrap(),"independent user bytes");
        assert_eq!(manager::discover_at(&root,false)[0].manifest.version,"2");

        // A modified original is private. A missing digest is not ownership evidence either.
        for legacy in [false, true] {
            let original = if legacy { "{\"revision\":2}" } else { "{\"local edit\":true}" };
            fs::write(&old,original).unwrap();
            if legacy { fs::remove_file(dest.join(DATA_ORIGINS)).unwrap(); }
            zip(&pack,&[("alpha.aplug",ALPHA_V1),("data/defaults.json","{\"new defaults\":true}")]);
            let e=install_archive_at(&pack,&root).unwrap_err().to_string();
            assert!(e.contains("data/defaults.json"),"{e}");
            assert_eq!(fs::read_to_string(&old).unwrap(),original);
            assert_eq!(fs::read_to_string(dest.join("data/user-note.txt")).unwrap(),"independent user bytes");
            assert_eq!(manager::discover_at(&root,false)[0].manifest.version,"2");
        }
        // Identical publisher bytes establish a digest without clobbering older data.
        zip(&pack,&[("alpha.aplug",ALPHA_V2),("data/defaults.json","{\"revision\":2}")]);
        install_archive_at(&pack,&root).unwrap();
        assert!(dest.join(DATA_ORIGINS).exists());
        fs::write(&old,"local edit before uninstall").unwrap();
        uninstall_at(&root,"fixture-alpha").unwrap();
        assert!(manager::discover_at(&root,false).is_empty());
        assert_eq!(fs::read_to_string(&old).unwrap(),"local edit before uninstall");
        assert_eq!(fs::read_to_string(dest.join("data/user-note.txt")).unwrap(),"independent user bytes");
    }
}
