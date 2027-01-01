//! Modrinth (ТЗ §10.1).

use super::{loader_slug, push_link, str_arr, str_of, CatalogItem, NewFile, ProjectDetails, SearchArgs, SearchResult};
use super::install::{Dependency, ProviderFile};
use crate::content::ContentMeta;
use crate::error::{err, Res};
use crate::models::Instance;
use crate::state::AppState;
use serde_json::{json, Value};
use std::collections::HashMap;

const API: &str = "https://api.modrinth.com/v2";

/// Загрузчики, которые Modrinth возвращает в общем списке `categories`.
const KNOWN_LOADERS: [&str; 4] = ["fabric", "forge", "neoforge", "quilt"];

fn project_type(kind: &str) -> &'static str {
    match kind {
        "mod" => "mod",
        "dp" => "datapack",
        "rp" => "resourcepack",
        "pk" => "modpack",
        "sh" => "shader",
        _ => "mod",
    }
}

/// Русская метка категории из макета -> slug Modrinth.
fn slug(cat: &str) -> String {
    match cat {
        "Оптимизация" => "optimization".into(),
        "Технологии" => "technology".into(),
        "Утилиты" => "utility".into(),
        "Графика" => "decoration".into(),
        "Приключения" => "adventure".into(),
        other => other.to_lowercase(),
    }
}

pub async fn search(c: &reqwest::Client, a: &SearchArgs) -> Res<SearchResult> {
    let mut facets: Vec<Vec<String>> = vec![vec![format!("project_type:{}", project_type(&a.kind))]];
    // Загрузчик имеет смысл только для модов и сборок: у текстур-паков,
    // шейдеров и датапаков его нет — иначе поиск вернёт пустоту.
    if !a.loaders.is_empty() && matches!(a.kind.as_str(), "mod" | "pk") {
        facets.push(
            a.loaders
                .iter()
                .map(|l| format!("categories:{}", l.to_lowercase()))
                .collect(),
        );
    }
    if let Some(v) = &a.mc_version {
        if !v.is_empty() {
            facets.push(vec![format!("versions:{v}")]);
        }
    }
    for cat in &a.categories {
        facets.push(vec![format!("categories:{}", slug(cat))]);
    }

    let index = match a.sort.as_str() {
        "downloads" | "newest" | "updated" => a.sort.as_str(),
        _ => "relevance",
    };
    let url = format!(
        "{API}/search?query={}&facets={}&limit=20&offset={}&index={}",
        urlencoding::encode(&a.query),
        urlencoding::encode(&serde_json::to_string(&facets)?),
        a.offset,
        index
    );

    let v: Value = c.get(&url).send().await?.error_for_status()?.json().await?;
    let total = v.get("total_hits").and_then(|x| x.as_u64()).unwrap_or(0);

    let mut hits = Vec::new();
    if let Some(arr) = v.get("hits").and_then(|x| x.as_array()) {
        for h in arr {
            let cats = str_arr(h, "categories");
            hits.push(CatalogItem {
                id: str_of(h, "project_id"),
                title: str_of(h, "title"),
                author: str_of(h, "author"),
                description: str_of(h, "description"),
                downloads: h.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0),
                loaders: cats
                    .iter()
                    .filter(|c| KNOWN_LOADERS.contains(&c.as_str()))
                    .cloned()
                    .collect(),
                categories: cats,
                icon_url: h.get("icon_url").and_then(|x| x.as_str()).map(str::to_string),
                source: "modrinth".into(),
                kind: a.kind.clone(),
                installed: false,
            });
        }
    }
    Ok(SearchResult { hits, total })
}

// A datapack is an artifact type, not the profile's mod loader. Hybrid projects
// publish independent mod JARs and datapack ZIPs under the same project ID.
fn required_loader<'a>(kind: &str, profile: Option<&'a str>) -> Option<&'a str> {
    match kind { "dp" => Some("datapack"), "mod" | "pk" => profile, _ => None }
}

fn versions_url(project_id: &str, kind: &str, profile: Option<&str>, mc: &str) -> Res<String> {
    let mut q = Vec::new();
    if let Some(loader) = required_loader(kind, profile) {
        q.push(format!("loaders={}", urlencoding::encode(&serde_json::to_string(&[loader])?)));
    }
    if !mc.is_empty() {
        q.push(format!("game_versions={}", urlencoding::encode(&serde_json::to_string(&[mc])?)));
    }
    Ok(format!("{API}/project/{}/version?{}", urlencoding::encode(project_id), q.join("&")))
}

