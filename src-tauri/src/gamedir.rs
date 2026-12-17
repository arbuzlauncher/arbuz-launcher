//! Своя папка игры у профиля (`.minecraft`).
//!
//! Код игры и весь контент (моды, миры, скриншоты) ищут папку по одному пути —
//! `instances/<id>/minecraft`. Чтобы не менять это в десятке мест, при выборе
//! другой папки мы кладём туда ссылку: junction на Windows (не требует прав
//! администратора и работает между дисками), symlink на macOS и Linux.
//! Дальше всё работает как обычно, а данные игрока лежат там, где он выбрал.

use crate::error::{err, Res};
use crate::models::Instance;
use crate::{paths, store};
use std::path::{Path, PathBuf};

/// Привязывает папку игры к профилю.
pub async fn attach(link: &Path, target: &Path) -> Res<()> {
    if let Some(parent) = link.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    #[cfg(windows)]
    attach_junction(link, target)?;
    #[cfg(not(windows))]
    {
        tokio::fs::symlink(target, link).await?;
    }
    Ok(())
}

/// Windows mount-point reparse data. Use filesystem APIs instead of passing
/// user-facing folder names through cmd.exe.
#[cfg(windows)]
fn attach_junction(link: &Path, target: &Path) -> Res<()> {
    use std::{
        ffi::c_void,
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    };
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            handle: *mut c_void,
            code: u32,
            input: *mut c_void,
            in_len: u32,
            output: *mut c_void,
            out_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    let target = std::fs::canonicalize(target)?;
    let wide: Vec<u16> = target.as_os_str().encode_wide().collect();
    let raw = wide
        .strip_prefix(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16])
        .unwrap_or(&wide);
    if raw.get(1) != Some(&(b':' as u16)) || raw.get(2) != Some(&(b'\\' as u16)) {
        return err("Для папки игры выберите локальный диск Windows с поддержкой junction");
    }
    let mut substitute: Vec<u16> = vec![b'\\' as u16, b'?' as u16, b'?' as u16, b'\\' as u16];
    substitute.extend_from_slice(raw);
    let bytes = |n: usize| (n * 2) as u16;
    let paths_len = substitute.len() + 1 + raw.len() + 1;
    if (paths_len + 8) * 2 > 16384 {
        return err("Слишком длинный путь папки игры");
    }
    // IO_REPARSE_TAG_MOUNT_POINT, data length, reserved, and the two names.
    let mut buf = vec![
        3u16,
        0xA000,
        bytes(paths_len) + 8,
        0,
        0,
        bytes(substitute.len()),
        bytes(substitute.len() + 1),
        bytes(raw.len()),
    ];
    buf.extend_from_slice(&substitute);
    buf.push(0);
    buf.extend_from_slice(raw);
    buf.push(0);
    std::fs::create_dir(link)?;
    let mut apply = || -> std::io::Result<()> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(0x0020_0000 | 0x0200_0000)
            .open(link)?;
        let mut returned = 0;
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                0x0009_00A4,
                buf.as_mut_ptr().cast(),
                (buf.len() * 2) as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    if let Err(e) = apply() {
        let _ = std::fs::remove_dir(link);
        return err(format!("Не удалось привязать папку игры: {e}"));
    }
    Ok(())
}

/// Снимает ссылку, не трогая саму папку с игрой.
pub async fn unlink(link: &Path) -> Res<()> {
    let meta = match tokio::fs::symlink_metadata(link).await {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // A junction is a directory reparse point, not an ordinary folder.
        let attrs = meta.file_attributes();
        if attrs & 0x400 == 0 {
            return err("Папка игры не является ссылкой");
        }
        if attrs & 0x10 != 0 {
            tokio::fs::remove_dir(link).await?;
        } else {
            tokio::fs::remove_file(link).await?;
        }
    }
    #[cfg(not(windows))]
    {
        if !meta.file_type().is_symlink() {
            return err("Папка игры не является ссылкой");
        }
        tokio::fs::remove_file(link).await?;
    }
    Ok(())
}

