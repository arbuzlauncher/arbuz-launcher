use super::{curseforge, modrinth, NewFile};
use crate::content::{self, transaction::Transaction, ContentMeta, Entry};
use crate::error::{err, Res};
use crate::http::{download_all, Dl, Progress};
use crate::models::Instance;
use crate::state::AppState;
use crate::{paths, store};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use tauri::{AppHandle, Emitter};

pub(super) struct Dependency {
    pub project: String,
    pub version: Option<String>,
    pub required: bool,
}

pub(super) struct ProviderFile {
    pub project: String,
    pub file: NewFile,
    pub deps: Vec<Dependency>,
}

#[derive(Clone)]
pub(crate) struct Request {
    pub source: String,
    pub project: String,
    pub kind: String,
    pub world: Option<String>,
    pub version: Option<String>,
    /// None preserves the current setting or uses enabled for new files.
    pub enabled: Option<bool>,
}

type Key = (String, String, String); // provider, project id, destination directory

struct Pending {
    request: Request,
    is_root: bool,
}

struct PlanItem {
    provider_file: ProviderFile,
    kind: String,
    enabled: bool,
    pin: Option<String>,
}

fn has_path(game: &Path, rel: &str, disabled: bool) -> Res<bool> {
    let path = if disabled {
        content::safe_join(game, &format!("{rel}.disabled"))?
    } else {
        content::safe_join(game, rel)?
    };
    Ok(path.is_file())
}

fn find_existing(game: &Path, meta: &ContentMeta, key: &Key) -> Res<Option<(String, Entry, bool)>> {
    for (rel, entry) in &meta.files {
        if entry.source == key.0
            && entry.project_id == key.1
            && rel.rsplit_once('/').is_some_and(|(dir, _)| dir == key.2)
        {
            if has_path(game, rel, false)? {
                return Ok(Some((rel.clone(), entry.clone(), true)));
            }
            if has_path(game, rel, true)? {
                return Ok(Some((rel.clone(), entry.clone(), false)));
            }
        }
    }
    Ok(None)
}

