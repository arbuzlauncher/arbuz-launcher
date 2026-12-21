//! Каталог контента: Modrinth и CurseForge (ТЗ §10).

pub mod curseforge;
pub mod modrinth;
mod install;
pub(crate) use install::{install_all, Request as InstallRequest};

use crate::content;
use crate::error::{err, Res};
use crate::models::Loader;
use crate::state::AppState;
use crate::store;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tauri::AppHandle;

/// Прогресс установки из каталога идёт под этим id, пока профиля ещё нет.
pub const PACK_ID: &str = "pack";

/// Id прогресса скачивания контента в профиль.
///
/// Отдельный от id профиля: иначе фронтенд принимает установку мода за запуск
/// игры и кнопка «Играть» навсегда застревает на «Запуск Java… 100%».
pub(crate) fn content_progress_id(instance_id: &str) -> String {
    format!("content:{instance_id}")
}

/// Есть ли у проекта файл под профиль (версия игры + загрузчик).
///
/// `None` — проверить не удалось (сеть, чужой ответ): вызывающий решает сам.
pub async fn has_file(
    state: &AppState,
    source: &str,
    project_id: &str,
    kind: &str,
    loader: &str,
    mc: &str,
) -> Option<bool> {
    let res = match source {
        "modrinth" => modrinth::has_file(&state.http, project_id, kind, loader, mc).await,
        "curseforge" => curseforge::has_file(state, project_id, kind, loader, mc).await,
        _ => return None,
    };
    res.ok()
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SearchArgs {
    pub source: String,
    pub kind: String,
    pub query: String,
    #[serde(default)]
    pub loaders: Vec<String>,
    #[serde(default)]
    pub mc_version: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub offset: u32,
    /// downloads | newest | updated
    #[serde(default)]
    pub sort: String,
    #[serde(default)]
    pub instance_id: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CatalogItem {
    pub id: String,
    pub title: String,
    pub author: String,
    pub description: String,
    pub downloads: u64,
    pub loaders: Vec<String>,
    pub categories: Vec<String>,
    pub icon_url: Option<String>,
    pub source: String,
    pub kind: String,
    pub installed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub hits: Vec<CatalogItem>,
    pub total: u64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub file: String,
    pub name: String,
    pub new_version: String,
    pub choice: UpdateChoice,
}

/// The exact installed receipt and target confirmed in the UI. Display
/// names and path alone are not authorization for a different version.
#[derive(Serialize, serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateChoice {
    pub(crate) file: String,
    source: String,
    project_id: String,
    current_version_id: String,
    current_sha1: String,
    version_id: String,
}

/// Ссылка проекта: исходники, баг-трекер, Discord, пожертвования.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProjectLink {
    pub label: String,
    pub url: String,
}

/// Подробности проекта для страницы мода.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDetails {
    pub id: String,
    pub source: String,
    pub title: String,
    pub description: String,
    pub body: String,
    pub downloads: u64,
    pub icon_url: Option<String>,
    pub links: Vec<ProjectLink>,
}

/// Добавляет ссылку, если адрес непустой.
pub(crate) fn push_link(links: &mut Vec<ProjectLink>, label: &str, url: Option<&str>) {
    if let Some(u) = url.map(str::trim).filter(|u| !u.is_empty()) {
        links.push(ProjectLink {
            label: label.to_string(),
            url: u.to_string(),
        });
    }
}

/// Грубо вырезает теги: описания CurseForge приходят HTML-ом. Блочные теги
/// превращаем в переводы строк, чтобы абзацы не слипались (описание потом
/// рендерится как Markdown).
pub(crate) fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut tag = String::new();
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' => {
                in_tag = false;
                let raw = tag.trim();
                let closing = raw.starts_with('/');
                let name = raw
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let block = matches!(
                    name.as_str(),
                    "p" | "div"
                        | "li"
                        | "tr"
                        | "ul"
                        | "ol"
                        | "table"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                );
                if block || (!closing && matches!(name.as_str(), "br" | "hr")) {
                    out.push('\n');
                } else if closing && name == "td" {
                    out.push(' ');
                }
            }
            _ if in_tag => tag.push(ch),
            _ => out.push(ch),
        }
    }

    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");

    // Схлопываем повторяющиеся пустые строки.
    let mut res = String::with_capacity(decoded.len());
    let mut blank = false;
    for line in decoded.lines() {
        let l = line.trim_end();
        if l.trim().is_empty() {
            if blank {
                continue;
            }
            blank = true;
        } else {
            blank = false;
        }
        res.push_str(l);
        res.push('\n');
    }
    res.trim().to_string()
}