const GAME_SUBDIRS: [&str; 6] = [
    "mods",
    "config",
    "saves",
    "resourcepacks",
    "shaderpacks",
    "logs",
];

fn make_profile_tree(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for sub in GAME_SUBDIRS {
        std::fs::create_dir_all(dir.join(sub))?;
    }
    Ok(())
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Check the actual filesystem, not potentially stale config. Never recurse
/// through a linked external folder when deleting a launcher profile.
pub async fn detach(inst: &Instance) -> Res<()> {
    let link = paths::instance_minecraft_dir(&inst.id);
    match tokio::fs::symlink_metadata(&link).await {
        Ok(m) if is_link(&m) => unlink(&link).await?,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// A switch changes both the live link and metadata or restores the previous
/// layout. Directories with user data are kept at recoverable paths on errors.
pub async fn switch(inst: &mut Instance, path: Option<&str>) -> Res<()> {
    let own = paths::instance_dir(&inst.id);
    let link = paths::instance_minecraft_dir(&inst.id);
    let current = match std::fs::symlink_metadata(&link) {
        Ok(meta) if is_link(&meta) || meta.is_dir() => Some(meta),
        Ok(_) => return err("Вместо папки игры найден обычный файл"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let was_external = current.as_ref().is_some_and(is_link);
    let target = path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    if let Some(target) = &target {
        if !target.is_absolute()
            || target
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return err("Укажите полный путь к папке игры без переходов в родительский каталог");
        }
        if same_existing_dir(&link, target) {
            // Picker can return the configured external target. This is a
            // no-op; explicit reset is a different action.
            return Ok(());
        }
        let own_full = std::fs::canonicalize(&own)?;
        if overlaps_profile(&own_full, target)? {
            return err("Выберите папку вне профиля лаунчера, не содержащую его");
        }
        tokio::fs::create_dir_all(target).await?;
        let actual = std::fs::canonicalize(target)?;
        if actual.starts_with(&own_full) || own_full.starts_with(&actual) {
            return err("Выберите папку вне профиля лаунчера, не содержащую его");
        }
    } else if !was_external && current.is_some() {
        // Metadata might have survived a failed manual move. Resetting that
        // stale pointer must not erase the real local folder.
        if inst.game_dir.is_some() {
            let mut next = inst.clone();
            next.game_dir = None;
            store::write_instance(&next).await?;
            *inst = next;
        }
        return Ok(());
    }

    let staging = paths::TempDir::new_in(&own, "game-layout")?;
    let pending = staging.path().join("new");
    let metadata = staging.path().join("instance.json.next");
    let mut next = inst.clone();
    next.game_dir = target.as_ref().map(|p| p.to_string_lossy().into_owned());
    tokio::fs::write(&metadata, serde_json::to_vec_pretty(&next)?).await?;
    let mut prepared_transfer = None;
    if let Some(target) = &target {
        // Preflight the link before moving any active files. For an empty
        // destination copy into a sibling, then replace the empty directory.
        attach(&pending, target).await?;
        if !was_external && current.is_some() && is_empty_dir(target)? {
            let dest_parent = target.parent().ok_or_else(|| {
                crate::error::AppError::Msg("Нельзя переносить игру в корень диска".into())
            })?;
            let stage = paths::TempDir::new_in(dest_parent, "game-transfer")?;
            let copy = stage.path().join("copy");
            // Keep the staging owner alive if the calling future is dropped.
            let (stage, copy) = tokio::task::spawn_blocking({
                let from = link.clone();
                move || -> std::io::Result<_> {
                    copy_recursive(&from, &copy)?;
                    Ok((stage, copy))
                }
            })
            .await??;
            prepared_transfer = Some((stage, copy, target.clone()));
        }
    } else {
        make_profile_tree(&pending)?;
    }

    // Keep the link + metadata commit free of awaits. An aborted command can
    // only leave a private stage before this point, or a committed layout.
    let transfer = prepared_transfer
        .map(|(stage, copy, target)| TargetSwap::prepare(stage, copy, target))
        .transpose()?;
    let migrated = transfer.is_some();
    let backup = own.join(format!("minecraft.old-{}", uuid::Uuid::new_v4().simple()));
    let moved_old = match std::fs::rename(&link, &backup) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(restore_target(transfer, e.into())),
    };
    if let Err(e) = std::fs::rename(&pending, &link) {
        let failure = if moved_old && std::fs::rename(&backup, &link).is_err() {
            crate::error::AppError::Msg(format!(
                "{e}. Прежняя папка сохранена в {}",
                backup.display()
            ))
        } else {
            e.into()
        };
        return Err(restore_target(transfer, failure));
    }
    if let Err(e) = std::fs::rename(metadata, paths::instance_json(&next.id)) {
        // Move the new layout aside before restoring the old one; do not
        // delete an external folder or its backup even if recovery fails.
        let rejected = own.join(format!(".arbuz-rejected-{}", uuid::Uuid::new_v4().simple()));
        if std::fs::rename(&link, &rejected).is_err() {
            if let Some(t) = transfer {
                t.keep();
            }
            return err(format!(
                "{e}. Прежняя папка сохранена в {}",
                backup.display()
            ));
        }
        let restored = !moved_old || std::fs::rename(&backup, &link).is_ok();
        let failure = if restored {
            e.into()
        } else {
            crate::error::AppError::Msg(format!(
                "{e}. Прежняя папка сохранена в {}",
                backup.display()
            ))
        };
        let failure = restore_target(transfer, failure);
        if target.is_some() {
            let _ = unlink(&rejected).await;
        } else {
            let _ = std::fs::remove_dir_all(&rejected);
        }
        return Err(failure);
    }
    *inst = next;
    if let Some(t) = transfer {
        t.commit();
    }
    if moved_old && was_external {
        let _ = unlink(&backup).await;
    } else if moved_old && (migrated || is_empty_profile(&backup)) {
        let _ = std::fs::remove_dir_all(&backup);
    }
    // A previous populated local layout is kept as a recoverable backup, e.g.
    // if the selected destination already contained its own mods or worlds.
    Ok(())
}

fn is_empty_dir(dir: &Path) -> std::io::Result<bool> {
    Ok(std::fs::read_dir(dir)?.next().transpose()?.is_none())
}

fn is_empty_profile(dir: &Path) -> bool {
    std::fs::read_dir(dir).ok().is_some_and(|rd| {
        rd.into_iter().all(|entry| {
            entry.ok().is_some_and(|e| {
                GAME_SUBDIRS.iter().any(|name| e.file_name() == *name)
                    && e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink())
                    && is_empty_dir(&e.path()).is_ok_and(|empty| empty)
            })
        })
    })
}

fn same_existing_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn overlaps_profile(own: &Path, target: &Path) -> std::io::Result<bool> {
    let mut probe = target;
    let mut suffix = Vec::new();
    let resolved = loop {
        match std::fs::canonicalize(probe) {
            Ok(mut base) => {
                for name in suffix.into_iter().rev() {
                    base.push(name);
                }
                break base;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let Some(parent) = probe.parent() else {
                    return Err(e);
                };
                let Some(name) = probe.file_name() else {
                    return Err(e);
                };
                suffix.push(name);
                probe = parent;
            }
            Err(e) => return Err(e),
        }
    };
    Ok(resolved.starts_with(own) || own.starts_with(resolved))
}

fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if is_link(&meta) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Папка игры содержит символическую ссылку; исходные файлы оставлены на месте",
        ));
    }
    if meta.is_dir() {
        std::fs::create_dir(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else if meta.is_file() {
        std::fs::copy(src, dst)?;
    } else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Необычный тип файла игры",
        ));
    }
    Ok(())
}

