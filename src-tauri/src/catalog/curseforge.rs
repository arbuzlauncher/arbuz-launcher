//! CurseForge (ТЗ §10.2).

use super::{push_link, str_arr, str_of, strip_html, CatalogItem, ProjectDetails, SearchArgs, SearchResult};
use super::install::{Dependency, ProviderFile};
use super::NewFile;
use crate::error::{err, Res};
use crate::models::{Instance, Loader};
use crate::state::AppState;
use serde_json::Value;

const API: &str = "https://api.curseforge.com/v1";
/// Публичный прокси CurseForge API: тот же формат ответа, но без ключа.
/// Нужен, чтобы CurseForge работал сразу после установки, без настройки.
const API_PROXY: &str = "https://api.curse.tools/v1";

/// Базовый адрес API: со своим ключом — официальный, без него — прокси.
fn base_for(key: &str) -> &'static str {
    if key.trim().is_empty() {
        API_PROXY
    } else {
        API
    }
}

/// Базовый адрес API и ключ: со своим ключом — официальный API, без него — прокси.
pub(crate) async fn endpoint(state: &AppState) -> (String, Option<String>) {
    let k = state.config.lock().await.curseforge_api_key.trim().to_string();
    let base = base_for(&k);
    if k.is_empty() {
        (base.to_string(), None)
    } else {
        (base.to_string(), Some(k))
    }
}

/// GET к CurseForge; ключ отправляется только когда он задан.
pub(crate) fn get(state: &AppState, url: &str, key: &Option<String>) -> reqwest::RequestBuilder {
    let rb = state.http.get(url).header("Accept", "application/json");
    match key {
        Some(k) => rb.header("x-api-key", k),
        None => rb,
    }
}

/// POST к CurseForge; ключ отправляется только когда он задан.
pub(crate) fn post(state: &AppState, url: &str, key: &Option<String>) -> reqwest::RequestBuilder {
    let rb = state.http.post(url).header("Accept", "application/json");
    match key {
        Some(k) => rb.header("x-api-key", k),
        None => rb,
    }
}

fn class_id(kind: &str) -> u32 {
    match kind {
        "mod" => 6,
        "rp" => 12,
        "pk" => 4471,
        "sh" => 6552,
        "dp" => 6945,
        _ => 6,
    }
}

fn sort_field(sort: &str) -> u32 {
    match sort {
        "newest" => 11,
        "updated" => 3,
        _ => 6, // downloads
    }
}

/// Название загрузчика в терминах CurseForge (`gameVersions`).
fn loader_name(l: Loader) -> Option<&'static str> {
    match l {
        Loader::Forge => Some("Forge"),
        Loader::Fabric => Some("Fabric"),
        Loader::Quilt => Some("Quilt"),
        Loader::Neoforge => Some("NeoForge"),
        Loader::Vanilla => None,
    }
}

fn loader_type(l: Loader) -> Option<u32> {
    match l {
        Loader::Forge => Some(1),
        Loader::Fabric => Some(4),
        Loader::Quilt => Some(5),
        Loader::Neoforge => Some(6),
        Loader::Vanilla => None,
    }
}

/// `modLoaderType` передаём только для `mod`/`pk` и только при одном загрузчике.
fn search_loader_type(a: &SearchArgs) -> Option<u32> {
    if a.kind != "mod" && a.kind != "pk" {
        return None;
    }
    if a.loaders.len() != 1 {
        return None;
    }
    match a.loaders[0].to_lowercase().as_str() {
        "forge" => Some(1),
        "fabric" => Some(4),
        "quilt" => Some(5),
        "neoforge" => Some(6),
        _ => None,
    }
}

fn install_loader_type(kind: &str, l: Loader) -> Option<u32> {
    if kind != "mod" && kind != "pk" {
        return None;
    }
    loader_type(l)
}

/// `modLoaderType` по slug загрузчика (`fabric`, `forge`, …).
fn slug_loader_type(kind: &str, slug: &str) -> Option<u32> {
    if kind != "mod" && kind != "pk" {
        return None;
    }
    match slug.to_lowercase().as_str() {
        "forge" => Some(1),
        "fabric" => Some(4),
        "quilt" => Some(5),
        "neoforge" => Some(6),
        _ => None,
    }
}

