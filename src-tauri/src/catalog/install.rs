use super::{curseforge, modrinth, NewFile};
use crate::content::transaction::checked_destination;
use crate::content::{self, transaction::Transaction, ContentMeta, Entry};
use crate::error::{err, Res};
use crate::http::{download_all, Dl, Progress};
use crate::models::Instance;
use crate::state::AppState;
use crate::{paths, store};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter};

pub(super) use crate::content::CatalogRelation as Dependency;

#[derive(Clone)]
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
    world: Option<String>,
    provider_file: ProviderFile,
    kind: String,
    enabled: bool,
}

pub(super) fn has_path(game: &Path, rel: &str, disabled: bool) -> Res<bool> {
    let path = if disabled {
        content::safe_join(game, &format!("{rel}.disabled"))?
    } else {
        content::safe_join(game, rel)?
    };
    content::existing_file(&path)
}

/// Capture the physical slots a catalog operation might change. A receipt
/// proves exactly one unchanged file, never both copies by logical filename.
#[derive(Debug)]
struct ReplacementSlots {
    observed: Vec<(PathBuf, Option<String>)>,
    owned_rel: Option<String>,
}

impl ReplacementSlots {
    fn check(&self) -> Res<()> {
        for (path, old) in &self.observed {
            let current = if content::existing_file(path)? {
                Some(content::file_sha1(path)?)
            } else {
                None
            };
            if &current != old {
                return err(format!("Файл {} изменился во время установки. Профиль не изменён.", path.display()));
            }
        }
        Ok(())
    }
}

fn replacement_slots(game: &Path, rel: &str, prior: Option<&Entry>, required: bool) -> Res<ReplacementSlots> {
    let on = checked_destination(game, rel)?;
    let off = checked_destination(game, &format!("{rel}.disabled"))?;
    let on_exists = content::existing_file(&on)?;
    let off_exists = content::existing_file(&off)?;
    if on_exists && off_exists {
        return err(format!("У {rel} две отдельные копии. Уберите дубликат из папки игры перед установкой."));
    }
    if required && !(on_exists || off_exists) {
        return err(format!("Файл {rel} больше не установлен. Повторите проверку обновлений."));
    }
    let mut observed = Vec::new();
    for (path, exists) in [(on, on_exists), (off, off_exists)] {
        let hash = if exists {
            let actual = content::file_sha1(&path)?;
            if !prior.is_some_and(|entry| actual.eq_ignore_ascii_case(&entry.sha1)) {
                return err(format!("Установщик не подтвердил происхождение {rel}. Сохраните свою копию в другой папке и повторите установку."));
            }
            Some(actual)
        } else {
            None
        };
        observed.push((path, hash));
    }
    let owned_rel = if on_exists { Some(rel.to_owned()) } else if off_exists {
        Some(format!("{rel}.disabled"))
    } else { None };
    Ok(ReplacementSlots { observed, owned_rel })
}

async fn inspect_replacement(game: &Path, rel: &str, prior: Option<&Entry>, required: bool) -> Res<ReplacementSlots> {
    let (game, rel, prior) = (game.to_owned(), rel.to_owned(), prior.cloned());
    tokio::task::spawn_blocking(move || replacement_slots(&game, &rel, prior.as_ref(), required)).await?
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
    meta: &mut ContentMeta,
    requests: Vec<Request>,
) -> Res<BTreeMap<Key, PlanItem>> {
    let identities = std::sync::Mutex::new(BTreeMap::new());
    let identities = &identities;
    resolve_with(game, meta, &requests, |source, project, kind, version, existing| async move {
        if !existing && kind == "mod" && super::loader_slug(inst.loader).is_none() {
            return err("Для мода или его зависимости нужен профиль с загрузчиком модов");
        }
        let mut file = match source.as_str() {
            "modrinth" => modrinth::resolve_install(&state.http, inst, &project, &kind, version.as_deref(),existing).await?,
            "curseforge" => curseforge::resolve_install(state, inst, &project, &kind, version.as_deref(),existing).await?,
            _ => return err("Неизвестный источник"),
        };
        for d in &mut file.deps {
            let cache_key = (source.clone(), d.project.clone(), d.version.clone(), kind.clone());
            let cached: Option<(String,String)> = identities.lock().unwrap().get(&cache_key).cloned();
            let (pid,kind) = match cached {
                Some(identity) => identity,
                None => {
                    let identity = if source == "modrinth" { modrinth::dependency_identity(&state.http,d,&kind).await? }
                                   else { curseforge::dependency_identity(state,d).await? };
                    identities.lock().unwrap().insert(cache_key,identity.clone());
                    identity
                }
            };
            d.project = pid;
            d.kind = kind;
        }
        Ok(file)
    }).await
}

