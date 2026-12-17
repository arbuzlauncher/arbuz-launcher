use crate::error::*;
use crate::http::{download_all, Dl};
use crate::paths;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const RESOURCES_URL: &str = "https://resources.download.minecraft.net";

#[derive(serde::Deserialize)]
struct IndexFile {
    objects: HashMap<String, AssetObj>,
    #[serde(rename = "virtual", default)]
    virtual_layout: bool,
    #[serde(default)]
    map_to_resources: bool,
}

#[derive(serde::Deserialize)]
struct AssetObj {
    hash: String,
    size: u64,
}

pub(crate) struct Plan {
    pub downloads: Vec<Dl>,
    named: Vec<(PathBuf, String)>,
    virtual_dir: Option<PathBuf>,
    resources_dir: Option<PathBuf>,
}

impl Plan {
    pub fn game_assets(&self) -> PathBuf {
        self.virtual_dir
            .as_ref()
            .or(self.resources_dir.as_ref())
            .cloned()
            .unwrap_or_else(paths::assets_dir)
    }

    /// Legacy clients need logical names as well as the content-addressed cache.
    /// Copy rather than hardlink into game dirs: games can modify their files.
    pub fn materialize_legacy(self) -> Res<()> {
        for (rel, hash) in self.named {
            let src = paths::assets_objects_dir().join(&hash[..2]).join(&hash);
            for root in [&self.virtual_dir, &self.resources_dir]
                .into_iter()
                .flatten()
            {
                let target = licensed_asset_path(root, &rel)?;
                materialize(&src, &target)?;
            }
        }
        Ok(())
    }
}

fn licensed_asset_path(root: &Path, rel: &Path) -> Res<PathBuf> {
    // Legacy resource names come from metadata. Never follow a symlink inside
    // the named asset view when publishing downloaded files.
    std::fs::create_dir_all(root)?;
    let mut target = std::fs::canonicalize(root)?;
    for component in rel.iter() {
        target.push(component);
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            #[cfg(windows)]
            let is_link = {
                use std::os::windows::fs::MetadataExt;
                meta.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let is_link = meta.file_type().is_symlink();
            if is_link {
                return err("Путь ресурса Minecraft ведёт через символическую ссылку");
            }
        }
    }
    Ok(target)
}

fn materialize(src: &Path, target: &Path) -> Res<()> {
    let Some(parent) = target.parent() else {
        return err("Некорректное имя ресурса Minecraft");
    };
    if target.is_file() && std::fs::read(target)? == std::fs::read(src)? {
        return Ok(());
    }
    let stage = paths::TempDir::new_in(parent, "asset")?;
    let staged_file = stage.path().join("asset");
    std::fs::copy(src, &staged_file)?;
    std::fs::rename(staged_file, target)?;
    Ok(())
}

/// Download and validate the metadata before preparing asset jobs.
pub async fn plan(
    app: &tauri::AppHandle,
    http: &reqwest::Client,
    id: &str,
    idx: &crate::mojang::versions::AssetIndex,
    lo: f32,
) -> Res<Plan> {
    if !crate::mojang::versions::valid_metadata_id(&idx.id) {
        return err("Некорректный индекс ресурсов Minecraft");
    }
    let index_path = paths::assets_indexes_dir().join(format!("{}.json", idx.id));
    download_all(
        app,
        http,
        id,
        vec![Dl {
            url: idx.url.clone(),
            path: index_path.clone(),
            sha1: idx.sha1.clone(),
            sha256: None,
            size: idx.size,
        }],
        lo,
        lo + 1.0,
    )
    .await?;
    let text = tokio::fs::read_to_string(&index_path).await?;
    let parsed: IndexFile = serde_json::from_str(&text)?;
    let virtual_dir = parsed
        .virtual_layout
        .then(|| paths::assets_dir().join("virtual").join(&idx.id));
    let resources_dir = parsed
        .map_to_resources
        .then(|| paths::instance_minecraft_dir(id).join("resources"));
    let mut downloads = Vec::with_capacity(parsed.objects.len());
    let mut named = Vec::new();
    let mut seen = HashSet::new();
    for (name, obj) in parsed.objects {
        if obj.hash.len() != 40 || !obj.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return err("Некорректная контрольная сумма ресурса Minecraft");
        }
        let hash = obj.hash.to_ascii_lowercase();
        if virtual_dir.is_some() || resources_dir.is_some() {
            let rel = crate::content::safe_rel(&name)
                .ok_or_else(|| AppError::Msg("Некорректный путь ресурса Minecraft".into()))?;
            named.push((rel, hash.clone()));
        }
        if seen.insert(hash.clone()) {
            let prefix = &hash[..2];
            downloads.push(Dl {
                url: format!("{RESOURCES_URL}/{prefix}/{hash}"),
                path: paths::assets_objects_dir().join(prefix).join(&hash),
                sha1: Some(hash),
                sha256: None,
                size: obj.size,
            });
        }
    }
    Ok(Plan {
        downloads,
        named,
        virtual_dir,
        resources_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_legacy_layout_flags_and_names() {
        let idx: IndexFile = serde_json::from_str(r#"{"virtual":true,"map_to_resources":true,"objects":{"music/test.ogg":{"hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":3}}}"#).unwrap();
        assert!(idx.virtual_layout && idx.map_to_resources);
        assert!(idx.objects.contains_key("music/test.ogg"));
    }
}