async fn versions(c: &reqwest::Client, project_id: &str, kind: &str, inst: &Instance) -> Res<Vec<Value>> {
    let url = versions_url(project_id, kind, loader_slug(inst.loader), &inst.mc_version)?;
    let v: Value = c.get(url).send().await?.error_for_status()?.json().await?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

fn matches_filters(v: &Value, kind: &str, profile: Option<&str>, mc: &str) -> bool {
    (mc.is_empty() || str_arr(v, "game_versions").iter().any(|g| g == mc))
        && required_loader(kind, profile).is_none_or(|l| str_arr(v, "loaders").iter().any(|g| g == l))
        && (kind != "dp" || primary_file(v, kind).is_some())
}

fn compatible(v: &Value, kind: &str, inst: &Instance) -> bool {
    let loader = loader_slug(inst.loader);
    (!matches!(kind, "mod" | "pk") || loader.is_some())
        && matches_filters(v, kind, loader, &inst.mc_version)
}

/// Первая release-версия, иначе первая доступная — среди совместимых.
fn pick_version<'a>(list: &'a [Value], kind: &str, inst: &Instance) -> Option<&'a Value> {
    let ok: Vec<&Value> = list.iter().filter(|v| compatible(v, kind, inst)).collect();
    ok.iter()
        .find(|v| str_of(v, "version_type") == "release")
        .or_else(|| ok.first())
        .copied()
}

/// Есть ли у проекта файл под версию игры и загрузчик профиля.
pub async fn has_file(
    c: &reqwest::Client,
    project_id: &str,
    kind: &str,
    loader: &str,
    mc: &str,
) -> Res<bool> {
    let loader = (!loader.is_empty()).then_some(loader);
    let url = versions_url(project_id, kind, loader, mc)?;
    let v: Value = c.get(url).send().await?.error_for_status()?.json().await?;
    Ok(v.as_array().is_some_and(|versions| versions.iter().any(|v|
        matches_filters(v, kind, loader, mc) && primary_file(v, kind).is_some())))
}

/// Select an installable file of the requested kind; do not rename a mod JAR
/// to make it look like a world datapack.
fn primary_file<'a>(v: &'a Value, kind: &str) -> Option<&'a Value> {
    let files = v.get("files")?.as_array()?;
    let hybrid = kind == "mod" && str_arr(v, "loaders").iter().any(|l| l == "datapack");
    let eligible = |f: &&Value| match (kind,hybrid) {
        ("dp",_) => f["filename"].as_str().is_some_and(|n| n.to_ascii_lowercase().ends_with(".zip")),
        ("mod",true) => f["filename"].as_str().is_some_and(|n| n.to_ascii_lowercase().ends_with(".jar")),
        _ => true,
    };
    files.iter().filter(eligible).find(|f| f["primary"].as_bool() == Some(true))
        .or_else(|| files.iter().find(eligible))
}

fn new_file(v: &Value, kind: &str) -> Option<NewFile> {
    let f = primary_file(v, kind)?;
    let url = str_of(f, "url");
    let filename = str_of(f, "filename");
    if url.is_empty() || filename.is_empty() {
        return None;
    }
    Some(NewFile {
        version_id: str_of(v, "id"),
        version_number: str_of(v, "version_number"),
        url,
        filename,
        sha1: f
            .pointer("/hashes/sha1")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        size: f.get("size").and_then(|x| x.as_u64()).unwrap_or(0),
    })
}

/// Resolve the dependency's own type; it need not be the parent's type.
pub(super) async fn dependency_identity(c: &reqwest::Client, dep: &Dependency, parent_kind: &str) -> Res<(String,String)> {
    let release = if let Some(id) = &dep.version {
        let v: Value = c.get(format!("{API}/version/{}",urlencoding::encode(id))).send().await?.error_for_status()?.json().await?;
        if v["id"].as_str() != Some(id.as_str()) || (!dep.project.is_empty() && v["project_id"].as_str() != Some(dep.project.as_str())) {
            return err("Ответ Modrinth указывает другую версию или проект зависимости");
        }
        Some(v)
    } else { None };
    let pid = release.as_ref().and_then(|v| v["project_id"].as_str()).unwrap_or(&dep.project);
    if pid.is_empty() { return err("Неизвестный проект зависимости"); }
    let project:Value = c.get(format!("{API}/project/{}",urlencoding::encode(pid))).send().await?.error_for_status()?.json().await?;
    dependency_project(pid, &project, release.as_ref(), parent_kind)
}