async fn resolve_all(
    state: &AppState,
    inst: &Instance,
    game: &Path,
    meta: &ContentMeta,
    requests: Vec<Request>,
) -> Res<BTreeMap<Key, PlanItem>> {
    let mut pending: VecDeque<_> = requests
        .into_iter()
        .map(|request| Pending {
            request,
            is_root: true,
        })
        .collect();
    let mut plans: BTreeMap<Key, PlanItem> = BTreeMap::new();
    let mut roots = BTreeSet::new();
    let mut by_version = BTreeMap::new();
    let mut tries = 0usize;

    while let Some(Pending {
        mut request,
        is_root,
    }) = pending.pop_front()
    {
        tries += 1;
        if tries > 2048 || plans.len() > 512 {
            return err("В списке слишком много зависимостей");
        }
        let dir = super::dest_dir(&request.kind, request.world.as_deref())?;
        if request.project.is_empty() {
            if let Some(version) = &request.version {
                if let Some(project) = by_version.get(&(request.source.clone(), version.clone())) {
                    request.project = String::clone(project);
                }
            }
        }
        let guessed_key = (request.source.clone(), request.project.clone(), dir.clone());
        if let Some(existing) = plans.get(&guessed_key) {
            if is_root {
                roots.insert(guessed_key.clone());
            }
            if request
                .version
                .as_deref()
                .is_none_or(|version| version == existing.provider_file.file.version_id)
            {
                continue;
            }
            if existing.pin.is_some() {
                return err(format!(
                    "Моды требуют разные версии проекта {}",
                    request.project
                ));
            }
        }
        let preferred = if is_root || request.version.is_some() {
            None
        } else {
            find_existing(game, meta, &guessed_key)?
                .and_then(|(_, e, _)| (!e.version_id.is_empty()).then_some(e.version_id))
        };
        let version = request.version.as_deref().or(preferred.as_deref());
        let provider_file = match request.source.as_str() {
            "modrinth" => {
                modrinth::resolve_install(
                    &state.http,
                    inst,
                    &request.project,
                    &request.kind,
                    version,
                )
                .await?
            }
            "curseforge" => {
                curseforge::resolve_install(state, inst, &request.project, &request.kind, version)
                    .await?
            }
            _ => return err("Неизвестный источник"),
        };
        let project = provider_file.project.clone();
        let key = (request.source.clone(), project.clone(), dir);
        by_version.insert(
            (
                request.source.clone(),
                provider_file.file.version_id.clone(),
            ),
            project.clone(),
        );
        let previous = plans.get(&key);
        if is_root {
            roots.insert(key.clone());
        }
        if let Some(previous) = previous {
            if previous.provider_file.file.version_id == provider_file.file.version_id {
                continue;
            }
            if previous.pin.is_some() {
                return err(format!("Моды требуют разные версии проекта {project}"));
            }
        }
        let existing = find_existing(game, meta, &key)?;
        let enabled = request
            .enabled
            .or_else(|| previous.map(|p| p.enabled))
            .or_else(|| existing.map(|(_, _, enabled)| enabled))
            .unwrap_or(true);

        if enabled {
            for dep in provider_file.deps.iter().filter(|d| d.required) {
                let request = Request {
                    source: request.source.clone(),
                    project: dep.project.clone(),
                    kind: request.kind.clone(),
                    world: request.world.clone(),
                    version: dep.version.clone(),
                    enabled: None,
                };
                pending.push_back(Pending {
                    request,
                    is_root: false,
                });
            }
        }
        plans.insert(
            key,
            PlanItem {
                provider_file,
                kind: request.kind,
                enabled,
                pin: request.version,
            },
        );
    }

    // Drop dependencies only needed by a preliminary version that a pin replaced.
    let mut used = BTreeSet::new();
    let mut pending: VecDeque<_> = roots.into_iter().collect();
    while let Some(key) = pending.pop_front() {
        if !used.insert(key.clone()) {
            continue;
        }
        let item = &plans[&key];
        if !item.enabled {
            continue;
        }
        for dep in item.provider_file.deps.iter().filter(|d| d.required) {
            let pid = relation_project(&key.0, dep, &by_version);
            let dep_key = (key.0.clone(), pid, key.2.clone());
            let found = plans.get(&dep_key).is_some_and(|p| {
                p.enabled
                    && dep
                        .version
                        .as_deref()
                        .is_none_or(|v| v == p.provider_file.file.version_id)
            });
            if !found {
                let name = if dep_key.1.is_empty() {
                    dep.version.as_deref().unwrap_or("?")
                } else {
                    &dep_key.1
                };
                return err(format!(
                    "Проект {} требует активную совместимую зависимость {name}",
                    key.1
                ));
            }
            pending.push_back(dep_key);
        }
    }
    plans.retain(|key, _| used.contains(key));
    for (key, item) in &plans {
        if !item.enabled {
            continue;
        }
        for dep in item.provider_file.deps.iter().filter(|d| !d.required) {
            let pid = relation_project(&key.0, dep, &by_version);
            let dep_key = (key.0.clone(), pid, key.2.clone());
            let matches = |version: &str| dep.version.as_deref().is_none_or(|v| v == version);
            let conflict = if let Some(p) = plans.get(&dep_key) {
                p.enabled && matches(&p.provider_file.file.version_id)
            } else if dep_key.1.is_empty() {
                let mut found = false;
                for (rel, e) in &meta.files {
                    if e.source == key.0 && matches(&e.version_id) && has_path(game, rel, false)? {
                        found = true;
                        break;
                    }
                }
                found
            } else {
                find_existing(game, meta, &dep_key)?
                    .is_some_and(|(_, e, on)| on && matches(&e.version_id))
            };
            if conflict {
                let name = if dep_key.1.is_empty() {
                    dep.version.as_deref().unwrap_or("?")
                } else {
                    &dep_key.1
                };
                return err(format!(
                    "Проект {} несовместим с активным проектом {name}",
                    key.1
                ));
            }
        }
    }
    Ok(plans)
}

fn relation_project(
    source: &str,
    dep: &Dependency,
    by_version: &BTreeMap<(String, String), String>,
) -> String {
    if dep.project.is_empty() {
        dep.version
            .as_ref()
            .and_then(|v| by_version.get(&(source.to_string(), v.clone())))
            .cloned()
            .unwrap_or_default()
    } else {
        dep.project.clone()
    }
}