struct TargetSwap {
    stage: paths::TempDir,
    target: PathBuf,
}

impl TargetSwap {
    fn prepare(stage: paths::TempDir, staged: PathBuf, target: PathBuf) -> Res<Self> {
        let empty = stage.path().join("previous-empty");
        std::fs::rename(&target, &empty)?;
        // Another process might have written between selecting the folder and
        // publishing the copy. Never replace such a directory.
        let switch = is_empty_dir(&empty).and_then(|empty| {
            if empty {
                std::fs::rename(staged, &target)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "В папке появились файлы во время переноса",
                ))
            }
        });
        if let Err(e) = switch {
            if std::fs::rename(&empty, &target).is_err() {
                let recovery = stage.path().to_path_buf();
                std::mem::forget(stage);
                return err(format!(
                    "{e}. Прежняя папка сохранена в {}",
                    recovery.display()
                ));
            }
            return Err(e.into());
        }
        Ok(Self { stage, target })
    }
    fn commit(self) {}
    fn keep(self) {
        std::mem::forget(self);
    }
    fn rollback(self) -> Res<()> {
        let recovered = self.stage.path().join("copied-game-data");
        let previous = self.stage.path().join("previous-empty");
        // Preserve the copy rather than silently deleting it after a failed
        // switch. It may have been opened by another application meanwhile.
        if std::fs::rename(&self.target, recovered).is_ok()
            && std::fs::rename(&previous, &self.target).is_ok()
        {
            let recovery = self.stage.path().to_path_buf();
            self.keep();
            return err(format!("Копия переноса сохранена в {}", recovery.display()));
        }
        let recovery = self.stage.path().to_path_buf();
        self.keep();
        err(format!(
            "Не удалось восстановить папку назначения; резервные данные в {}",
            recovery.display()
        ))
    }
}

