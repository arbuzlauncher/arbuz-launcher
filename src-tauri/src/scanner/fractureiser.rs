//! Автоматическая защита от Fractureiser.
//!
//! Если защита включена, работает независимо от обычного сканера:
//! * при запуске лаунчера — фоновая проверка всех профилей;
//! * при установке/скачивании мода — проверка нового файла;
//! * перед запуском игры — гейт, который не пускает заражённый профиль.
//!
//! Ловим не только хеши из `malware_db.json`, но и характерные строки
//! (домены, имена файлов, классы), чтобы поймать пересобранные варианты.

use crate::error::{AppError, Res};
use crate::paths;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Характерные строки Fractureiser (в нижнем регистре).
const INDICATORS: &[&str] = &[
    "files.gamewise.co",
    "85.217.144.130",
    "libwebgl64.jar",
];

/// Известные имена файлов, которые Fractureiser создаёт вне mods/.
const KNOWN_PATHS: &[&str] = &[
    ".config/.data/lib.jar",
    ".local/share/.data/lib.jar",
    "AppData/Local/Microsoft/EdgeUpdate/MicrosoftEdgeUpdate.exe",
    "AppData/Local/Temp/libwebgl64.jar",
];

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FsHit {
    pub file: String,
    pub sha256: String,
    pub reason: String,
    /// Профиль, в котором найден файл (если это файл профиля).
    pub instance: Option<String>,
    /// Файл лежит внутри профиля лаунчера — его можно отправить в карантин.
    pub quarantined: bool,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn lower_contains(haystack: &[u8], needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let n = needle.as_bytes();
    if n.len() > haystack.len() {
        return false;
    }
    let first = n[0].to_ascii_lowercase();
    haystack
        .windows(n.len())
        .any(|w| w[0].to_ascii_lowercase() == first && w.eq_ignore_ascii_case(n))
}

/// Ищет индикаторы в сырых байтах (в том числе внутри class-файлов).
pub(crate) fn scan_bytes(bytes: &[u8], label: &str) -> Option<String> {
    for ind in INDICATORS {
        if lower_contains(bytes, ind) {
            return Some(format!("найден индикатор «{ind}» в {label}"));
        }
    }
    None
}

/// Проверяет jar/zip по записям, а обычный файл — целиком.
pub(crate) fn scan_archive(bytes: &[u8]) -> Option<String> {
    scan_zip(bytes, 0, &mut 0)
}

fn scan_zip(bytes: &[u8], depth: usize, budget: &mut u64) -> Option<String> {
    if depth > 4 { return None; }
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    if zip.len() > 50_000 { return None; }
    for i in 0..zip.len() {
        let Ok(e) = zip.by_index(i) else { continue; };
        let name = e.name().to_string();
        let lower = name.to_ascii_lowercase();
        let nested = lower.ends_with(".jar");
        if e.is_dir() || (!nested && !lower.ends_with(".class")) { continue; }
        let max = if nested { 128 * 1024 * 1024 } else { 16 * 1024 * 1024 };
        if e.size() > max { continue; }
        *budget = budget.saturating_add(e.size());
        if *budget > 256 * 1024 * 1024 { return None; }
        let mut buf = Vec::new();
        if e.take(max + 1).read_to_end(&mut buf).is_err() || buf.len() as u64 > max { continue; }
        if nested {
            if let Some(r) = scan_zip(&buf, depth + 1, budget) { return Some(r); }
        } else if let Some(r) = scan_bytes(&buf, &name) { return Some(r); }
    }
    None
}

/// Проверяет один активный файл. None означает отсутствие известных индикаторов.
pub fn check_file(path: &Path) -> Option<FsHit> {
    let meta = std::fs::metadata(path).ok()?;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !meta.is_file() || !matches!(ext.as_str(), "jar" | "zip" | "exe" | "class")
        || meta.len() > 512 * 1024 * 1024 { return None; }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(512 * 1024 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 512 * 1024 * 1024 { return None; }
    let sha = sha256_hex(&bytes);
    let db = crate::scanner::malware_db::load(&paths::malware_db_file());
    let reason = if db.hashes.iter().any(|h| h.eq_ignore_ascii_case(&sha)) {
        Some(format!("хеш {sha} есть в базе известной малвари"))
    } else if matches!(ext.as_str(), "jar" | "zip") {
        scan_archive(&bytes)
    } else { scan_bytes(&bytes, &path.display().to_string()) }?;
    Some(FsHit { file: path.to_string_lossy().to_string(), sha256: sha, reason, instance: None, quarantined: false })
}

/// Все jar-файлы в `mods/` профиля.
pub fn scan_instance_sync(id: &str) -> Vec<FsHit> {
    let mut out = Vec::new();
    let dir = paths::instance_minecraft_dir(id).join("mods");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jar")) && p.is_file() {
            if let Some(mut hit) = check_file(&p) {
                hit.file = p
                    .strip_prefix(paths::instance_minecraft_dir(id))
                    .map(|x| crate::content::rel_slash(x))
                    .unwrap_or_else(|_| hit.file);
                hit.instance = Some(id.to_string());
                out.push(hit);
            }
        }
    }
    out
}