fn file_rel(dir: &str, name: &str) -> Res<String> {
    if name.contains(['/', '\\']) || content::bad_component(name) {
        return err("Недопустимое имя файла в каталоге");
    }
    Ok(format!("{dir}/{name}"))
}

pub(crate) async fn install_all(
    app: &AppHandle,
    state: &AppState,
    instance_id: &str,
    requests: Vec<Request>,
) -> Res<u32> {
    let operation = state.lock_profile_operation(instance_id).await;
    if state.running.lock().await.contains_key(instance_id) {
        return err("Завершите игру перед изменением контента");
    }
    let inst = store::read_instance(instance_id).await?;
    install_locked(app, state, &inst, requests, operation).await
}

pub(super) async fn install_locked(
    app: &AppHandle,
    state: &AppState,
    inst: &Instance,
    requests: Vec<Request>,
    operation: tokio::sync::OwnedMutexGuard<()>,
) -> Res<u32> {
    let game = paths::instance_minecraft_dir(&inst.id);
    crate::content::transaction::require_ready(&game)?;
    // Invalid metadata is not the same thing as an empty profile.
    let mut meta: ContentMeta = store::read_json(&paths::instance_content_json(&inst.id)).await?;
    let count = requests.len() as u32;
    if count == 0 {
        return Ok(0);
    }
    for request in &requests {
        if request.kind == "mod" && super::loader_slug(inst.loader).is_none() {
            return err("В ванильном профиле нет загрузчика модов");
        }
        let hook = crate::plugins::call_hook(
            "mod.download.before",
            &serde_json::json!({
                "instanceId": inst.id, "source": request.source, "projectId": request.project, "kind": request.kind
            }),
        );
        if hook
            .iter()
            .any(|r| r.result.get("cancel").and_then(serde_json::Value::as_bool) == Some(true))
        {
            return err("Загрузка отменена плагином");
        }
    }
    let plans = resolve_all(state, inst, &game, &meta, requests.clone()).await?;
    let tx = Transaction::new(&game)?;
    let mut removed = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut downloads = Vec::new();
    let mut mods_to_check = Vec::new();
    let mut rename_disabled = Vec::new();

    for (key, item) in plans {
        let new = item.provider_file.file;
        let rel = file_rel(&key.2, &new.filename)?;
        // Case folding keeps two catalog entries from replacing one another on Windows.
        if !targets.insert(if cfg!(windows) {
            rel.to_lowercase()
        } else {
            rel.clone()
        }) {
            return err(format!("У нескольких файлов совпадает путь {rel}"));
        }
        let prior = meta.files.get(&rel);
        let same_target = prior.is_some_and(|e| e.source == key.0 && e.project_id == key.1);
        let live_enabled = has_path(&game, &rel, false)?;
        let live_disabled = has_path(&game, &rel, true)?;
        if !same_target && (prior.is_some() || live_enabled || live_disabled) {
            return err(format!("Файл {rel} уже занят другим контентом"));
        }
        let actual = if item.enabled {
            rel.clone()
        } else {
            format!("{rel}.disabled")
        };
        // Reuse only a known-good existing copy of the exact version and state.
        if same_target
            && live_enabled == item.enabled
            && live_disabled != item.enabled
            && prior.is_some_and(|e| e.version_id == new.version_id && e.sha1 == new.sha1)
        {
            let path = content::safe_join(&game, &actual)?;
            let verified = if new.sha1.is_empty() {
                new.size > 0 && tokio::fs::metadata(&path).await?.len() == new.size
            } else {
                crate::http::sha1_file(&path)
                    .await?
                    .eq_ignore_ascii_case(&new.sha1)
            };
            if verified {
                continue;
            }
        }

        let old_keys: Vec<_> = meta
            .files
            .iter()
            .filter(|(p, e)| {
                e.source == key.0
                    && e.project_id == key.1
                    && p.rsplit_once('/').is_some_and(|(dir, _)| dir == key.2)
            })
            .map(|(p, _)| p.clone())
            .collect();
        let mut isolated = false;
        for old in old_keys {
            removed.insert(old.clone());
            removed.insert(format!("{old}.disabled"));
            meta.files.remove(&old);
            isolated |= meta.isolated.remove(&old);
        }
        if isolated {
            meta.isolated.insert(rel.clone());
        }
        let staged = content::safe_join(tx.stage(), &rel)?;
        if item.kind == "mod" {
            mods_to_check.push(staged.clone());
        }
        if !item.enabled {
            rename_disabled.push((staged.clone(), content::safe_join(tx.stage(), &actual)?));
        }
        downloads.push(Dl {
            url: new.url,
            path: staged,
            size: new.size,
            sha256: None,
            sha1: (!new.sha1.is_empty()).then(|| new.sha1.clone()),
        });
        meta.files.insert(
            rel,
            Entry {
                source: key.0,
                project_id: key.1,
                version_id: new.version_id,
                sha1: new.sha1,
            },
        );
    }

    if downloads.is_empty() {
        return Ok(count);
    }
    let guard = state.config.lock().await.fractureiser_guard;
    if guard && !mods_to_check.is_empty() {
        // Preserve the original profile-level check. New candidates are
        // checked separately below, before any of them reach the active profile.
        crate::scanner::fractureiser::guard_profile(&inst.id).await?;
    }
    let progress = super::content_progress_id(&inst.id);
    download_all(app, &state.http, &progress, downloads, 0.0, 90.0).await?;
    let metadata = paths::instance_content_json(&inst.id);
    tokio::task::spawn_blocking(move || {
        let _operation = operation;
        if guard {
            for file in mods_to_check {
                if let Some(hit) = crate::scanner::fractureiser::check_one(&file) {
                    return err(format!(
                        "Защита Fractureiser заблокировала добавление файла: {}",
                        hit.reason
                    ));
                }
            }
        }
        for (from, to) in rename_disabled {
            std::fs::rename(from, to)?;
        }
        tx.commit(removed, &metadata, &meta)
    })
    .await??;
    let _ = app.emit(
        "progress",
        Progress {
            id: progress,
            pct: 100.0,
        },
    );
    for request in requests {
        let _ = crate::plugins::call_hook(
            "mod.download.after",
            &serde_json::json!({
                "instanceId": inst.id, "source": request.source, "projectId": request.project, "kind": request.kind
            }),
        );
    }
    Ok(count)
}