fn restore_target(
    transfer: Option<TargetSwap>,
    failure: crate::error::AppError,
) -> crate::error::AppError {
    if let Some(transfer) = transfer {
        if let Err(e) = transfer.rollback() {
            return crate::error::AppError::Msg(format!("{failure}. {e}"));
        }
    }
    failure
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_paths_are_not_the_same_folder() {
        let base = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert!(!same_existing_dir(&base.join("current"), &base.join("new")));
    }

    #[tokio::test]
    async fn unlink_refuses_regular_directory_with_data() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let save = dir.join("world.dat");
        tokio::fs::write(&save, b"world").await.unwrap();
        assert!(unlink(&dir).await.is_err());
        assert_eq!(tokio::fs::read(&save).await.unwrap(), b"world");
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn reselecting_external_target_compares_equal() {
        let stage = paths::TempDir::new_in(&std::env::temp_dir(), "gamedir-test").unwrap();
        let target = stage.path().join("external");
        let link = stage.path().join("minecraft");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(same_existing_dir(&link, &target));
    }

    #[test]
    fn failed_migration_leaves_source_and_destination_files_untouched() {
        let staging = paths::TempDir::new_in(&std::env::temp_dir(), "gamedir-test").unwrap();
        let source = staging.path().join("original");
        let dest = staging.path().join("target");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(source.join("world"), "source").unwrap();
        let stage = paths::TempDir::new_in(staging.path(), "move-test").unwrap();
        let pending = stage.path().join("copy");
        copy_recursive(&source, &pending).unwrap();
        std::fs::write(dest.join("keep"), "destination").unwrap();
        assert!(TargetSwap::prepare(stage, pending, dest.clone()).is_err());
        assert_eq!(
            std::fs::read_to_string(source.join("world")).unwrap(),
            "source"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("keep")).unwrap(),
            "destination"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unlink_preserves_external_game_data() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let target = dir.join("external");
        let link = dir.join("minecraft");
        tokio::fs::create_dir_all(&target).await.unwrap();
        tokio::fs::write(target.join("world.dat"), b"world")
            .await
            .unwrap();
        tokio::fs::symlink(&target, &link).await.unwrap();
        unlink(&link).await.unwrap();
        assert!(!link.exists());
        assert!(target.join("world.dat").exists());
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }
}
