//! Импорт инстансов MultiMC / Prism Launcher.
//!
//! Инстанс — это папка с `mmc-pack.json` (компоненты: версия Minecraft и
//! загрузчик) и игровым каталогом `minecraft/` или `.minecraft/`.

use crate::error::{err, AppError, Res};
use crate::models::{Instance, Loader};
use std::path::{Path, PathBuf};

/// Читает `mmc-pack.json`: версию Minecraft и загрузчик.
fn read_pack(root: &Path) -> Res<(String, Loader, Option<String>)> {
    let text = std::fs::read_to_string(root.join("mmc-pack.json")).map_err(|_| {
        AppError::Msg("Не найден mmc-pack.json — это не инстанс MultiMC/Prism".into())
    })?;
    let v: serde_json::Value = serde_json::from_str(&text)?;
    let comps = v
        .get("components")
        .and_then(|c| c.as_array())
        .ok_or_else(|| AppError::Msg("В mmc-pack.json нет components".into()))?;

    let mut mc: Option<String> = None;
    let mut loader = Loader::Vanilla;
    let mut loader_ver: Option<String> = None;
    for c in comps {
        let uid = c.get("uid").and_then(|x| x.as_str()).unwrap_or("");
        let ver = c.get("version").and_then(|x| x.as_str()).unwrap_or("");
        match uid {
            "net.minecraft" => mc = Some(ver.to_string()),
            "net.fabricmc.fabric-loader" => {
                loader = Loader::Fabric;
                loader_ver = Some(ver.into());
            }
            "net.minecraftforge" => {
                loader = Loader::Forge;
                loader_ver = Some(ver.into());
            }
            "net.neoforged" => {
                loader = Loader::Neoforge;
                loader_ver = Some(ver.into());
            }
            "org.quiltmc.quilt-loader" => {
                loader = Loader::Quilt;
                loader_ver = Some(ver.into());
            }
            _ => {}
        }
    }
    let mc = mc.ok_or_else(|| AppError::Msg("В mmc-pack.json нет net.minecraft".into()))?;
    Ok((mc, loader, loader_ver))
}

/// Имя из `instance.cfg` (строка `name=...`) или имя папки.
fn read_name(root: &Path) -> String {
    if let Ok(text) = std::fs::read_to_string(root.join("instance.cfg")) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("name=") {
                let v = v.trim();
                if !v.is_empty() {
                    return v.to_string();
                }
            }
        }
    }
    root.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "MultiMC".into())
}

fn linked_or_reparse(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)] {
        use std::os::windows::fs::MetadataExt;
        // A junction is a reparse point even when file_type reports a directory.
        if m.file_attributes() & 0x400 != 0 { return true; }
    }
    m.file_type().is_symlink()
}

/// Fail the staged import rather than advertising a copy with missing saves.
async fn copy_dir(src: &Path, dst: &Path) -> Res<()> {
    let root = tokio::fs::symlink_metadata(src).await?;
    if linked_or_reparse(&root) { return err(format!("Импорт остановлен: игровая папка является ссылкой: {}. Исходные данные не изменены.", src.display())); }
    let mut stack: Vec<(PathBuf, PathBuf)> = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((s, d)) = stack.pop() {
        tokio::fs::create_dir_all(&d).await?;
        let mut rd = tokio::fs::read_dir(&s).await?;
        while let Some(e) = rd.next_entry().await? {
            let ft = tokio::fs::symlink_metadata(e.path()).await?;
            if linked_or_reparse(&ft) {
                return err(format!("Импорт остановлен: связанная папка или файл {}. Скопируйте реальные файлы в отдельную копию инстанса и повторите импорт.", e.path().display()));
            }
            let sp = e.path();
            let dp = d.join(e.file_name());
            if ft.is_dir() {
                stack.push((sp, dp));
            } else if ft.is_file() {
                tokio::fs::copy(&sp, &dp).await?;
            }
        }
    }
    Ok(())
}

/// Импортирует инстанс и возвращает созданный профиль.
pub async fn import(dir: &str) -> Res<Instance> {
    let root = PathBuf::from(dir);
    if !root.is_dir() {
        return err("Папка не найдена");
    }
    let (mc, loader, loader_ver) = read_pack(&root)?;
    let name = read_name(&root);

    let version = crate::packs::forge_version(&mc, loader, loader_ver);
    let (instance, stage) = crate::packs::stage_profile(&name, &mc, loader, version).await?;
    let dst = stage.path().join("minecraft");

    // У Prism игровая папка `minecraft/`, у старых MultiMC — `.minecraft/`.
    for name in ["minecraft", ".minecraft"] {
        let game = root.join(name);
        match tokio::fs::symlink_metadata(&game).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => { copy_dir(&game, &dst).await?; break; }
        }
    }

    let sidecar = root.join("pack.json");
    match tokio::fs::symlink_metadata(&sidecar).await {
        Ok(meta) if meta.is_file() && !linked_or_reparse(&meta) && meta.len() <= crate::studio::MAX_SIDECAR => {
            use tokio::io::AsyncReadExt;
            let file = tokio::fs::File::open(&sidecar).await?;
            let mut bytes = Vec::new();
            file.take(crate::studio::MAX_SIDECAR + 1).read_to_end(&mut bytes).await?;
            if bytes.len() as u64 <= crate::studio::MAX_SIDECAR {
                crate::studio::import_sidecar(stage.path(), &bytes).await?;
            }
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    crate::packs::publish_profile(instance, stage).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn linked_saves_stop_staged_import_without_touching_original_world() {
        let tmp = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let original = tmp.join("shared/world");
        tokio::fs::create_dir_all(&original).await.unwrap();
        tokio::fs::write(original.join("level.dat"), b"original").await.unwrap();
        let game = tmp.join("minecraft");
        tokio::fs::create_dir(&game).await.unwrap();
        std::os::unix::fs::symlink(original.parent().unwrap(), game.join("saves")).unwrap();
        let outcome = copy_dir(&game, &tmp.join("stage")).await;
        assert!(outcome.unwrap_err().to_string().contains("saves"));
        assert_eq!(tokio::fs::read(original.join("level.dat")).await.unwrap(), b"original");
        tokio::fs::remove_dir_all(&tmp).await.unwrap();
    }
}