/// Страница проекта (мод, сборка, шейдер…) для выбранного источника.
pub async fn project(state: &AppState, source: &str, id: &str) -> Res<ProjectDetails> {
    match source {
        "curseforge" => curseforge::project(state, id).await,
        "ftb" => crate::ftb::project(state, id).await,
        _ => modrinth::project(&state.http, id).await,
    }
}

/// Обновление, найденное для одного файла профиля.
#[derive(Clone)]
pub(crate) struct NewFile {
    pub version_id: String,
    pub version_number: String,
    pub url: String,
    pub filename: String,
    pub sha1: String,
    pub size: u64,
}

/// Slug загрузчика в терминах Modrinth. У Vanilla его нет.
pub(crate) fn loader_slug(l: Loader) -> Option<&'static str> {
    match l {
        Loader::Fabric => Some("fabric"),
        Loader::Forge => Some("forge"),
        Loader::Neoforge => Some("neoforge"),
        Loader::Quilt => Some("quilt"),
        Loader::Vanilla => None,
    }
}

/// Папка назначения внутри `minecraft/` для вида контента.
pub(crate) fn dest_dir(kind: &str, world: Option<&str>) -> Res<String> {
    Ok(match kind {
        "mod" => "mods".to_string(),
        "rp" => "resourcepacks".to_string(),
        "sh" => "shaderpacks".to_string(),
        "dp" => {
            let w = match world {
                Some(w) if !w.trim().is_empty() => w,
                _ => return err("Выберите мир"),
            };
            format!("saves/{w}/datapacks")
        }
        _ => return err("Неизвестный вид контента"),
    })
}

