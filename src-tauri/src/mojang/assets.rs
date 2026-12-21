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
        self.materialize_at(&paths::assets_objects_dir())
    }

    fn materialize_at(self, objects: &Path) -> Res<()> {
        // The shared virtual tree belongs to the launcher. An instance's
        // resources directory does not: it can contain manually edited sounds
        // or belong to an external installation. Existing copies have never
        // had ownership receipts, so don't assume any of them can be replaced.
        if let Some(root) = &self.virtual_dir {
            for (rel, hash) in &self.named {
                let src = objects.join(&hash[..2]).join(hash);
                let target = licensed_asset_path(root, rel)?;
                materialize(&src, &target)?;
            }
        }
        if let Some(root) = &self.resources_dir {
            fill_missing_resources(root, objects, self.named)?;
        }
        Ok(())
    }
}

fn fill_missing_resources(root: &Path, objects: &Path, mut named: Vec<(PathBuf, String)>) -> Res<()> {
    // Prepare all copies before publishing any to the profile. A missing source
    // or incompatible target later in the index can't leave earlier changes
    // to existing resources, or an incomplete newly copied resource file.
    named.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut pending = Vec::new();
    for (rel, hash) in named {
        let target = licensed_asset_path(root, &rel)?;
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.is_file() => continue,
            Ok(_) => return err(format!("Путь ресурса Minecraft не является файлом: {}", target.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let parent = target.parent().ok_or_else(||
            AppError::Msg("Некорректное имя ресурса Minecraft".into()))?;
        std::fs::create_dir_all(parent)?;
        let staged = tempfile::Builder::new().prefix(".arbuz-asset-").tempfile_in(parent)?;
        let src = objects.join(&hash[..2]).join(&hash);
        if let Err(e) = std::fs::copy(&src, staged.path()) {
            if e.kind() == std::io::ErrorKind::NotFound && !src.exists() {
                return err(format!("Ресурс Minecraft {} исчез после проверки. Повторите запуск, чтобы восстановить его.", target.display()));
            }
            return Err(e.into());
        }
        // Closing the handle here avoids holding a descriptor for every asset.
        pending.push((staged.into_temp_path(), target));
    }
    for (staged, target) in pending {
        match staged.persist_noclobber(&target) {
            Ok(()) => {}
            // If another copy appeared after staging, preserve it as well.
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists &&
                std::fs::symlink_metadata(&target).is_ok_and(|m| m.is_file()) => {}
            Err(e) => return Err(e.error.into()),
        }
    }
    Ok(())
}

fn licensed_asset_path(root: &Path, rel: &Path) -> Res<PathBuf> {
    // Legacy resource names come from metadata. Never follow a symlink inside
    // the named asset view when publishing downloaded files.
    std::fs::create_dir_all(root)?;
    inspect_asset_path(root, rel)
}

fn inspect_asset_path(root: &Path, rel: &Path) -> Res<PathBuf> {
    let mut target = std::fs::canonicalize(root)?;
    let mut components = rel.iter().peekable();
    while let Some(component) = components.next() {
        target.push(component);
        let meta = match std::fs::symlink_metadata(&target) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(meta) = meta {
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
            if components.peek().is_some() && !meta.is_dir() {
                return err(format!("Путь ресурса Minecraft не является папкой: {}", target.display()));
            }
        }
    }
    Ok(target)
}

fn resource_present(root: &Path, rel: &Path) -> Res<bool> {
    // Planning is read-only. An absent legacy resources directory does not
    // prevent us from planning the objects needed to populate it later.
    match std::fs::metadata(root) {
        Ok(meta) if meta.is_dir() => {},
        Ok(_) => return err(format!("Путь ресурсов Minecraft не является папкой: {}", root.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    let path = inspect_asset_path(root, rel)?;
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => err(format!("Путь ресурса Minecraft не является файлом: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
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
    build_plan(parsed, virtual_dir, resources_dir, &paths::assets_objects_dir())
}

fn build_plan(
    parsed: IndexFile,
    virtual_dir: Option<PathBuf>,
    resources_dir: Option<PathBuf>,
    objects_dir: &Path,
) -> Res<Plan> {
    let mut downloads = Vec::with_capacity(parsed.objects.len());
    let mut named = Vec::new();
    let mut seen = HashSet::new();
    for (name, obj) in parsed.objects {
        if obj.hash.len() != 40 || !obj.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return err("Некорректная контрольная сумма ресурса Minecraft");
        }
        let hash = obj.hash.to_ascii_lowercase();
        let mut need_object = true;
        if virtual_dir.is_some() || resources_dir.is_some() {
            let rel = crate::content::safe_rel(&name)
                .ok_or_else(|| AppError::Msg("Некорректный путь ресурса Minecraft".into()))?;
            if virtual_dir.is_none() {
                if let Some(root) = &resources_dir {
                    need_object = !resource_present(root, &rel)?;
                }
            }
            named.push((rel, hash.clone()));
        }
        // A shared virtual view always needs the object's verified bytes,
        // as does a missing resource even if another local name uses its hash.
        if need_object && seen.insert(hash.clone()) {
            let prefix = &hash[..2];
            downloads.push(Dl {
                url: format!("{RESOURCES_URL}/{prefix}/{hash}"),
                path: objects_dir.join(prefix).join(&hash),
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
    fn a_late_bad_resource_does_not_replace_local_bytes_and_a_retry_fills_only_missing() {
        let temp = tempfile::tempdir().unwrap();
        let objects = temp.path().join("objects");
        let private = temp.path().join("external-game").join("resources");
        let virtual_dir = temp.path().join("virtual");
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        for (h, bytes) in [(&a, b"vanilla sound"), (&b, b"other vanilla")] {
            let item = objects.join(&h[..2]).join(h);
            std::fs::create_dir_all(item.parent().unwrap()).unwrap();
            std::fs::write(item, bytes).unwrap();
        }
        std::fs::create_dir_all(&private).unwrap();
        let custom = private.join("a-local.ogg");
        let new = private.join("b-missing.ogg");
        let blocked = private.join("z-folder");
        std::fs::write(&custom, b"custom").unwrap();
        std::fs::write(&blocked, b"not a directory").unwrap();
        let plan = |virtual_view: bool| Plan {
            downloads: vec![],
            named: vec![
                ("a-local.ogg".into(), a.clone()),
                ("b-missing.ogg".into(), b.clone()),
                ("z-folder/track.ogg".into(), b.clone()),
            ],
            virtual_dir: virtual_view.then(|| virtual_dir.clone()),
            resources_dir: Some(private.clone()),
        };
        assert!(plan(false).materialize_at(&objects).is_err());
        assert_eq!(std::fs::read(&custom).unwrap(), b"custom");
        assert!(!new.exists(), "staged copies were not published");
        assert_eq!(std::fs::read(&blocked).unwrap(), b"not a directory");

        std::fs::remove_file(&blocked).unwrap();
        plan(true).materialize_at(&objects).unwrap();
        assert_eq!(std::fs::read(&custom).unwrap(), b"custom");
        assert_eq!(std::fs::read(&new).unwrap(), b"other vanilla");
        assert_eq!(std::fs::read(blocked.join("track.ogg")).unwrap(), b"other vanilla");
        assert_eq!(std::fs::read(virtual_dir.join("a-local.ogg")).unwrap(), b"vanilla sound");

        std::fs::write(&new, b"user edited after first launch").unwrap();
        plan(true).materialize_at(&objects).unwrap();
        assert_eq!(std::fs::read(new).unwrap(), b"user edited after first launch");
    }

    #[test]
    fn resources_only_needs_objects_only_for_names_not_already_present() {
        let temp = tempfile::tempdir().unwrap();
        let private = temp.path().join("resources");
        let objects = temp.path().join("objects");
        let virtual_dir = temp.path().join("virtual");
        let local = private.join("sound/tone.ogg");
        let a = "a".repeat(40);
        let fixture = |duplicate: bool| {
            let item = || AssetObj { hash: a.clone(), size: 12 };
            let mut rows = HashMap::from([("sound/tone.ogg".into(), item())]);
            if duplicate { rows.insert("sound/other.ogg".into(), item()); }
            IndexFile { objects: rows, virtual_layout: false, map_to_resources: true }
        };
        let build = |duplicate: bool, shared: bool| build_plan(fixture(duplicate),
            shared.then(|| virtual_dir.clone()), Some(private.clone()), &objects).unwrap();
        assert_eq!(build(false,false).downloads.len(), 1);
        assert!(!private.exists(), "planning does not create the resources tree");
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, b"local fixture").unwrap();
        let plan = build(false,false);
        assert!(plan.downloads.is_empty());
        plan.materialize_at(&objects).unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"local fixture");
        assert_eq!(build(false,true).downloads.len(), 1);
        assert_eq!(build(true,false).downloads.len(), 1);
        let queued = build(false,false);
        std::fs::remove_file(&local).unwrap();
        assert!(queued.materialize_at(&objects).unwrap_err().to_string().contains("Повторите запуск"));
        assert!(!local.exists());
    }

    #[test]
    fn preserves_legacy_layout_flags_and_names() {
        let idx: IndexFile = serde_json::from_str(r#"{"virtual":true,"map_to_resources":true,"objects":{"music/test.ogg":{"hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":3}}}"#).unwrap();
        assert!(idx.virtual_layout && idx.map_to_resources);
        assert!(idx.objects.contains_key("music/test.ogg"));
    }
}