pub(super) fn dependency_project(pid: &str, project: &Value, pinned: Option<&Value>, parent_kind: &str) -> Res<(String, String)> {
    if project["id"].as_str() != Some(pid) {
        return err("Modrinth вернул другой проект зависимости");
    }
    let loaders = str_arr(pinned.unwrap_or(project), "loaders");
    let dp = loaders.iter().any(|l| l == "datapack");
    // On v2 datapacks are commonly projects of type "mod". Use the loaders
    // of the exact release, not the union of every release of the project.
    let world_format = dp && (loaders.len() == 1 || parent_kind == "dp")
        && pinned.is_none_or(|v| primary_file(v, "dp").is_some());
    let kind = match project["project_type"].as_str() {
        Some("mod") if world_format => "dp",
        Some("mod") => "mod",
        Some("datapack") => "dp",
        Some("resourcepack") => "rp",
        Some("shader") => "sh",
        _ => return err(format!("Неподдерживаемый тип зависимости Modrinth: {pid}")),
    };
    Ok((pid.to_owned(), kind.to_owned()))
}

/// Разрешаем конкретный релиз и его зависимости до скачивания файлов.
pub(super) async fn resolve_install(
    c: &reqwest::Client,
    inst: &Instance,
    project: &str,
    kind: &str,
    version: Option<&str>,
    existing: bool, // metadata only for an exact release that is already on disk
) -> Res<ProviderFile> {
    let candidate = match version {
        Some(id) => {
            let url = format!("{API}/version/{}", urlencoding::encode(id));
            let v: Value = c.get(url).send().await?.error_for_status()?.json().await?;
            if (!existing && !compatible(&v, kind, inst))
                || (kind == "dp" && !matches_filters(&v, kind, None, "")) {
                return err(format!("Версия Modrinth {id} несовместима с этим профилем"));
            }
            if v.get("id").and_then(Value::as_str) != Some(id)
                || (!project.is_empty() && v.get("project_id").and_then(Value::as_str) != Some(project))
            {
                return err("Версия Modrinth не принадлежит запрошенному проекту");
            }
            v
        }
        None if project.is_empty() => return err("В зависимости Modrinth не указан проект или версия"),
        None => {
            let list = versions(c, project, kind, inst).await?;
            let Some(v) = pick_version(&list, kind, inst) else {
                return err(format!("У проекта Modrinth {project} нет версии для этого профиля"));
            };
            v.clone()
        }
    };
    let pid = str_of(&candidate, "project_id");
    let Some(file) = new_file(&candidate, kind).filter(|f| !f.version_id.is_empty() && !pid.is_empty()) else {
        return err("У версии Modrinth нет файла для скачивания");
    };
    Ok(ProviderFile { project: pid, file, deps: read_dependencies(&candidate)? })
}

fn read_dependencies(version: &Value) -> Res<Vec<Dependency>> {
    let mut out = Vec::new();
    if let Some(dependencies) = version.get("dependencies").and_then(Value::as_array) {
        for dep in dependencies {
            let required = match dep.get("dependency_type").and_then(Value::as_str) {
                Some("required") => true,
                Some("incompatible") => false,
                _ => continue,
            };
            let project = str_of(dep, "project_id");
            let version = dep.get("version_id").and_then(Value::as_str)
                .filter(|s| !s.is_empty()).map(str::to_string);
            if project.is_empty() && version.is_none() {
                if required {
                    return err("В обязательной зависимости Modrinth нет ID");
                }
                continue;
            }
            out.push(Dependency { project, version, required, kind: String::new() });
        }
    }
    Ok(out)
}

pub(crate) const ICON_BATCH: usize = 100;

#[derive(serde::Deserialize)]
struct ProjectIcon {
    #[serde(default)]
    id: String,
    icon_url: Option<String>,
}