pub(crate) fn str_of(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

pub(crate) fn str_arr(v: &serde_json::Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Поиск по каталогу выбранного источника.
pub async fn search(state: &AppState, args: SearchArgs) -> Res<SearchResult> {
    let mut res = match args.source.as_str() {
        "modrinth" => modrinth::search(&state.http, &args).await?,
        "curseforge" => curseforge::search(state, &args).await?,
        "ftb" => crate::ftb::search(state, &args).await?,
        _ => return err("Неизвестный источник"),
    };

    // A receipt alone is not an installation. Datapacks require world-scoped state.
    if let Some(id) = &args.instance_id {
        if !matches!(args.kind.as_str(),"pk"|"dp") {
            let meta = content::load_meta(id).await;
            let game = crate::paths::instance_minecraft_dir(id);
            let visible: HashSet<String> = res.hits.iter().map(|h| h.id.clone()).collect();
            let installed = tokio::task::spawn_blocking(move || {
                installed_hits(&game, &meta, &visible, &args.source, &args.kind)
            }).await??;
            for h in &mut res.hits { h.installed = installed.contains(&h.id); }
        }
    }
    Ok(res)
}

fn installed_hits(
    game: &std::path::Path, meta: &content::ContentMeta, visible: &HashSet<String>,
    source: &str, kind: &str,
) -> Res<HashSet<String>> {
    let mut installed = HashSet::new();
    for (rel, entry) in &meta.files {
        if entry.source == source && visible.contains(&entry.project_id)
            && install::update_target(rel).is_ok_and(|(k, _)| k == kind)
            && matches!(receipt_status(game, rel, entry)?, ReceiptStatus::Confirmed) {
            installed.insert(entry.project_id.clone());
        }
    }
    Ok(installed)
}

/// Дополняет контент иконками проектов Modrinth, если своей в архиве нет.
pub async fn fill_icons(c: &reqwest::Client, items: &mut [content::ContentItem]) {
    let ids: Vec<String> = items
        .iter()
        .filter(|i| i.icon.is_none() && i.source.as_deref() == Some("modrinth"))
        .filter_map(|i| i.project_id.clone())
        .collect();
    if ids.is_empty() {
        return;
    }
    let icons = modrinth::project_icons(c, &ids).await;
    for i in items.iter_mut() {
        if i.icon.is_some() || i.source.as_deref() != Some("modrinth") {
            continue;
        }
        if let Some(url) = i.project_id.as_ref().and_then(|p| icons.get(p)) {
            i.icon_url = Some(url.clone());
        }
    }
}

/// Установка элемента каталога (включая его обязательные зависимости).
pub async fn install(
    app: &AppHandle,
    state: &AppState,
    instance_id: &str,
    source: &str,
    project_id: &str,
    kind: &str,
    world: Option<String>,
) -> Res<()> {
    install_all(app, state, instance_id, vec![InstallRequest {
        source: source.into(), project: project_id.into(),
        kind: kind.into(), world, version: None, enabled: None,
    }]).await?;
    Ok(())
}

#[derive(Default)]
struct Candidates {
    files: Vec<(String, NewFile)>,
    errors: Vec<String>,
}

#[derive(Serialize, Default)]
pub struct UpdateReport {
    pub updates: Vec<UpdateInfo>,
    pub errors: Vec<String>,
}

enum ReceiptStatus { Missing, Unconfirmed, Confirmed }

fn receipt_status(game: &std::path::Path, rel: &str, entry: &content::Entry) -> Res<ReceiptStatus> {
    let path = content::safe_join(game, rel)?;
    let alternate = content::safe_join(game, &format!("{rel}.disabled"))?;
    let on = content::existing_file(&path)?;
    let off = content::existing_file(&alternate)?;
    let status = match (on, off) {
        (false, false) => ReceiptStatus::Missing,
        // Both actual files cannot be assigned to this one logical receipt.
        (true, true) => ReceiptStatus::Unconfirmed,
        _ if entry.sha1.is_empty() => ReceiptStatus::Unconfirmed,
        _ if content::receipt_matches(if on { &path } else { &alternate }, entry)? => ReceiptStatus::Confirmed,
        _ => ReceiptStatus::Unconfirmed,
    };
    Ok(status)
}

fn installed_update_receipts(game: &std::path::Path, mut meta: content::ContentMeta)
    -> Res<(content::ContentMeta, Vec<String>)> {
    let mut skipped = Vec::new();
    let mut errors = Vec::new();
    for (rel, entry) in &meta.files {
        match receipt_status(game, rel, entry)? {
            ReceiptStatus::Confirmed => continue,
            ReceiptStatus::Missing => {}
            ReceiptStatus::Unconfirmed => errors.push(format!("{rel}: не удалось подтвердить установленную копию. Сохраните локальный файл отдельно и переустановите из каталога.")),
        }
        skipped.push(rel.clone());
    }
    for rel in skipped { meta.files.remove(&rel); }
    errors.sort();
    Ok((meta, errors))
}

async fn provider_updates(state: &AppState, inst: &crate::models::Instance, meta: &content::ContentMeta) -> Res<Candidates> {
    let game = crate::paths::instance_minecraft_dir(&inst.id);
    let meta = meta.clone();
    let (installed, mut errors) = tokio::task::spawn_blocking(move || installed_update_receipts(&game, meta)).await??;
    if installed.files.is_empty() {
        return Ok(Candidates { files: Vec::new(), errors });
    }
    let (api, key) = curseforge::endpoint(state).await;
    let mut report = provider_updates_at(state, inst, &installed, &api, &key).await?;
    report.errors.append(&mut errors);
    report.errors.sort();
    Ok(report)
}

async fn provider_updates_at(state: &AppState, inst: &crate::models::Instance, meta: &content::ContentMeta,
    cf_api: &str, cf_key: &Option<String>) -> Res<Candidates> {
    use futures_util::{stream, StreamExt};
    let mut result = Candidates::default();
    result.files = modrinth::resolve_updates(state, inst, meta, &mut result.errors).await?;
    let mut projects = std::collections::BTreeMap::<_,Vec<_>>::new();
    for (rel,e) in &meta.files {
        if e.source=="curseforge" {
            projects.entry((e.project_id.clone(), install::update_target(rel)?.0)).or_default().push(rel.clone());
        }
    }
    let mut responses = stream::iter(projects).map(|((project,kind),entries)| async move {
        let response = curseforge::candidate_at(state,inst,&project,&kind,None,false,cf_api,cf_key).await;
        (project,entries,response)
    }).buffer_unordered(6);
    while let Some((project, entries, response)) = responses.next().await {
        let new = match response {
            Ok(Some(p)) => p.file, Ok(None) => continue,
            Err(e) => { result.errors.push(format!("CurseForge {project}: {e}")); continue; }
        };
        for rel in entries {
            let entry = &meta.files[&rel];
            let Ok(current) = entry.version_id.parse::<i64>() else {
                result.errors.push(format!("{rel}: не указан ID установленного файла CurseForge")); continue;
            };
            if new.version_id.parse::<i64>().is_ok_and(|id| id > current)
                && (new.sha1.is_empty() || !new.sha1.eq_ignore_ascii_case(&entry.sha1)) {
                result.files.push((rel,new.clone()));
            }
        }
    }
    result.files.sort_by(|a,b| a.0.cmp(&b.0));
    result.errors.sort(); result.errors.dedup();
    Ok(result)
}

/// Missing index is normal on a fresh profile; do not turn a broken index
/// into a successful empty check, nor silently overwrite the original.
pub async fn check_updates(state: &AppState, id: &str) -> Res<UpdateReport> {
    let inst = store::read_instance(id).await?;
    let meta: content::ContentMeta = store::read_json(&crate::paths::instance_content_json(id)).await
        .map_err(|e| crate::error::AppError::Msg(format!("Не удалось прочитать content.json: {e}")))?;
    let found = provider_updates(state, &inst, &meta).await?;
    Ok(UpdateReport {
        updates: found.files.into_iter().filter_map(|(file,new)| {
            let from = meta.files.get(&file)?;
            let choice = UpdateChoice {
                file: file.clone(),
                source: from.source.clone(),
                project_id: from.project_id.clone(),
                current_version_id: from.version_id.clone(),
                current_sha1: from.sha1.clone(),
                version_id: new.version_id,
            };
            Some(UpdateInfo { file, name: new.filename, new_version: new.version_number, choice })
        }).collect(),
        errors: found.errors,
    })
}

fn confirmed_update_requests(game: &std::path::Path, meta: &content::ContentMeta, selected: Vec<UpdateChoice>)
    -> Res<(Vec<InstallRequest>, std::collections::BTreeSet<String>)> {
    let mut requests = Vec::with_capacity(selected.len());
    let mut required_existing = std::collections::BTreeSet::new();
    for choice in selected {
        let stale = || crate::error::AppError::Msg(format!(
            "Обновление {} устарело. Проверьте обновления ещё раз.", choice.file
        ));
        let from = meta.files.get(&choice.file).ok_or_else(stale)?;
        if from.source != choice.source || from.project_id != choice.project_id
            || from.version_id != choice.current_version_id
            || !from.sha1.eq_ignore_ascii_case(&choice.current_sha1)
            || choice.version_id.is_empty() || choice.version_id == from.version_id
            || !matches!(receipt_status(game, &choice.file, from)?, ReceiptStatus::Confirmed)
            || !required_existing.insert(choice.file.clone()) {
            return Err(stale());
        }
        let (kind, world) = install::update_target(&choice.file)?;
        requests.push(InstallRequest {
            source: choice.source, project: choice.project_id,
            kind, world, version: Some(choice.version_id), enabled: None,
        });
    }
    Ok((requests, required_existing))
}

/// Revalidate the installed files and use only confirmed exact versions.
/// The exact-version install path checks runtime compatibility and dependencies;
/// it never falls back to the provider's more recent suggested version.
pub async fn apply_updates(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    selected: Vec<UpdateChoice>,
) -> Res<u32> {
    let operation = state.lock_profile_operation(id).await;
    if state.running.lock().await.contains_key(id) {
        return err("Завершите игру перед обновлением контента");
    }
    let inst = store::read_instance(id).await?;
    let meta: content::ContentMeta = store::read_json(&crate::paths::instance_content_json(id)).await?;
    let game = crate::paths::instance_minecraft_dir(id);
    let (requests, required_existing) = tokio::task::spawn_blocking(move || {
        confirmed_update_requests(&game, &meta, selected)
    }).await??;
    install::install_locked(app, state, &inst, requests, operation, required_existing).await
}

#[cfg(test)]
mod update_report_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[tokio::test]
    async fn valid_empty_cf_list_is_not_an_error_and_a_failed_project_preserves_working_updates() {
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api=format!("http://{}",listener.local_addr().unwrap());
        let server=std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut sock,_)=listener.accept().unwrap();
                let mut line=String::new(); BufReader::new(&sock).read_line(&mut line).unwrap();
                let (code,body)=if line.contains("/mods/777/files?") {
                    ("200 OK",r#"{"data":[{"displayName":"V2","id":2000,"modId":777,"fileName":"healthy.zip","gameVersions":["1.21.1"]}]}"#)
                } else if line.contains("/mods/778/files?") {
                    ("200 OK",r#"{"data":[]}"#)
                } else { ("503 Service Unavailable","unavailable") };
                write!(sock,"HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let (inst,_)=crate::packs::stage_profile("Fixture","1.21.1",Loader::Vanilla,None).await.unwrap();
        let mut state=AppState::default(); state.http=reqwest::Client::builder().no_proxy().build().unwrap();
        let mut meta=content::ContentMeta::default();
        for id in ["777","778","779"] {
            meta.files.insert(format!("resourcepacks/{id}.zip"),content::Entry{source:"curseforge".into(),
                project_id:id.into(),version_id:"1000".into(),..Default::default()});
        }
        let found=provider_updates_at(&state,&inst,&meta,&api,&None).await.unwrap();
        assert_eq!(found.files.len(),1); assert_eq!(found.files[0].1.version_id,"2000");
        assert_eq!(found.errors.len(),1); assert!(found.errors[0].contains("779") && found.errors[0].contains("503"));
        meta.files.retain(|file, _| file == "resourcepacks/777.zip");
        let selected = provider_updates_at(&state,&inst,&meta,&api,&None).await.unwrap();
        assert_eq!(selected.files.len(),1); assert!(selected.errors.is_empty());
        server.join().unwrap();
    }

    #[tokio::test]
    async fn disappeared_content_cannot_be_discovered_as_an_update_but_disabled_content_can() {
        let (inst,stage)=crate::packs::stage_profile("Removed", "1.21.1", Loader::Vanilla,None).await.unwrap();
        let inst=crate::packs::publish_profile(inst,stage).await.unwrap();
        let game=crate::paths::instance_minecraft_dir(&inst.id);
        let mut meta=content::ContentMeta::default();
        let rel="resourcepacks/art.zip";
        let on=game.join(rel);
        let off=game.join(format!("{rel}.disabled"));
        std::fs::write(&on,b"vendor bytes").unwrap();
        meta.files.insert(rel.into(),content::Entry{source:"curseforge".into(),project_id:"774".into(),version_id:"1000".into(),
            sha1:content::file_sha1(&on).unwrap(),..Default::default()});
        content::save_meta(&inst.id,&meta).await.unwrap();
        std::fs::rename(&on,&off).unwrap();
        let (installed, warnings)=installed_update_receipts(&game,meta.clone()).unwrap();
        assert!(warnings.is_empty());
        assert!(installed.files.contains_key(rel));
        std::fs::remove_file(&off).unwrap();
        // Force even a regressed provider query to stay on loopback; a good
        // check never connects to this proxy at all.
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy=reqwest::Proxy::all(format!("http://{}",listener.local_addr().unwrap())).unwrap();
        let mut state=AppState::default();
        state.http=reqwest::Client::builder().proxy(proxy)
            .timeout(std::time::Duration::from_secs(1)).build().unwrap();
        let result=check_updates(&state,&inst.id).await.unwrap();
        assert!(result.updates.is_empty() && result.errors.is_empty());
        assert_eq!(listener.accept().unwrap_err().kind(),std::io::ErrorKind::WouldBlock);
        assert!(content::load_meta(&inst.id).await.files.contains_key(rel)); // no destructive cleanup
        // Non-missing IO errors are not an empty/healthy check.
        let wrong=game.join("bad-root");
        std::fs::write(&wrong,b"not a directory").unwrap();
        assert!(installed_update_receipts(&wrong,meta).is_err());
    }

    #[tokio::test]
    async fn a_broken_content_index_is_not_a_clean_update_check() {
        let (inst,stage)=crate::packs::stage_profile("Fresh","1.21.1",Loader::Vanilla,None).await.unwrap();
        let inst=crate::packs::publish_profile(inst,stage).await.unwrap();
        let state=AppState::default();
        let clean=check_updates(&state,&inst.id).await.unwrap();
        assert!(clean.updates.is_empty() && clean.errors.is_empty());
        let path=crate::paths::instance_content_json(&inst.id);
        let damaged=br#"{"files":{"opened":"#;
        std::fs::write(&path,damaged).unwrap();
        assert!(check_updates(&state,&inst.id).await.err().unwrap().to_string().contains("content.json"));
        assert_eq!(std::fs::read(path).unwrap(),damaged);
    }
}

#[cfg(test)]
mod installed_receipt_tests {
    use super::*;
    #[test]
    fn search_and_discovery_do_not_attribute_a_same_named_player_copy() {
        let temp = tempfile::tempdir().unwrap();
        let rel = "resourcepacks/art.zip";
        let path = temp.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"released bytes").unwrap();
        let mut meta = content::ContentMeta::default();
        meta.files.insert(rel.to_owned(), content::Entry {
            source: "modrinth".into(), project_id: "art".into(), version_id: "v1".into(),
            sha1: content::file_sha1(&path).unwrap(), ..Default::default()
        });
        let visible = HashSet::from(["art".to_owned()]);
        assert!(installed_hits(temp.path(), &meta, &visible, "modrinth", "rp").unwrap().contains("art"));
        std::fs::write(&path, b"personal bytes").unwrap();
        assert!(installed_hits(temp.path(), &meta, &visible, "modrinth", "rp").unwrap().is_empty());
        let (installed, problems) = installed_update_receipts(temp.path(), meta.clone()).unwrap();
        assert!(installed.files.is_empty() && problems.len() == 1 && problems[0].contains(rel));
        assert_eq!(std::fs::read(&path).unwrap(), b"personal bytes");
        assert!(meta.files.contains_key(rel));
        std::fs::remove_file(&path).unwrap();
        let (installed, problems) = installed_update_receipts(temp.path(), meta).unwrap();
        assert!(installed.files.is_empty() && problems.is_empty());
    }

    #[test]
    fn confirmed_update_carries_exact_version_and_refuses_changed_receipt_or_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let rel = "resourcepacks/art.zip";
        let path = temp.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"original vendor").unwrap();
        let mut meta = content::ContentMeta::default();
        let sha1 = content::file_sha1(&path).unwrap();
        let choice = UpdateChoice {
            file: rel.into(), source: "curseforge".into(), project_id: "777".into(),
            current_version_id: "1000".into(), current_sha1: sha1.clone(), version_id: "2000".into(),
        };
        meta.files.insert(rel.to_owned(), content::Entry {
            source: "curseforge".into(), project_id: "777".into(), version_id: "1000".into(),
            sha1, ..Default::default()
        });
        let (requests, required) = confirmed_update_requests(temp.path(), &meta, vec![choice.clone()]).unwrap();
        assert_eq!(requests[0].version.as_deref(), Some("2000"));
        assert!(required.contains(rel) && requests[0].enabled.is_none());
        assert!(confirmed_update_requests(temp.path(), &meta, vec![choice.clone(), choice.clone()]).is_err());
        meta.files.get_mut(rel).unwrap().project_id = "779".into();
        assert!(confirmed_update_requests(temp.path(), &meta, vec![choice.clone()]).is_err());
        meta.files.get_mut(rel).unwrap().project_id = "777".into();
        std::fs::write(&path, b"local modification").unwrap();
        assert!(confirmed_update_requests(temp.path(), &meta, vec![choice]).is_err());
    }

    #[test]
    fn search_requires_the_physical_active_or_disabled_artifact() {
        let temp = tempfile::tempdir().unwrap();
        let kind = "rp";
        let mut meta = content::ContentMeta::default();
        for (project, source) in [("missing", "curseforge"), ("on", "curseforge"),
                                  ("off", "curseforge"), ("other", "modrinth")] {
            meta.files.insert(format!("resourcepacks/{project}.zip"), content::Entry {
                source: source.into(), project_id: project.into(), ..Default::default()
            });
        }
        let dir = temp.path().join("resourcepacks");
        std::fs::create_dir(&dir).unwrap();
        for file in ["on.zip", "off.zip.disabled", "other.zip"] {
            let path = dir.join(file);
            std::fs::write(&path, b"fixture").unwrap();
            let rel = format!("resourcepacks/{}", file.trim_end_matches(".disabled"));
            meta.files.get_mut(&rel).unwrap().sha1 = content::file_sha1(&path).unwrap();
        }
        let visible = ["missing","on","off","other"].map(str::to_string).into_iter().collect();
        let actual = installed_hits(temp.path(), &meta, &visible, "curseforge", kind).unwrap();
        assert_eq!(actual, HashSet::from(["on".to_string(),"off".to_string()]));
    }
}