/// Resolve only the graph reachable from the selected versions. Information learned
/// in a preliminary pass (including failures) must not constrain the final graph.
async fn resolve_with<F, Fut>(game: &Path, meta: &mut ContentMeta, roots: &[Request], mut fetch: F)
    -> Res<BTreeMap<Key, PlanItem>>
where F: FnMut(String, String, String, Option<String>,bool) -> Fut,
      Fut: std::future::Future<Output = Res<ProviderFile>>
{
    let mut pins: BTreeMap<Key,BTreeSet<String>> = BTreeMap::new();
    let mut history = BTreeSet::new();
    let mut cache: BTreeMap<(String,String,String,Option<String>),Result<ProviderFile,String>> = BTreeMap::new();
    let mut by_version = BTreeMap::new();
    let plans = loop {
        if history.len() >= 128 || !history.insert(pins.clone()) {
            return err("Не удалось согласовать версии циклических зависимостей");
        }
        let mut next: BTreeMap<Key,BTreeSet<String>> = BTreeMap::new();
        let mut plans: BTreeMap<Key,PlanItem> = BTreeMap::new();
        let mut failure = None;
        let mut pending: VecDeque<_> = roots.iter().cloned().map(|request|Pending{request,is_root:true}).collect();
        let mut n = 0;
        while let Some(Pending{mut request,is_root}) = pending.pop_front() {
            n += 1;
            if n>8192 || plans.len()>512 || cache.len()>2048 {return err("В списке слишком много зависимостей");}
            let dir = super::dest_dir(&request.kind, request.world.as_deref())?;
            if request.project.is_empty() {
                if let Some(pid) = request.version.as_ref().and_then(|v|by_version.get(&(request.source.clone(),v.clone()))) {
                    request.project = String::clone(pid);
                }
            }
            let guess = (request.source.clone(),request.project.clone(),dir.clone());
            if !request.project.is_empty() {
                if let Some(v)=&request.version {next.entry(guess.clone()).or_default().insert(v.clone());}
                if plans.contains_key(&guess) { continue; }
            }
            // Pin preference is fixed for this pass; all requests still contribute
            // constraints to the next pass regardless of visitation order.
            let previous_pin=pins.get(&guess).and_then(|s|s.first()).cloned();
            let explicit=previous_pin.or_else(||request.version.clone());
            let mut selected=explicit.clone();
            if selected.is_none() && !is_root && !request.project.is_empty() {
                selected=find_existing(game,meta,&guess)?.and_then(|(_,e,_)|(!e.version_id.is_empty()).then_some(e.version_id));
            }
            let result=loop {
                let k=(request.source.clone(),request.project.clone(),request.kind.clone(),selected.clone());
                if !cache.contains_key(&k) {
                    let result=fetch(k.0.clone(),k.1.clone(),k.2.clone(),k.3.clone(),false).await.map_err(|e|e.to_string());
                    cache.insert(k.clone(),result);
                }
                let candidate=cache[&k].clone();
                if candidate.is_err() && explicit.is_none() && selected.take().is_some() {continue;}
                break candidate;
            };
            let provider_file=match result {Ok(f)=>f,Err(e)=>{failure.get_or_insert(e);continue;}};
            let key=(request.source.clone(),provider_file.project.clone(),dir);
            by_version.insert((request.source.clone(),provider_file.file.version_id.clone()),provider_file.project.clone());
            if let Some(v)=&request.version {next.entry(key.clone()).or_default().insert(v.clone());}
            if plans.contains_key(&key) {continue;}
            let enabled=request.enabled.or(find_existing(game,meta,&key)?.map(|(_,_,on)|on)).unwrap_or(true);
            if enabled {
                pending.extend(provider_file.deps.iter().filter(|d|d.required).map(|d|Pending{
                    is_root:false, request:Request{source:request.source.clone(),project:d.project.clone(),
                    kind:d.kind.clone(),world:request.world.clone(),version:d.version.clone(),enabled:None}
                }));
            }
            plans.insert(key,PlanItem{world:request.world,provider_file,kind:request.kind,enabled});
        }
        if next!=pins {pins=next;continue;}
        if let Some((key,_))=next.iter().find(|(_,versions)|versions.len()>1) {
            return err(format!("Моды требуют разные версии проекта {}",key.1));
        }
        if let Some(e)=failure {return err(e);}
        for (key,item) in &plans {
            if !item.enabled {continue;}
            for dep in item.provider_file.deps.iter().filter(|d|d.required) {
                let pid=relation_project(&key.0,dep,&by_version);
                let dep_dir = super::dest_dir(&dep.kind,item.world.as_deref())?;
                let found=plans.get(&(key.0.clone(),pid.clone(),dep_dir)).is_some_and(|p|
                    p.enabled && dep.version.as_deref().is_none_or(|v| v==p.provider_file.file.version_id));
                if !found {return err(format!("Проект {} требует активную совместимую зависимость {}",key.1,pid));}
            }
        }
        break plans;
    };
    for (key, item) in &plans {
        if !item.enabled {
            continue;
        }
        for dep in item.provider_file.deps.iter().filter(|d| !d.required) {
            let pid = relation_project(&key.0, dep, &by_version);
            let matches = |project: &str, version: &str| (pid.is_empty() || pid==project)
                && dep.version.as_deref().is_none_or(|pin| pin==version);
            let mut conflict = plans.iter().any(|(target, p)| target.0==key.0 &&
                relation_in_dir(&target.2, &dep.kind, item.world.as_deref()) &&
                p.enabled && matches(&target.1,&p.provider_file.file.version_id));
            if !conflict {
                for (path,e) in &meta.files {
                    let Some((dir,_)) = path.rsplit_once('/') else { continue; };
                    if e.source!=key.0 || !matches(&e.project_id,&e.version_id)
                        || !relation_in_dir(dir,&dep.kind,item.world.as_deref()) {continue;}
                    // The old release will not coexist with its planned replacement.
                    if !plans.contains_key(&(e.source.clone(),e.project_id.clone(),dir.to_owned()))
                        && has_path(game,path,false)? {conflict=true;break;}
                }
            }
            if conflict {
                let name = if pid.is_empty() {dep.version.as_deref().unwrap_or("?")} else {&pid};
                return err(format!(
                    "Проект {} несовместим с активным проектом {name}",
                    key.1
                ));
            }
        }
    }
    // Forward resolution sees only the requested projects. Compare untouched
    // consumers with proposed version/state changes before starting a transaction.
    let mut changed = BTreeMap::new();
    for (key,p) in &plans {
        let before=find_existing(game,meta,key)?.and_then(|(_,e,on)|on.then_some(e.version_id));
        let after=p.enabled.then_some(p.provider_file.file.version_id.clone());
        if before!=after { changed.insert(key.clone(),after); }
    }
    let mut learned=Vec::new();
    for (path,e) in &meta.files {
        if !changed.keys().any(|k|k.0==e.source) || !has_path(game,path,false)? { continue; }
        let (kind,world)=update_target(path)?;
        let key=(e.source.clone(),e.project_id.clone(),super::dest_dir(&kind,world.as_deref())?);
        if plans.contains_key(&key) { continue; } // validated from its new release above
        let deps = if let Some(ref receipt)=e.relations {
            receipt.clone()
        } else {
            if e.version_id.is_empty() {return err(format!("Неизвестна установленная версия {path}; изменение зависимостей отменено"));}
            let f=fetch(e.source.clone(),e.project_id.clone(),kind,Some(e.version_id.clone()),true).await
                .map_err(|why|crate::error::AppError::Msg(format!("Не удалось проверить зависимости установленного {path}: {why}")))?;
            if f.project!=e.project_id || f.file.version_id!=e.version_id {return err(format!("Получены зависимости другой версии {path}"));}
            learned.push((path.clone(),f.deps.clone()));
            f.deps
        };
        for dep in deps {
            let project=relation_project(&e.source,&dep,&by_version);
            for (target,after) in &changed {
                if target.0!=e.source || target.1!=project || !relation_in_dir(&target.2,&dep.kind,world.as_deref()) {continue;}
                let matches=after.as_ref().is_some_and(|v|dep.version.as_ref().is_none_or(|pin|pin==v));
                if dep.required != matches {
                    return err(format!("Изменение {project} нарушает зависимости установленного {path}; профиль не изменён"));
                }
            }
        }
    }
    for (path,deps) in learned {
        if let Some(e)=meta.files.get_mut(&path) { e.relations=Some(deps); }
    }
    Ok(plans)
}