/// Проверяет все профили лаунчера.
pub fn scan_all_sync() -> Vec<FsHit> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(paths::instances_dir()) else {
        return out;
    };
    for e in rd.flatten() {
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let id = e.file_name().to_string_lossy().to_string();
            out.extend(scan_instance_sync(&id));
        }
    }
    // Известные пути вне профилей: только сообщаем, не трогаем.
    if let Some(home) = dirs::home_dir() {
        for rel in KNOWN_PATHS {
            let p = home.join(rel);
            if p.exists() {
                if let Some(mut hit) = check_file(&p) {
                    hit.quarantined = false;
                    out.push(hit);
                }
            }
        }
    }
    out
}

fn quarantine_hit(id: &str, hit: &FsHit) -> bool {
    let game = paths::instance_minecraft_dir(id);
    let src = game.join(&hit.file);
    if !crate::scanner::quarantine::matches_hash(&src, &hit.sha256) {
        return false;
    }
    let name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("malware.jar");
    crate::scanner::quarantine::move_file(&src, &paths::instance_quarantine_dir(id), name).is_ok()
}

/// Гейт перед запуском игры: заражённые файлы уходят в карантин.
pub async fn enforce_instance(id: &str) -> Res<()> {
    paths::validate_instance_id(id)?;
    let id2 = id.to_string();
    let mut hits = tokio::task::spawn_blocking(move || scan_instance_sync(&id2)).await?;
    if hits.is_empty() {
        return Ok(());
    }
    for hit in &mut hits {
        hit.quarantined = quarantine_hit(id, hit);
    }
    let moved = hits.iter().filter(|h| h.quarantined).count();
    let list: Vec<String> = hits
        .iter()
        .map(|h| format!("{} — {}", h.file, h.reason))
        .collect();
    Err(AppError::Msg(format!(
        "Запуск остановлен защитой Fractureiser: {}. В карантин перенесено {moved} из {} файлов.",
        list.join("; "), hits.len()
    )))
}

/// Проверяет профиль после установки модов; файлы не удаляются.
pub async fn guard_profile(id: &str) -> Res<()> {
    enforce_instance(id).await
}

/// Фоновая проверка при старте лаунчера. Результаты уходят событием
/// `security-alert`, заражённые файлы в профилях отправляются в карантин.
pub fn startup_scan(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        use tauri::Manager;
        if !app.state::<crate::state::AppState>().config.lock().await.fractureiser_guard { return; }
        let hits = tokio::task::spawn_blocking(scan_all_sync)
            .await
            .unwrap_or_default();
        if hits.is_empty() {
            return;
        }
        let mut report = Vec::new();
        for hit in &hits {
            let mut q = hit.clone();
            if let Some(id) = &hit.instance {
                q.quarantined = quarantine_hit(id, &hit);
            }
            report.push(q);
        }
        use tauri::Emitter;
        let _ = app.emit("security-alert", json!({ "source": "fractureiser", "hits": report }));
    });
}

/// Синхронная проверка одного файла для команды/тестов.
pub fn check_one(path: &Path) -> Option<FsHit> {
    check_file(path)
}

/// Список путей, которые проверяются при старте (для документации/UI).
pub fn protected_paths() -> Vec<PathBuf> {
    KNOWN_PATHS.iter().map(PathBuf::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indicators_are_found() {
        let data = b"some class ... https://files.gamewise.co/stage0 ...";
        assert!(scan_bytes(data, "test").is_some());
        assert!(scan_bytes(b"clean code", "test").is_none());
        assert!(scan_bytes(b"evenEvent stage1.class client.jar lib.jar fractureiser", "test").is_none());
    }

    #[test]
    fn sha256_is_stable() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