/// Есть ли у проекта файл под версию игры и загрузчик профиля.
pub async fn has_file(
    state: &AppState,
    project_id: &str,
    kind: &str,
    loader: &str,
    mc: &str,
) -> Res<bool> {
    let (api, key) = endpoint(state).await;
    let mut url = format!("{api}/mods/{project_id}/files?pageSize=1");
    if !mc.is_empty() {
        url.push_str(&format!("&gameVersion={}", urlencoding::encode(mc)));
    }
    if let Some(t) = slug_loader_type(kind, loader) {
        url.push_str(&format!("&modLoaderType={t}"));
    }
    let v: Value = get(state, &url, &key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(v.get("data")
        .and_then(|x| x.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false))
}

fn str_list(v: &Value, key: &str, sub: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|c| c.get(sub).and_then(|x| x.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Ссылка на файл, когда API не отдаёт `downloadUrl`.
pub(crate) fn forgecdn_url(id: i64, name: &str) -> String {
    format!("https://edge.forgecdn.net/files/{}/{}/{}", id / 1000, id % 1000, name)
}

/// Домены CDN, с которых CurseForge отдаёт файлы.
const CDN_HOSTS: [&str; 3] = [
    "edge.forgecdn.net",
    "mediafilez.forgecdn.net",
    "media.forgecdn.net",
];

/// Ссылка ведёт на известный CDN CurseForge (только https).
pub(crate) fn is_cdn_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    CDN_HOSTS.iter().any(|h| host.eq_ignore_ascii_case(h))
}

/// CurseForge exposes a single loader facet; the categories in the frontend
/// belong to Modrinth. Never silently broaden a filtered request.
fn search_url(api: &str, a: &SearchArgs) -> Res<String> {
    let loader = search_loader_type(a);
    if !a.categories.is_empty() || a.loaders.len() > 1 ||
        (loader.is_none() && a.loaders.iter().any(|l| !l.eq_ignore_ascii_case("vanilla"))) {
        return err("CurseForge не поддерживает эту комбинацию фильтров");
    }
    let mut url = format!(
        "{api}/mods/search?gameId=432&classId={}&searchFilter={}&sortField={}&sortOrder=desc&pageSize=20&index={}",
        class_id(&a.kind),
        urlencoding::encode(&a.query),
        sort_field(&a.sort),
        a.offset
    );
    if let Some(v) = &a.mc_version {
        if !v.is_empty() {
            url.push_str(&format!("&gameVersion={}", urlencoding::encode(v)));
        }
    }
    if let Some(t) = loader {
        url.push_str(&format!("&modLoaderType={t}"));
    }

    Ok(url)
}

pub async fn search(state: &AppState, a: &SearchArgs) -> Res<SearchResult> {
    let (api, key) = endpoint(state).await;
    let url = search_url(&api, a)?;
    let v: Value = get(state, &url, &key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let total = v
        .pointer("/pagination/totalCount")
        .and_then(|x| x.as_u64())
        .unwrap_or(0);

    let mut hits = Vec::new();
    if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
        for m in arr {
            hits.push(CatalogItem {
                id: m
                    .get("id")
                    .and_then(|x| x.as_i64())
                    .map(|x| x.to_string())
                    .unwrap_or_default(),
                title: str_of(m, "name"),
                author: m
                    .pointer("/authors/0/name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                description: str_of(m, "summary"),
                downloads: m.get("downloadCount").and_then(|x| x.as_u64()).unwrap_or(0),
                loaders: Vec::new(),
                categories: str_list(m, "categories", "name"),
                icon_url: m
                    .pointer("/logo/thumbnailUrl")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                source: "curseforge".into(),
                kind: a.kind.clone(),
                installed: false,
            });
        }
    }
    Ok(SearchResult { hits, total })
}

#[cfg(test)]
mod search_filter_tests {
    use super::*;
    #[test]
    fn curseforge_never_broadens_supported_filters_or_returns_unfiltered_totals() {
        let mut a = SearchArgs { source:"curseforge".into(), kind:"mod".into(), query:"foo".into(),
            mc_version:Some("1.21".into()), sort:"updated".into(), loaders:vec!["Fabric".into()],
            categories:vec![], offset:40, instance_id:None };
        let url = search_url("https://fixture.invalid", &a).unwrap();
        for part in ["&modLoaderType=4", "&gameVersion=1.21", "&index=40"] { assert!(url.contains(part)); }
        a.loaders.push("Forge".into()); assert!(search_url("", &a).is_err());
        a.loaders = vec!["unknown".into()]; assert!(search_url("", &a).is_err());
        a.loaders = vec!["vanilla".into()]; assert!(!search_url("", &a).unwrap().contains("&modLoaderType"));
        a.loaders.clear(); a.categories.push("one".into()); assert!(search_url("", &a).is_err());
    }
}

/// Resolves only metadata, without touching the profile.
pub(super) async fn dependency_identity(state: &AppState, dep: &Dependency) -> Res<(String,String)> {
    let Some(id) = dep.project.parse::<u64>().ok().filter(|id| *id != 0) else {
        return err("Некорректный ID зависимости CurseForge");
    };
    let (api,key)=endpoint(state).await;
    let v:Value=get(state,&format!("{api}/mods/{id}"),&key).send().await?.error_for_status()?.json().await?;
    dependency_project(id, &v["data"])
}

fn dependency_project(id: u64, item: &Value) -> Res<(String, String)> {
    if item["id"].as_u64() != Some(id) {
        return err("CurseForge вернул другой проект зависимости");
    }
    let kind = match item["classId"].as_u64() {
        Some(6) => "mod", Some(12) => "rp", Some(6552) => "sh", Some(6945) => "dp",
        _ => return err(format!("Неподдерживаемый тип зависимости CurseForge: {id}")),
    };
    Ok((id.to_string(), kind.to_owned()))
}

pub(super) async fn resolve_install(
    state: &AppState,
    inst: &Instance,
    project: &str,
    kind: &str,
    version: Option<&str>,
    existing: bool, // metadata only for an exact release that is already on disk
) -> Res<ProviderFile> {
    let (api, key) = endpoint(state).await;
    candidate_at(state, inst, project, kind, version, existing, &api, &key).await?
        .ok_or_else(|| crate::error::AppError::Msg(format!("У проекта CurseForge {project} нет файла для этого профиля")))
}

// An empty, well-formed file list is normal during update discovery.
// Malformed responses, API errors and invalid pinned versions are not.
pub(super) async fn candidate_at(state: &AppState, inst: &Instance, project: &str,
    kind: &str, version: Option<&str>, existing: bool, api: &str, key: &Option<String>) -> Res<Option<ProviderFile>> {
    let Some(project_id) = project.parse::<i64>().ok().filter(|id| *id > 0) else {
        return err("Некорректный ID проекта CurseForge");
    };
    let url = if let Some(version) = version {
        let Some(id) = version.parse::<i64>().ok().filter(|id| *id > 0) else {
            return err("Некорректный ID файла CurseForge");
        };
        format!("{api}/mods/{project_id}/files/{id}")
    } else {
        let mut url = format!("{api}/mods/{project_id}/files?pageSize=50");
        if !inst.mc_version.is_empty() {
            url.push_str(&format!("&gameVersion={}", urlencoding::encode(&inst.mc_version)));
        }
        if let Some(t) = install_loader_type(kind, inst.loader) {
            url.push_str(&format!("&modLoaderType={t}"));
        }
        url
    };
    let response: Value = get(state, &url, key).send().await?.error_for_status()?.json().await?;
    let data = response.get("data").unwrap_or(&Value::Null);
    let loadable = |f: &Value| {
        let games = str_arr(f, "gameVersions");
        (inst.mc_version.is_empty() || games.contains(&inst.mc_version))
            && (!matches!(kind, "mod" | "pk")
                || loader_name(inst.loader).is_none_or(|name| games.iter().any(|g| g.eq_ignore_ascii_case(name))))
    };
    let file = if let Some(version) = version {
        if (!existing && !loadable(data))
            || data.get("id").and_then(Value::as_i64) != version.parse::<i64>().ok()
            || data.get("modId").and_then(Value::as_i64).is_some_and(|id| id != project_id)
        {
            return err(format!("Файл CurseForge {version} несовместим с этим профилем"));
        }
        data
    } else {
        let files = data.as_array().ok_or_else(|| crate::error::AppError::Msg("Неполный список файлов CurseForge".into()))?;
        for file in files {
            if !file.is_object() || !file["gameVersions"].is_array() || file["id"].as_i64().is_none()
                || file["modId"].as_i64().is_some_and(|id| id != project_id) {
                return err("Некорректная запись в списке файлов CurseForge");
            }
        }
        let Some(file) = files.iter().find(|f| loadable(f)) else { return Ok(None); };
        file
    };

    let filename = str_of(file, "fileName");
    let id = file.get("id").and_then(Value::as_i64).unwrap_or_default();
    if filename.is_empty() || id <= 0 {
        return err("У версии CurseForge нет файла для скачивания");
    }
    let sha1 = file.pointer("/hashes").and_then(Value::as_array)
        .and_then(|a| a.iter().find(|h| h.get("algo").and_then(Value::as_u64) == Some(1)))
        .and_then(|h| h.get("value").and_then(Value::as_str)).unwrap_or("").to_string();
    let url = match file.get("downloadUrl").and_then(Value::as_str) {
        Some(u) if !u.is_empty() && (key.is_some() || is_cdn_url(u)) => u.to_string(),
        _ => forgecdn_url(id, &filename),
    };
    let new = NewFile {
        version_id: id.to_string(),
        version_number: str_of(file, "displayName"),
        url,
        filename,
        sha1,
        size: file.get("fileLength").and_then(Value::as_u64).unwrap_or(0),
    };
    Ok(Some(ProviderFile { project: project_id.to_string(), file: new, deps: read_dependencies(file)? }))
}

fn read_dependencies(file: &Value) -> Res<Vec<Dependency>> {
    let mut out = Vec::new();
    if let Some(dependencies) = file.get("dependencies").and_then(Value::as_array) {
        for dep in dependencies {
            let required = match dep.get("relationType").and_then(Value::as_u64) {
                Some(3) => true,
                Some(5) => false,
                _ => continue,
            };
            let Some(project) = dep.get("modId").and_then(Value::as_i64).filter(|id| *id > 0) else {
                if required {
                    return err("В обязательной зависимости CurseForge нет ID проекта");
                }
                continue;
            };
            let version = dep.get("fileId").and_then(Value::as_i64).filter(|id| *id > 0)
                .map(|id| id.to_string());
            out.push(Dependency { project: project.to_string(), version, required, kind: String::new() });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curseforge_dependency_parser_keeps_required_and_incompatible() {
        let file = serde_json::json!({"dependencies":[
            {"modId":11,"relationType":3},
            {"modId":12,"fileId":121,"relationType":3},
            {"modId":13,"relationType":5},
            {"modId":14,"relationType":2},
            {"modId":15,"relationType":6}
        ]});
        let links = read_dependencies(&file).unwrap();
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].project, "11");
        assert!(links[0].required && links[0].version.is_none());
        assert_eq!(links[1].version.as_deref(), Some("121"));
        assert!(!links[2].required);
    }

    #[test]
    fn without_key_uses_public_proxy() {
        assert_eq!(base_for(""), API_PROXY);
        assert_eq!(base_for("   "), API_PROXY);
    }

    #[test]
    fn with_key_uses_official_api() {
        assert_eq!(base_for("$2a$10$abc"), API);
    }

    #[test]
    fn loader_names_match_curseforge_tags() {
        assert_eq!(loader_name(Loader::Fabric), Some("Fabric"));
        assert_eq!(loader_name(Loader::Forge), Some("Forge"));
        assert_eq!(loader_name(Loader::Neoforge), Some("NeoForge"));
        assert_eq!(loader_name(Loader::Quilt), Some("Quilt"));
        // У ванильного профиля загрузчика нет — фильтровать не по чему.
        assert_eq!(loader_name(Loader::Vanilla), None);
    }

    #[test]
    fn only_known_cdn_hosts_are_trusted() {
        assert!(is_cdn_url("https://edge.forgecdn.net/files/123/456/x.jar"));
        assert!(is_cdn_url("https://mediafilez.forgecdn.net/files/1/2/x.jar"));
        assert!(is_cdn_url("https://media.forgecdn.net/files/1/2/x.jar"));
        assert!(!is_cdn_url("http://edge.forgecdn.net/files/1/2/x.jar"));
        assert!(!is_cdn_url("https://evil.example/x.jar"));
        assert!(!is_cdn_url("https://edge.forgecdn.net.evil.example/x.jar"));
    }
}

/// Подробности проекта для страницы мода.
pub async fn project(state: &AppState, id: &str) -> Res<ProjectDetails> {
    let (base, key) = endpoint(state).await;
    let v: Value = get(state, &format!("{base}/mods/{id}"), &key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let d = &v["data"];
    let mut links = Vec::new();
    push_link(&mut links, "Исходный код", d["links"]["sourceUrl"].as_str());
    push_link(&mut links, "Багрепорты", d["links"]["issuesUrl"].as_str());
    push_link(&mut links, "Вики", d["links"]["wikiUrl"].as_str());
    // Полное описание приходит отдельным запросом и в виде HTML.
    let body = match get(state, &format!("{base}/mods/{id}/description"), &key).send().await {
        Ok(r) => match r.json::<Value>().await {
            Ok(j) => strip_html(j.get("data").and_then(|x| x.as_str()).unwrap_or("")),
            Err(_) => String::new(),
        },
        Err(_) => String::new(),
    };
    Ok(ProjectDetails {
        id: id.to_string(),
        source: "curseforge".to_string(),
        title: str_of(d, "name"),
        description: str_of(d, "summary"),
        body,
        downloads: d.get("downloadCount").and_then(|x| x.as_u64()).unwrap_or(0),
        icon_url: d["logo"]["url"]
            .as_str()
            .or_else(|| d["logo"]["thumbnailUrl"].as_str())
            .map(str::to_string),
        links,
    })
}
#[cfg(test)]
mod dependency_class_tests {
    use super::*;
    #[test]
    fn only_known_project_class_and_own_id_can_choose_destination() {
        assert_eq!(dependency_project(42,&serde_json::json!({"id":42,"classId":12})).unwrap().1,"rp");
        assert!(dependency_project(42,&serde_json::json!({"id":19,"classId":6})).is_err());
        assert!(dependency_project(42,&serde_json::json!({"id":42,"classId":9837})).is_err());
    }
}
