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
        if !v.is_empty() && !super::any_version(&a.kind) {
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

/// Версии проекта, отфильтрованные по загрузчику и версии игры профиля.
async fn versions(c: &reqwest::Client, project_id: &str, kind: &str, inst: &Instance) -> Res<Vec<Value>> {
    let mut q: Vec<String> = Vec::new();
    // Для rp/dp/sh параметр `loaders` не передаём (ТЗ §10.1, п. 1).
    if kind == "mod" || kind == "pk" {
        if let Some(l) = loader_slug(inst.loader) {
            q.push(format!(
                "loaders={}",
                urlencoding::encode(&serde_json::to_string(&[l])?)
            ));
        }
    }
    // Ресурс-паки и шейдеры от версии игры не зависят — фильтр не ставим.
    if !super::any_version(kind) {
        q.push(format!(
            "game_versions={}",
            urlencoding::encode(&serde_json::to_string(&[inst.mc_version.clone()])?)
        ));
    }
    let url = format!("{API}/project/{project_id}/version?{}", q.join("&"));

    let v: Value = c.get(&url).send().await?.error_for_status()?.json().await?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

/// Совместима ли версия с профилем: та же версия игры и тот же загрузчик.
fn compatible(v: &Value, kind: &str, inst: &Instance) -> bool {
    // Текстуры и шейдеры подходят к любой версии игры.
    if super::any_version(kind) {
        return true;
    }
    let games = str_arr(v, "game_versions");
    if !games.iter().any(|g| g == &inst.mc_version) {
        return false;
    }
    if kind == "mod" || kind == "pk" {
        let Some(l) = loader_slug(inst.loader) else {
            return false;
        };
        let loaders = str_arr(v, "loaders");
        if !loaders.iter().any(|x| x == l) {
            return false;
        }
    }
    true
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
    let mut q: Vec<String> = Vec::new();
    if (kind == "mod" || kind == "pk") && !loader.is_empty() {
        q.push(format!(
            "loaders={}",
            urlencoding::encode(&serde_json::to_string(&[loader])?)
        ));
    }
    if !super::any_version(kind) && !mc.is_empty() {
        q.push(format!(
            "game_versions={}",
            urlencoding::encode(&serde_json::to_string(&[mc])?)
        ));
    }
    let url = format!("{API}/project/{project_id}/version?{}", q.join("&"));
    let v: Value = c.get(&url).send().await?.error_for_status()?.json().await?;
    let list = v.as_array().cloned().unwrap_or_default();
    Ok(list.iter().any(|v| {
        v.get("files")
            .and_then(|f| f.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false)
    }))
}

/// Основной файл версии: с `primary == true`, иначе первый.
fn primary_file(v: &Value) -> Option<&Value> {
    let files = v.get("files")?.as_array()?;
    files
        .iter()
        .find(|f| f.get("primary").and_then(|x| x.as_bool()).unwrap_or(false))
        .or_else(|| files.first())
}

fn new_file(v: &Value) -> Option<NewFile> {
    let f = primary_file(v)?;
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

/// Разрешаем конкретный релиз и его зависимости до скачивания файлов.
pub(super) async fn resolve_install(
    c: &reqwest::Client,
    inst: &Instance,
    project: &str,
    kind: &str,
    version: Option<&str>,
) -> Res<ProviderFile> {
    let candidate = match version {
        Some(id) => {
            let url = format!("{API}/version/{}", urlencoding::encode(id));
            let v: Value = c.get(url).send().await?.error_for_status()?.json().await?;
            if !compatible(&v, kind, inst) {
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
    let Some(file) = new_file(&candidate).filter(|f| !f.version_id.is_empty() && !pid.is_empty()) else {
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
            out.push(Dependency { project, version, required });
        }
    }
    Ok(out)
}

/// Иконки проектов с CDN Modrinth: `project_id -> url`.
///
/// Иконка — украшение, поэтому ошибки сети не пробрасываем: вернём пустую карту.
pub async fn project_icons(c: &reqwest::Client, ids: &[String]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let Ok(ids_json) = serde_json::to_string(ids) else {
        return out;
    };
    let url = format!("{API}/projects?ids={}", urlencoding::encode(&ids_json));
    let Ok(resp) = c.get(&url).send().await else {
        return out;
    };
    let Ok(list) = resp.json::<Vec<Value>>().await else {
        return out;
    };
    for p in list {
        let (Some(id), Some(icon)) = (
            p.get("id").and_then(|x| x.as_str()),
            p.get("icon_url").and_then(|x| x.as_str()),
        ) else {
            continue;
        };
        if !id.is_empty() && !icon.is_empty() {
            out.insert(id.to_string(), icon.to_string());
        }
    }
    out
}

/// Файлы, для которых вышла новая версия (только записи Modrinth).
pub async fn resolve_updates(
    state: &AppState,
    inst: &Instance,
    meta: &ContentMeta,
) -> Res<Vec<(String, NewFile)>> {
    let hashes: Vec<String> = meta
        .files
        .values()
        .filter(|e| e.source == "modrinth" && !e.sha1.is_empty())
        .map(|e| e.sha1.clone())
        .collect();
    if hashes.is_empty() {
        return Ok(Vec::new());
    }

    let mut body = json!({ "hashes": hashes, "algorithm": "sha1" });
    if let Some(l) = loader_slug(inst.loader) {
        body["loaders"] = json!([l]);
    }
    body["game_versions"] = json!([inst.mc_version]);

    let v: Value = state
        .http
        .post(format!("{API}/version_files/update"))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let mut out = Vec::new();
    for (file, entry) in &meta.files {
        if entry.source != "modrinth" || entry.sha1.is_empty() {
            continue;
        }
        let Some(ver) = v.get(&entry.sha1) else {
            continue;
        };
        let Some(new) = new_file(ver) else {
            continue;
        };
        if new.sha1.is_empty() || new.sha1.eq_ignore_ascii_case(&entry.sha1) {
            continue;
        }
        out.push((file.clone(), new));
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