fn unique_icon_ids(ids: &[String]) -> Vec<&str> {
    let mut ids: Vec<_> = ids.iter().map(String::as_str).filter(|id| {
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Иконки проектов с CDN Modrinth: `project_id -> url`.
///
/// Иконка — украшение, поэтому ошибки сети не пробрасываем: вернём пустую карту.
pub async fn project_icons(c: &reqwest::Client, ids: &[String]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for batch in unique_icon_ids(ids).chunks(ICON_BATCH) {
        let Ok(ids_json) = serde_json::to_string(batch) else { continue };
        let url = format!("{API}/projects?ids={}", urlencoding::encode(&ids_json));
        let Ok(resp) = c.get(&url).timeout(std::time::Duration::from_secs(8)).send().await else {
            continue;
        };
        if !resp.status().is_success() { continue; }
        // Skip descriptions, galleries and version history during deserialization.
        let Ok(list) = resp.json::<Vec<ProjectIcon>>().await else { continue };
        for project in list {
            if let Some(url) = project.icon_url.filter(|url| !url.is_empty()) {
                if batch.binary_search(&project.id.as_str()).is_ok() {
                    out.insert(project.id, url);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn icon_requests_are_bounded_and_duplicate_free() {
        let mut ids = (0..205).map(|i| format!("id{i}")).collect::<Vec<_>>();
        ids.extend(["id0".into(), "".into(), "x".repeat(65), "path/part".into()]);
        let unique = unique_icon_ids(&ids);
        assert_eq!(unique.chunks(ICON_BATCH).map(<[_]>::len).collect::<Vec<_>>(), [100, 100, 5]);
        let projects: Vec<ProjectIcon> = serde_json::from_value(json!([
            {"id":"id0","body":"unused","versions":["v1","v2"],"icon_url":"https://cdn.modrinth.com/fixture.png"},
            {"id":"id1","icon_url":null},
            {"id":"id2"}
        ])).unwrap();
        assert_eq!(projects[0].icon_url.as_deref(), Some("https://cdn.modrinth.com/fixture.png"));
        assert!(projects[1..].iter().all(|project| project.icon_url.is_none()));
    }
}

fn update_loaders(kind:&str, loader:crate::models::Loader)->Vec<&'static str>{
    match kind {"mod"=>loader_slug(loader).into_iter().collect(),"rp"=>vec!["minecraft"],"dp"=>vec!["datapack"],_=>vec![]}
}

/// Файлы, для которых вышла новая версия (только записи Modrinth).
pub async fn resolve_updates(
    state: &AppState,
    inst: &Instance,
    meta: &ContentMeta,
    errors: &mut Vec<String>,
) -> Res<Vec<(String, NewFile)>> {
    let mut groups:std::collections::BTreeMap<String,Vec<(&String,&crate::content::Entry)>>=std::collections::BTreeMap::new();
    for (rel,e) in &meta.files {
        if e.source=="modrinth" && !e.sha1.is_empty() {
            let (kind,_) = super::install::update_target(rel)?;
            groups.entry(kind).or_default().push((rel,e));
        }
    }
    let mut out=Vec::new();
    for (kind,entries) in groups {
        for batch in entries.chunks(100) {
            let hashes:Vec<_>=batch.iter().map(|(_,e)|&e.sha1).collect();
            let mut body=json!({"hashes":hashes,"algorithm":"sha1","game_versions":[inst.mc_version]});
            // Distinguish the content format (datapack or resourcepack) from the profile mod loader.
            body["loaders"]=json!(update_loaders(&kind,inst.loader));
            let response: Res<Value> = async { Ok(state.http.post(format!("{API}/version_files/update")).json(&body)
                .send().await?.error_for_status()?.json().await?) }.await;
            let response = match response { Ok(v) => v, Err(e) => { errors.push(format!("Modrinth ({kind}): {e}")); continue; } };
            let Some(result) = response.as_object() else { errors.push(format!("Modrinth ({kind}): неполный ответ")); continue; };
            for &(file,e) in batch {
                let Some(v)=result.get(&e.sha1) else {continue;};
                if v["project_id"].as_str()!=Some(e.project_id.as_str()) || !compatible(v,&kind,inst) {continue;}
                let Some(new)=new_file(v, &kind) else {continue;};
                if !new.sha1.is_empty() && !new.sha1.eq_ignore_ascii_case(&e.sha1) {out.push((file.to_owned(),new));}
            }
        }
    }
    Ok(out)
}

/// Подробности проекта для страницы мода.
pub async fn project(c: &reqwest::Client, id: &str) -> Res<ProjectDetails> {
    let url = format!("{API}/project/{}", urlencoding::encode(id));
    let v: Value = c.get(&url).send().await?.error_for_status()?.json().await?;
    let mut links = Vec::new();
    push_link(&mut links, "Исходный код", v.get("source_url").and_then(|x| x.as_str()));
    push_link(&mut links, "Багрепорты", v.get("issues_url").and_then(|x| x.as_str()));
    push_link(&mut links, "Вики", v.get("wiki_url").and_then(|x| x.as_str()));
    push_link(&mut links, "Discord", v.get("discord_url").and_then(|x| x.as_str()));
    if let Some(ds) = v.get("donation_urls").and_then(|x| x.as_array()) {
        for d in ds {
            let platform = str_of(d, "platform");
            let label = if platform.is_empty() {
                "Пожертвования".to_string()
            } else {
                format!("Пожертвования: {platform}")
            };
            push_link(&mut links, &label, d.get("url").and_then(|x| x.as_str()));
        }
    }
    Ok(ProjectDetails {
        id: id.to_string(),
        source: "modrinth".to_string(),
        title: str_of(&v, "title"),
        description: str_of(&v, "description"),
        body: str_of(&v, "body"),
        downloads: v.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0),
        icon_url: v.get("icon_url").and_then(|x| x.as_str()).map(str::to_string),
        links,
    })
}
#[cfg(test)]
mod dependency_tests {
    use super::*;

    #[test]
    fn resourcepacks_choose_the_authors_compatible_file() {
        let inst: Instance = serde_json::from_value(json!({"id":"fixture","name":"Fixture","mcVersion":"1.20.1","loader":"vanilla","biome":"plains","ramMinMb":128,"ramMaxMb":512,"javaMajor":17,"jvmArgs":"","width":640,"height":480,"fullscreen":false,"playtimeSec":0,"playtimeDays":{},"created":0})).unwrap();
        let versions = vec![
            json!({"id":"26-1","version_type":"release","game_versions":["26.1"]}),
            json!({"id":"1-20","version_type":"release","game_versions":["1.20.1","1.20.2"]})
        ];
        assert_eq!(pick_version(&versions,"rp",&inst).unwrap()["id"], "1-20");
        assert!(pick_version(&versions[..1],"rp",&inst).is_none());
    }

    #[test]
    fn hybrid_datapack_uses_the_world_zip_not_the_loader_mod() {
        let inst: Instance = serde_json::from_value(json!({"id":"fixture","name":"Fixture","mcVersion":"1.21.1","loader":"neoforge","biome":"plains","ramMinMb":128,"ramMaxMb":512,"javaMajor":21,"jvmArgs":"","width":640,"height":480,"fullscreen":false,"playtimeSec":0,"playtimeDays":{},"created":0})).unwrap();
        let release = |id: &str, loader: &str, filename: &str| json!({"id":id,"version_type":"release","game_versions":["1.21.1"],"loaders":[loader],"files":[{"filename":filename,"url":"https://example.invalid/file","primary":true}]});
        let candidates = [release("n","neoforge","worldgen.jar"),release("d","datapack","worldgen.zip")];
        assert!(!compatible(&candidates[0], "dp", &inst));
        assert_eq!(pick_version(&candidates, "dp", &inst).unwrap()["id"], "d");
        assert!(compatible(&candidates[0], "mod", &inst));
        assert!(!matches_filters(&release("x","datapack","wrong.jar"), "dp", None, "1.21.1"));
        assert!(!matches_filters(&release("x","neoforge","misleading.zip"), "dp", None, ""));
        assert!(versions_url("hybrid", "dp", Some("neoforge"), "1.21.1").unwrap().contains("loaders=%5B%22datapack%22%5D"));
    }

    #[test]
    fn resolves_each_dependency_using_its_own_project_type() {
        let project=json!({"id":"MdwFAVRL","project_type":"mod","loaders":["fabric","neoforge"]});
        assert_eq!(dependency_project("MdwFAVRL",&project,None,"mod").unwrap().1,"mod");
        assert!(dependency_project("unrelated",&project,None,"mod").is_err());
    }

    #[test]
    fn read_dependencies_retains_version_only_pins() {
        let version = serde_json::json!({"dependencies":[
            {"project_id":null,"version_id":"pinned","dependency_type":"required"},
            {"project_id":"required-project","version_id":null,"dependency_type":"required"},
            {"project_id":"conflict","version_id":"only-this","dependency_type":"incompatible"},
            {"project_id":"optional","dependency_type":"optional"}
        ]});
        let links = read_dependencies(&version).unwrap();
        assert_eq!(links.len(), 3);
        assert!(links[0].project.is_empty() && links[0].required);
        assert_eq!(links[0].version.as_deref(), Some("pinned"));
        assert!(!links[2].required);
    }

}


#[cfg(test)]
mod update_filter_tests {
  use super::*;
  use crate::models::Loader;
  #[test]
  fn fabric_profile_does_not_apply_fabric_to_all_content(){
    assert_eq!(update_loaders("rp",Loader::Fabric),["minecraft"]);assert_eq!(update_loaders("mod",Loader::Fabric),["fabric"]);
    assert_eq!(update_loaders("dp",Loader::Fabric),["datapack"]);assert!(update_loaders("sh",Loader::Fabric).is_empty());
  }
}