/// A global project can conflict with a datapack in any world. A world-owned
/// datapack only conflicts with another datapack in that same world.
fn relation_in_dir(dir: &str, kind: &str, world: Option<&str>) -> bool {
    if kind == "dp" && world.is_none() {
        return matches!(dir.split('/').collect::<Vec<_>>().as_slice(),
                        ["saves", w, "datapacks"] if !w.is_empty());
    }
    super::dest_dir(kind,world).is_ok_and(|wanted|wanted==dir)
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
    install_locked(app, state, &inst, requests, operation, BTreeSet::new()).await
}

pub(super) async fn install_locked(
    app: &AppHandle,
    state: &AppState,
    inst: &Instance,
    requests: Vec<Request>,
    operation: tokio::sync::OwnedMutexGuard<()>,
    required_existing: BTreeSet<String>,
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
    for r in &requests {
        if r.kind=="dp" {
            let dir=super::dest_dir(&r.kind,r.world.as_deref())?;
            let world=crate::content::transaction::checked_destination(&game,&dir)?;
            if !world.parent().is_some_and(|p|p.join("level.dat").is_file()) {
                return err("Выбранный мир больше не существует");
            }
        }
    }
    let plans = resolve_all(state, inst, &game, &mut meta, requests.clone()).await?;
    let tx = Transaction::new(&game)?;
    let mut removed = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut downloads = Vec::new();
    let mut mods_to_check = Vec::new();
    let mut datapacks_to_check = Vec::new();
    let mut rename_disabled = Vec::new();
    let mut observations = BTreeMap::new();
    let mut downloaded_receipts = Vec::new();
    // Update is not a stealth reinstall if the player removed a file during
    // provider queries. New dependency installs do not use this restriction.
    for rel in &required_existing {
        observations.insert(rel.clone(), inspect_replacement(&game, rel, meta.files.get(rel), true).await?);
    }

    for (key, item) in plans {
        let new = item.provider_file.file;
        if item.kind == "dp" && !new.filename.to_ascii_lowercase().ends_with(".zip") {
            return err("Файл датапака для мира должен быть архивом .zip");
        }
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
        if !observations.contains_key(&rel) {
            observations.insert(rel.clone(), inspect_replacement(&game, &rel, prior, false).await?);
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
            && prior.is_some_and(|e| e.version_id == new.version_id
                && (new.sha1.is_empty() || e.sha1.eq_ignore_ascii_case(&new.sha1)))
        {
            // The matching bytes were already verified by replacement_slots.
            let path = content::safe_join(&game, &actual)?;
            if item.kind == "dp" {
                tokio::task::spawn_blocking(move || validate_world_datapack(&path)).await??;
            }
            if let Some(e)=meta.files.get_mut(&rel) {e.relations=Some(item.provider_file.deps);}
            continue;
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
            if !observations.contains_key(&old) {
                observations.insert(old.clone(), inspect_replacement(&game, &old, meta.files.get(&old), false).await?);
            }
            if let Some(physical) = &observations[&old].owned_rel {
                removed.insert(physical.clone());
            }
            meta.files.remove(&old);
            isolated |= meta.isolated.remove(&old);
        }
        if isolated {
            meta.isolated.insert(rel.clone());
        }
        let staged = content::safe_join(tx.stage(), &rel)?;
        if item.kind == "mod" {
            mods_to_check.push(staged.clone());
        } else if item.kind == "dp" {
            datapacks_to_check.push(staged.clone());
        }
        if !item.enabled {
            rename_disabled.push((staged.clone(), content::safe_join(tx.stage(), &actual)?));
        }
        if new.sha1.is_empty() {
            downloaded_receipts.push((rel.clone(), staged.clone()));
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
                relations: Some(item.provider_file.deps),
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
    let runtime = crate::studio::ModRuntime::from(inst);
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
        for file in datapacks_to_check { validate_world_datapack(&file)?; }
        // Some registries do not supply a digest. Record the bytes we actually
        // installed so next time a foreign file cannot inherit ownership.
        for (rel, staged) in downloaded_receipts {
            if let Some(entry) = meta.files.get_mut(&rel) {
                entry.sha1 = content::file_sha1(&staged)?;
            }
        }
        for (from, to) in rename_disabled {
            std::fs::rename(from, to)?;
        }
        crate::studio::check_staged_mod_dependencies(&game,tx.stage(),&removed,&runtime,&runtime)?;
        for observation in observations.values() {
            observation.check()?;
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

fn validate_world_datapack(path: &Path) -> Res<()> {
    let invalid = || crate::error::AppError::Msg(format!("Файл {} не является датапаком мира: ожидается pack.mcmeta в корне ZIP.", path.file_name().unwrap_or_default().to_string_lossy()));
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path)?).map_err(|_| invalid())?;
    use std::io::Read;
    let entry = archive.by_name("pack.mcmeta").map_err(|_| invalid())?;
    const MAX_METADATA: u64 = 2 * 1024 * 1024;
    if !entry.is_file() || entry.size() > MAX_METADATA {return Err(invalid());}
    let mut bytes=Vec::new();
    entry.take(MAX_METADATA+1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_METADATA {return Err(invalid());}
    let bytes=bytes.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(&bytes);
    let meta: serde_json::Value=serde_json::from_slice(bytes).map_err(|_|invalid())?;
    if !meta["pack"].is_object() {return Err(invalid());}
    Ok(())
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
mod physical_receipt_tests {
    use super::*;
    #[test]
    fn catalog_can_only_replace_a_proven_single_physical_file() {
        let tmp = tempfile::tempdir().unwrap();
        let game = tmp.path();
        let rel = "resourcepacks/art.zip";
        let on = game.join(rel);
        let off = game.join(format!("{rel}.disabled"));
        std::fs::create_dir(game.join("resourcepacks")).unwrap();
        let prior = Entry { sha1: {
            std::fs::write(&on,b"original receipt bytes").unwrap();
            content::file_sha1(&on).unwrap()
        }, ..Default::default() };

        let observe = replacement_slots(game,rel,Some(&prior),true).unwrap();
        assert!(observe.check().is_ok());
        assert_eq!(observe.owned_rel.as_deref(),Some(rel));
        std::fs::write(&off,b"new personal copy while downloading").unwrap();
        assert!(observe.check().is_err());
        assert!(replacement_slots(game,rel,Some(&prior),true).is_err());
        assert!(replacement_slots(game,rel,Some(&prior),false).is_err());
        std::fs::remove_file(&on).unwrap();
        assert!(replacement_slots(game,rel,Some(&prior),false).is_err());
        assert!(replacement_slots(game,rel,None,false).is_err());
        assert_eq!(std::fs::read(&off).unwrap(),b"new personal copy while downloading");
        std::fs::remove_file(&off).unwrap();
        assert!(replacement_slots(game,rel,Some(&prior),true).is_err()); // update must not reinstall
        assert!(replacement_slots(game,rel,Some(&prior),false).is_ok()); // explicit catalogue repair
        std::fs::write(&off,b"original receipt bytes").unwrap();
        let one_disabled = replacement_slots(game,rel,Some(&prior),true).unwrap();
        assert!(one_disabled.check().is_ok());
        assert_eq!(one_disabled.owned_rel.as_deref(),Some("resourcepacks/art.zip.disabled"));
        std::fs::write(&off,b"changed after checking").unwrap();
        assert!(one_disabled.check().is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::transaction::ScratchDir;

    #[test]
    fn only_a_root_datapack_manifest_can_be_installed_in_a_world() {
        use std::io::Write;
        let dir=crate::content::transaction::ScratchDir::new(&std::env::temp_dir(),"world-pack-kind").unwrap();
        for (i,(entry,body,ok)) in [
            ("fabric.mod.json","{}",false),("folder/pack.mcmeta",r#"{"pack":{}}"#,false),
            ("pack.mcmeta","not json",false),("pack.mcmeta",r#"{"pack":{"description":"fixture","pack_format":48}}"#,true),
        ].into_iter().enumerate() {
            let file=dir.path().join(format!("case-{i}.zip"));
            let mut writer=zip::ZipWriter::new(std::fs::File::create(&file).unwrap());
            writer.start_file(entry,zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(body.as_bytes()).unwrap();writer.finish().unwrap();
            assert_eq!(validate_world_datapack(&file).is_ok(),ok);
        }
    }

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
                relations: None,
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
    #[tokio::test]
    async fn stale_missing_dep_and_obsolete_pin_do_not_break_install() {
        let root=ScratchDir::new(&std::env::temp_dir(),"resolve").unwrap();
        let request=|project:&str|Request{source:"test".into(),project:project.into(),kind:"mod".into(),world:None,version:None,enabled:None};
        let candidate=|project:&str,version:&str,deps:Vec<(&str,Option<&str>)>|ProviderFile{project:project.into(),
            file:NewFile{version_id:version.into(),version_number:version.into(),url:String::new(),filename:format!("{project}.jar"),sha1:String::new(),size:0},
            deps:deps.into_iter().map(|(p,v)|Dependency{project:p.into(),version:v.map(str::to_owned),required:true,kind:"mod".into()}).collect()};
        // The unpinned root initially chooses v1. A transitive pin in the other root forces v2.
        // v1's missing project and bad pin must disappear completely before evaluating failure.
        let roots=[request("A"),request("B")];
        let plans=resolve_with(root.path(),&mut ContentMeta::default(),&roots,|_,p,_,v,_|std::future::ready(match (p.as_str(),v.as_deref()){
            ("A",None)=>Ok(candidate("A","1",vec![("Gone",None),("D",Some("old"))])),
            ("B",None)=>Ok(candidate("B","2",vec![("A",Some("2")),("D",Some("good"))])),
            ("A",Some("2"))=>Ok(candidate("A","2",vec![])),
            ("D",Some("good"))=>Ok(candidate("D","good",vec![])),
            _=>err("file not found")
        })).await.unwrap();
        assert_eq!(plans.len(),3);
        assert!(plans.values().any(|p|p.provider_file.project=="A"&&p.provider_file.file.version_id=="2"));
        let missing=resolve_with(root.path(),&mut ContentMeta::default(),&[request("missing")],|_,_,_,_,_|std::future::ready(err("file not found"))).await;
        assert!(missing.is_err());
    }
}

#[cfg(test)]
mod final_graph_tests {
    use super::*;
    use crate::content::transaction::ScratchDir;

    fn dep(project:&str, version:Option<&str>, kind:&str) -> Dependency {
        Dependency { project:project.into(), version:version.map(str::to_owned), required:true, kind:kind.into() }
    }
    fn candidate(p:&str,v:&str,deps:Vec<Dependency>) -> ProviderFile {
        ProviderFile { project:p.into(),file:NewFile {version_id:v.into(),version_number:v.into(),
            url:String::new(),filename:format!("{v}.jar"),sha1:String::new(),size:0},deps }
    }
    fn root(project:&str,kind:&str)->Request {
        Request {source:"test".into(),project:project.into(),kind:kind.into(),world:None,version:None,enabled:None}
    }

    #[tokio::test]
    async fn pinned_hybrid_release_stays_in_the_requesting_world() {
        let tmp = ScratchDir::new(&std::env::temp_dir(),"pinned-world-dep").unwrap();
        let project = serde_json::json!({"id":"Library","project_type":"mod","loaders":["neoforge","datapack"]});
        let release = serde_json::json!({"id":"world-v","project_id":"Library","loaders":["datapack"],
            "files":[{"filename":"library.zip","primary":true}]});
        let mut request = root("Pack","dp"); request.world = Some("Ocean".into());
        let plan = resolve_with(tmp.path(), &mut ContentMeta::default(), &[request], |_,pid,kind,pin,_| {
            let item = match pid.as_str() {
                "Pack" => {
                    let (_, dp) = modrinth::dependency_project("Library", &project, Some(&release), &kind).unwrap();
                    candidate("Pack","root",vec![dep("Library",Some("world-v"),&dp)])
                }
                "Library" => {
                    assert_eq!(kind, "dp"); assert_eq!(pin.as_deref(), Some("world-v"));
                    candidate("Library","world-v",vec![])
                }
                _ => panic!("unexpected dependency"),
            };
            std::future::ready(Ok(item))
        }).await.unwrap();
        assert_eq!(plan.len(),2);
        assert!(plan.keys().all(|(_,_,dir)| dir=="saves/Ocean/datapacks"));
        let jar=serde_json::json!({"loaders":["neoforge"],"files":[{"filename":"library.jar"}]});
        assert_eq!(modrinth::dependency_project("Library",&project,Some(&jar),"dp").unwrap().1,"mod");
    }

    #[tokio::test]
    async fn replacing_a_dependency_respects_an_untouched_consumers_pin() {
        for stored in [false,true] {
            let tmp=ScratchDir::new(&std::env::temp_dir(),"reverse-deps").unwrap();
            let game=tmp.path();
            std::fs::create_dir(game.join("mods")).unwrap();
            let mut meta=ContentMeta::default();
            for (p,v) in [("A","A1"),("B","B1")] {
                let rel=format!("mods/{v}.jar");
                std::fs::write(game.join(&rel),b"inert fixture").unwrap();
                meta.files.insert(rel,Entry{source:"test".into(),project_id:p.into(),version_id:v.into(),
                    relations:(stored && p=="A").then(||vec![dep("B",Some("B1"),"mod")]),..Default::default()});
            }
            let mut queried=false;
            let plan=resolve_with(game,&mut meta,&[root("C","mod")],|_,p,_,v,existing|{
                if p=="A" {assert_eq!(v.as_deref(),Some("A1")); assert!(existing); queried=true;}
                std::future::ready(match p.as_str() {
                    "A"=>Ok(candidate("A","A1",vec![dep("B",Some("B1"),"mod")])),
                    "B"=>Ok(candidate("B","B2",vec![])),
                    "C"=>Ok(candidate("C","C1",vec![dep("B",Some("B2"),"mod")])),
                    _=>err("неожиданный проект")
                })
            }).await;
            assert!(plan.err().unwrap().to_string().contains("A1"));
            assert_eq!(queried,!stored);
            assert!(game.join("mods/B1.jar").is_file());
            assert!(!game.join("mods/B2.jar").exists());
        }
    }

    #[tokio::test]
    async fn resourcepack_dependency_reuses_installed_mod_in_correct_directory() {
        let tmp=ScratchDir::new(&std::env::temp_dir(),"cross-kind").unwrap();
        let game=tmp.path(); std::fs::create_dir(game.join("mods")).unwrap();
        std::fs::write(game.join("mods/cobblemon.jar"),b"inert").unwrap();
        let mut meta=ContentMeta::default();
        meta.files.insert("mods/cobblemon.jar".into(),Entry{source:"test".into(),project_id:"cobblemon".into(),
            version_id:"existing".into(),..Default::default()});
        let plan=resolve_with(game,&mut meta,&[root("music","rp")],|_,p,kind,pin,_| {
            std::future::ready(match p.as_str() {
                "music"=>Ok(candidate("music","music1",vec![dep("cobblemon",None,"mod")])),
                "cobblemon"=>{assert_eq!(kind,"mod"); assert_eq!(pin.as_deref(),Some("existing"));
                    Ok(candidate("cobblemon","existing",vec![]))}
                _=>err("неожиданный проект"),
            })
        }).await.unwrap();
        assert_eq!(plan.len(),2);
        assert!(plan.contains_key(&("test".into(),"cobblemon".into(),"mods".into())));
        assert!(plan.contains_key(&("test".into(),"music".into(),"resourcepacks".into())));
    }
}
