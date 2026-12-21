//! Сохранённые списки модов: снимок содержимого профиля и установка в другой
//! профиль через обычный каталог (Modrinth/CurseForge).

use crate::error::{err, Res};
use crate::paths;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SavedMod {
    pub source: String,
    pub project_id: String,
    pub kind: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub version_id: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SavedModList {
    pub id: String,
    pub name: String,
    pub created: u64,
    pub mc_version: String,
    pub loader: String,
    pub mods: Vec<SavedMod>,
}

fn enabled_by_default() -> bool { true }

fn dir() -> PathBuf {
    paths::root().join("modlists")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedModListsReport {
    pub lists: Vec<SavedModList>,
    pub errors: Vec<String>,
}

pub async fn list() -> Res<SavedModListsReport> {
    list_at(&dir()).await
}

async fn list_at(dir: &std::path::Path) -> Res<SavedModListsReport> {
    let mut report = SavedModListsReport::default();
    let mut rd = match tokio::fs::read_dir(dir).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(e) => return Err(crate::error::AppError::Msg(format!("Не удалось открыть папку списков модов: {e}"))),
    };
    loop {
        let entry = match rd.next_entry().await {
            Ok(Some(e)) => e,
            Ok(None) => break,
            Err(e) => {
                report.errors.push(format!("Не удалось дочитать папку списков модов: {e}"));
                break;
            }
        };
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") { continue; }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let raw = match tokio::fs::read_to_string(&path).await {
            Ok(raw) => raw,
            Err(e) => {
                report.errors.push(format!("Не удалось прочитать {name}: {e}"));
                continue;
            }
        };
        match serde_json::from_str::<SavedModList>(&raw) {
            Ok(l) if path.file_stem().and_then(|n| n.to_str()) == Some(l.id.as_str()) && safe_id(&l.id) => {
                report.lists.push(l);
            }
            Ok(_) => report.errors.push(format!("Не совпадает ID списка в {name}")),
            Err(e) => report.errors.push(format!("Повреждён список {name}: {e}")),
        }
    }
    report.lists.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.id.cmp(&b.id)));
    report.errors.sort();
    Ok(report)
}

pub async fn save(instance_id: &str, name: &str) -> Res<SavedModList> {
    let inst = crate::store::read_instance(instance_id).await?;
    let items = crate::content::list(instance_id).await?;
    let meta: crate::content::ContentMeta = crate::store::read_json(&paths::instance_content_json(instance_id)).await?;
    let mut mods = Vec::new();
    let mut projects = std::collections::BTreeSet::new();
    for it in items {
        if !matches!(it.kind.as_str(), "mod" | "rp" | "sh") {
            continue;
        }
        let Some(entry) = meta.files.get(&it.file) else { continue };
        // The row may have the same logical name as a receipt but be a
        // completely different physical file. Unsupported legacy receipts
        // without a digest also cannot prove an exact saved release.
        if entry.sha1.is_empty() || it.sha1 != entry.sha1
            || entry.source.is_empty() || entry.project_id.is_empty() || entry.version_id.is_empty() {
            continue;
        }
        let unique = (entry.source.clone(), entry.project_id.clone(), it.kind.clone());
        if !projects.insert(unique) {
            return err(format!("Есть несколько копий {}. Оставьте одну версию перед сохранением списка.", it.name));
        }
        mods.push(SavedMod {
            source: entry.source.clone(),
            project_id: entry.project_id.clone(),
            kind: it.kind,
            name: it.name,
            version: it.version,
            version_id: entry.version_id.clone(),
            enabled: it.enabled,
        });
    }
    if mods.is_empty() {
        return err("В профиле нет контента из каталога — сохранять нечего");
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let list = SavedModList {
        id: id.clone(),
        name: if name.trim().is_empty() {
            format!("Список {}", now())
        } else {
            name.trim().chars().take(64).collect()
        },
        created: now(),
        mc_version: inst.mc_version,
        loader: inst.loader.label().to_string(),
        mods,
    };
    crate::store::write_json_atomic(&dir().join(format!("{id}.json")), &list).await?;
    Ok(list)
}

pub async fn remove(id: &str) -> Res<()> {
    if !safe_id(id) {
        return err("Некорректный id списка");
    }
    let p = dir().join(format!("{id}.json"));
    if !p.is_file() {
        return err("Список не найден");
    }
    tokio::fs::remove_file(p).await?;
    Ok(())
}

/// Ставит все моды списка в профиль. Возвращает число установленных.
pub async fn install(
    app: &tauri::AppHandle,
    state: &crate::state::AppState,
    list_id: &str,
    instance_id: &str,
) -> Res<u32> {
    if !safe_id(list_id) {
        return err("Некорректный id списка");
    }
    paths::validate_instance_id(instance_id)?;
    let raw = tokio::fs::read_to_string(dir().join(format!("{list_id}.json"))).await?;
    let list: SavedModList = serde_json::from_str(&raw)?;
    if list.mods.iter().any(|entry| entry.version_id.is_empty()) {
        return err("В старом списке нет точных версий. Сохраните новый список из исходного профиля.");
    }
    let requests = list.mods.into_iter().map(|m| crate::catalog::InstallRequest {
        source: m.source, project: m.project_id, kind: m.kind, world: None,
        version: Some(m.version_id), enabled: Some(m.enabled),
    }).collect();
    crate::catalog::install_all(app, state, instance_id, requests).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn unreadable_and_corrupt_lists_are_not_reported_as_an_empty_store() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("lists");
        let fresh = list_at(&folder).await.unwrap();
        assert!(fresh.lists.is_empty() && fresh.errors.is_empty());
        std::fs::write(&folder,b"not a directory").unwrap();
        assert!(list_at(&folder).await.is_err());
        std::fs::remove_file(&folder).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let usable = SavedModList{id:"good".into(),name:"Good".into(),created:1,mc_version:"1.21.1".into(),loader:"Vanilla".into(),mods:vec![]};
        crate::store::write_json_atomic(&folder.join("good.json"),&usable).await.unwrap();
        let damaged = folder.join("bad.json");
        std::fs::write(&damaged,b"{").unwrap();
        let report = list_at(&folder).await.unwrap();
        assert_eq!(report.lists.len(), 1);
        assert_eq!(report.lists[0].id, "good");
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("bad.json"));
        assert_eq!(std::fs::read(&damaged).unwrap(),b"{");
    }

    #[test]
    fn old_list_entry_loads_without_guessing_a_release() {
        let old: SavedMod = serde_json::from_value(serde_json::json!({
            "source":"modrinth","projectId":"demo","kind":"mod","name":"Demo","version":"0.1"
        })).unwrap();
        assert_eq!(old.version_id, "");
        assert!(old.enabled);
        let mut current = old;
        current.version_id = "pinned".into();
        current.enabled = false;
        let s = serde_json::to_value(current).unwrap();
        assert_eq!(s["versionId"], "pinned");
        assert_eq!(s["enabled"], false);
    }
}