pub(super) fn update_target(path: &str) -> Res<(String, Option<String>)> {
    match path.split('/').collect::<Vec<_>>().as_slice() {
        ["mods", _] => Ok(("mod".into(), None)),
        ["resourcepacks", _] => Ok(("rp".into(), None)),
        ["shaderpacks", _] => Ok(("sh".into(), None)),
        ["saves", world, "datapacks", _] => Ok(("dp".into(), Some((*world).into()))),
        _ => err(format!("Неизвестный путь установленных модов: {path}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::transaction::ScratchDir;

    #[test]
    fn disabled_file_counts_as_installed_in_its_directory() {
        let tmp = ScratchDir::new(&std::env::temp_dir(), "catalog-test").unwrap();
        std::fs::create_dir(tmp.path().join("mods")).unwrap();
        std::fs::write(tmp.path().join("mods/demo.jar.disabled"), b"benign fixture").unwrap();
        let mut meta = ContentMeta::default();
        meta.files.insert(
            "mods/demo.jar".into(),
            Entry {
                source: "modrinth".into(),
                project_id: "demo".into(),
                version_id: "v1".into(),
                sha1: String::new(),
            },
        );
        let key = ("modrinth".into(), "demo".into(), "mods".into());
        let (_, prior, enabled) = find_existing(tmp.path(), &meta, &key).unwrap().unwrap();
        assert_eq!(prior.version_id, "v1");
        assert!(!enabled);
    }

    #[test]
    fn update_uses_the_world_of_its_selected_datapack() {
        assert_eq!(
            update_target("saves/Example/datapacks/demo.zip").unwrap(),
            ("dp".into(), Some("Example".into()))
        );
        assert!(update_target("saved/demo.zip").is_err());
    }
}
