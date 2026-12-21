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

/// Reads may treat a new, unbound game's missing folder as empty, but not a
/// missing external binding (including a dangling link or junction).
pub(crate) fn require_readable_game_binding(game: &Path, external: Option<&str>) -> Res<()> {
    use std::io::ErrorKind::NotFound;
    match std::fs::metadata(game) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Err(e) if e.kind() == NotFound && external.is_none() => {
            if std::fs::symlink_metadata(game).is_err_and(|e| e.kind() == NotFound) {
                return Ok(());
            }
        }
        _ => {}
    }
    let display = external.map(Path::new).unwrap_or(game).display();
    if external.is_some() {
        return err(format!("Внешняя папка игры недоступна: {display}. Подключите диск или выберите папку в настройках профиля."));
    }
    err(format!("Папка игры недоступна: {display}. Проверьте путь в настройках профиля."))
}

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

/// Preserve the launcher-owned external-folder binding itself during migration.
pub(crate) fn clone_legacy_binding(
    from: &Path,
    to: &Path,
    configured: &Path,
    protected_roots: [&Path; 2],
) -> std::io::Result<()> {
    use std::{fs, io, path::Component};
    fn normal_uri(path: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let text = path.to_string_lossy();
            let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
            return PathBuf::from(text.to_lowercase());
        }
        #[cfg(not(windows))]
        path.to_owned()
    }
    let unsupported = || io::Error::other("Не удалось подтвердить внешнюю папку игры при миграции");
    let target = fs::read_link(from)?;
    if [target.as_path(), configured].iter().any(|path| {
        !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir))
    }) {
        return Err(unsupported());
    }
    let normalized = normal_uri(&target);
    // Windows stores a canonical junction target; the saved picker path may
    // have used an alias. Comparing metadata only never copies target bytes.
    let canonical_target = fs::canonicalize(&target).ok().map(|p| normal_uri(&p));
    let consistent = normal_uri(configured) == normalized
        || fs::canonicalize(configured).ok().is_some_and(|p| normal_uri(&p) == normalized);
    if !consistent || protected_roots.into_iter().any(|root| {
        let root = normal_uri(root);
        let overlaps = |path: &Path| path.starts_with(&root) || root.starts_with(path);
        overlaps(&normalized) || canonical_target.as_deref().is_some_and(overlaps)
    }) {
        return Err(unsupported());
    }
    #[cfg(windows)]
    {
        attach_absolute_junction(to, &target).map_err(|e| io::Error::other(e.to_string()))
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(target, to)
    }
}

/// Windows mount-point reparse data. Use filesystem APIs instead of passing
/// user-facing folder names through cmd.exe.
#[cfg(windows)]
fn attach_junction(link: &Path, target: &Path) -> Res<()> {
    attach_absolute_junction(link, &std::fs::canonicalize(target)?)
}

#[cfg(windows)]
fn attach_absolute_junction(link: &Path, target: &Path) -> Res<()> {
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

/// A failed rename leaves *all* live profile files and the external link
/// intact. Once renamed, deletion is committed: cleanup failures are surfaced
/// as pending cleanup, never as a rejected deletion of a still-active profile.
pub(crate) async fn remove_profile_dir(dir: &Path) -> Res<Option<String>> {
    match tokio::fs::symlink_metadata(dir).await {
        Ok(m) if m.is_dir() && !is_link(&m) => {}
        Ok(_) => return err("Путь профиля не является обычной папкой"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let removed = dir
        .parent()
        .ok_or_else(|| std::io::Error::other("Нет папки профилей"))?
        .join(".arbuz-removed");
    match tokio::fs::create_dir(&removed).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = tokio::fs::symlink_metadata(&removed).await?;
    if !meta.is_dir() || is_link(&meta) {
        return err("Папка очистки профилей недоступна");
    }
    let hidden = removed.join(uuid::Uuid::new_v4().simple().to_string());
    tokio::fs::rename(dir, &hidden).await?;
    let result: Res<()> = async {
        let link = hidden.join("minecraft");
        match tokio::fs::symlink_metadata(&link).await {
            Ok(m) if is_link(&m) => unlink(&link).await?,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        tokio::fs::remove_dir_all(&hidden).await?;
        Ok(())
    }.await;
    Ok(result.err().map(|e| {
        format!("Профиль удалён. Очистка оставшихся файлов не завершена: {} ({e})", hidden.display())
    }))
}

const EXTERNAL_MARKER: &str = ".arbuz-game-binding-v1";

fn read_external_binding(game: &Path) -> Res<Option<String>> {
    let path = game.join(EXTERNAL_MARKER);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() || is_link(&meta) || meta.len() != 32 => {
            return err("Не удалось прочитать метку выбранной папки игры");
        }
        Ok(_) => {},
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let marker = std::fs::read_to_string(path)?;
    if marker.len() == 32 && marker.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(marker))
    } else {
        err("Не удалось прочитать метку выбранной папки игры")
    }
}

// Create the proof only at explicit folder selection, not while launching into
// a place that might now be the empty mountpoint of a disconnected volume.
fn confirm_external_binding(game: &Path) -> Res<String> {
    use std::io::Write;
    if let Some(marker) = read_external_binding(game)? {
        return Ok(marker);
    }
    let marker = uuid::Uuid::new_v4().simple().to_string();
    let mut stage = tempfile::Builder::new().prefix(".arbuz-game-binding-").tempfile_in(game)?;
    stage.write_all(marker.as_bytes())?;
    stage.as_file().sync_all()?;
    match stage.persist_noclobber(game.join(EXTERNAL_MARKER)) {
        Ok(_) => Ok(marker),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_external_binding(game)?.ok_or_else(|| {
                crate::error::AppError::Msg("Не удалось подтвердить выбранную папку игры".into())
            })
        }
        Err(e) => Err(e.error.into()),
    }
}

pub(crate) fn require_bound_game_directory(
    dir: &Path,
    external: Option<&str>,
    binding: Option<&str>,
) -> Res<()> {
    let Some(external) = external else {
        return if dir.is_dir() {
            Ok(())
        } else {
            err(format!("Папка игры недоступна: {}. Проверьте путь в настройках профиля.", dir.display()))
        };
    };
    let correct = dir.is_dir() && same_existing_dir(dir, Path::new(external)) && match binding {
        Some(expected) => matches!(read_external_binding(dir), Ok(Some(actual)) if actual == expected),
        // Existing populated folders predate this proof. For an empty/unset
        // mountpoint we cannot distinguish a disconnected drive from an
        // unused folder, so ask the owner to confirm it once.
        None => !is_empty_profile(dir),
    };
    if correct {
        return Ok(());
    }
    err(format!("Внешняя папка игры недоступна или изменилась: {external}. Подключите диск или снова выберите папку в настройках профиля."))
}

/// A switch changes both the live link and metadata or restores the previous
/// layout. Directories with user data are kept at recoverable paths on errors.
pub async fn switch(inst: &mut Instance, path: Option<&str>, fresh_local: bool) -> Res<()> {
    // Two switches for different profiles must not both reserve the same external target.
    static SWITCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _switch = SWITCH.lock().await;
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
            // Re-selecting the external folder explicitly can confirm a
            // legacy binding or a deliberate move to a new disk at this path.
            if was_external && inst.game_dir.is_some() {
                let marker = confirm_external_binding(target)?;
                if inst.game_dir_binding.as_deref() != Some(&marker) {
                    let mut next = inst.clone();
                    next.game_dir_binding = Some(marker);
                    store::write_instance(&next).await?;
                    *inst = next;
                }
            }
            return Ok(());
        }
        let registry=std::fs::canonicalize(paths::instances_dir())?;
        if overlaps_profile(&registry, target)? {
            return err("Папка игры пересекается с каталогом профилей лаунчера");
        }
        for entry in std::fs::read_dir(&registry)? {
            let other=entry?.path();
            if other.file_name() == own.file_name() { continue; }
            let game=other.join("minecraft");
            if let Ok(actual)=std::fs::canonicalize(game) {
                if overlaps_profile(&actual,target)? { return err("Эта папка игры пересекается с папкой другого профиля"); }
            }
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
            next.game_dir_binding = None;
            store::write_instance(&next).await?;
            *inst = next;
        }
        return Ok(());
    }

    let staging = paths::TempDir::new_in(&own, "game-layout")?;
    let local_backup = own.join("minecraft.previous");
    let restoring = if target.is_none() && !fresh_local { previous_local(&own)? } else { None };
    let pending = restoring.clone().unwrap_or_else(|| staging.path().join("new"));
    let metadata = staging.path().join("instance.json.next");
    let mut next = inst.clone();
    next.game_dir = target.as_ref().map(|p| p.to_string_lossy().into_owned());
    next.game_dir_binding = None;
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
    } else if restoring.is_none() {
        make_profile_tree(&pending)?;
    }

    let keep_local = current.is_some() && !was_external && !is_empty_profile(&link);
    if keep_local && local_backup.exists() {
        return err(format!("Предыдущая копия профиля уже существует: {}. Уберите её в безопасное место перед переключением.",local_backup.display()));
    }
    if let Some(target) = &target {
        let marker_root = prepared_transfer.as_ref().map(|(_, copy, _)| copy).unwrap_or(target);
        next.game_dir_binding = Some(confirm_external_binding(marker_root)?);
    }
    tokio::fs::write(&metadata, serde_json::to_vec_pretty(&next)?).await?;
    // Keep the link + metadata commit free of awaits. An aborted command can
    // leave a private stage (or a harmless marker in the explicitly chosen
    // folder) before this point, or an active binding after it.
    let transfer = prepared_transfer
        .map(|(stage, copy, target)| TargetSwap::prepare(stage, copy, target))
        .transpose()?;
    let backup = if keep_local {local_backup} else {own.join(format!("minecraft.old-{}", uuid::Uuid::new_v4().simple()))};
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
        } else if let Some(previous)=&restoring {
            if let Err(e)=std::fs::rename(&rejected,previous) {
                return err(format!("{failure}. Локальная папка сохранена в {}: {e}",rejected.display()));
            }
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
    } else if moved_old && !keep_local && is_empty_profile(&backup) {
        let _ = std::fs::remove_dir_all(&backup);
    }
    // A previous populated local layout is kept as a recoverable backup, e.g.
    // if the selected destination already contained its own mods or worlds.
    Ok(())
}

fn previous_local(own: &Path) -> Res<Option<PathBuf>> {
    let preferred = own.join("minecraft.previous");
    if let Ok(meta) = std::fs::symlink_metadata(&preferred) {
        if !is_link(&meta) && meta.is_dir() { return Ok(Some(preferred)); }
        return err("Некорректная сохранённая локальная папка");
    }
    let mut old = None;
    for entry in std::fs::read_dir(own)? {
        let entry=entry?;
        let name=entry.file_name();
        let name=name.to_string_lossy();
        if !name.strip_prefix("minecraft.old-").is_some_and(|s|s.len()==32 && s.bytes().all(|b|b.is_ascii_hexdigit())) {continue;}
        let meta=std::fs::symlink_metadata(entry.path())?;
        if is_link(&meta) || !meta.is_dir(){continue;}
        if old.replace(entry.path()).is_some() {return err(format!("Несколько локальных копий: {}. Выберите нужную копию вручную.",own.display()));}
    }
    Ok(old)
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

    fn test_instance() -> Instance {
        serde_json::from_value(serde_json::json!({"id":uuid::Uuid::new_v4().simple().to_string(),
            "name":"layout-test","mcVersion":"1.21.1","loader":"vanilla","biome":"plains",
            "ramMinMb":1024,"ramMaxMb":4096,"javaMajor":21,"jvmArgs":"","width":640,"height":480,
            "fullscreen":false,"playtimeSec":0,"playtimeDays":{},"created":0})).unwrap()
    }
    #[tokio::test]
    async fn switch_restores_local_world_and_rejects_other_profile_roots() {
        let temp=paths::TempDir::new_in(&std::env::temp_dir(),"layout-roundtrip").unwrap();
        let outside=temp.path().join("external");std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("options.txt"),"external").unwrap();
        let mut a=test_instance();let mut b=test_instance();
        let local=paths::instance_minecraft_dir(&a.id);
        for inst in [&a,&b] { make_profile_tree(&paths::instance_minecraft_dir(&inst.id)).unwrap(); store::write_instance(inst).await.unwrap(); }
        std::fs::write(local.join("saves/fixture"),"original world").unwrap();
        switch(&mut a,outside.to_str(),false).await.unwrap();
        assert_eq!(std::fs::read_to_string(local.join("options.txt")).unwrap(),"external");
        assert!(switch(&mut b,outside.to_str(),false).await.is_err());
        assert!(switch(&mut b,local.to_str(),false).await.is_err());
        switch(&mut a,None,false).await.unwrap();
        assert_eq!(std::fs::read_to_string(local.join("saves/fixture")).unwrap(),"original world");
        assert_eq!(std::fs::read_to_string(outside.join("options.txt")).unwrap(),"external");
        switch(&mut a,outside.to_str(),false).await.unwrap();
        switch(&mut a,None,true).await.unwrap();
        assert!(!local.join("saves/fixture").exists());
        assert!(paths::instance_dir(&a.id).join("minecraft.previous/saves/fixture").is_file());
        for inst in [&a,&b] {std::fs::remove_dir_all(paths::instance_dir(&inst.id)).unwrap();}
    }

    #[tokio::test]
    async fn external_binding_rejects_replaced_mountpoint_until_explicitly_confirmed() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("mounted");
        let retired = temp.path().join("old-drive");
        let blank = temp.path().join("deliberately-empty");
        std::fs::create_dir(&outside).unwrap();
        std::fs::create_dir(&blank).unwrap();
        let mut inst = test_instance();
        let profile = paths::instance_minecraft_dir(&inst.id);
        make_profile_tree(&profile).unwrap();
        std::fs::write(profile.join("saves/fixture"), b"world fixture").unwrap();
        store::write_instance(&inst).await.unwrap();

        // Copy to a deliberately empty destination: the confirmation must
        // travel with the staged copy and survive publication.
        switch(&mut inst, outside.to_str(), false).await.unwrap();
        let proof = inst.game_dir_binding.clone().unwrap();
        let check = |inst: &Instance| require_bound_game_directory(
            &profile, inst.game_dir.as_deref(), inst.game_dir_binding.as_deref());
        assert_eq!(store::read_instance(&inst.id).await.unwrap().game_dir_binding.as_deref(), Some(proof.as_str()));
        assert!(check(&inst).is_ok());
        assert_eq!(std::fs::read(outside.join("saves/fixture")).unwrap(), b"world fixture");

        std::fs::rename(&outside, &retired).unwrap();
        assert!(check(&inst).is_err()); // dangling
        std::fs::create_dir(&outside).unwrap();
        assert!(check(&inst).is_err()); // old path reopened as empty
        assert!(require_bound_game_directory(&profile, outside.to_str(), None).is_err()); // legacy fallback
        std::fs::write(outside.join("other-data"), b"unrelated fixture").unwrap();
        assert!(check(&inst).is_err()); // even a nonempty wrong folder is not the bound one
        assert!(!outside.join(EXTERNAL_MARKER).exists());
        std::fs::rename(&outside, temp.path().join("wrong-drive")).unwrap();
        std::fs::rename(&retired, &outside).unwrap();
        assert!(check(&inst).is_ok());

        switch(&mut inst, blank.to_str(), false).await.unwrap();
        assert_ne!(inst.game_dir_binding.as_deref(), Some(proof.as_str()));
        assert!(check(&inst).is_ok()); // a deliberately selected blank folder is valid
        let mut legacy = inst.clone();
        legacy.game_dir_binding = None;
        store::write_instance(&legacy).await.unwrap();
        switch(&mut legacy, blank.to_str(), false).await.unwrap();
        assert_eq!(legacy.game_dir_binding, inst.game_dir_binding);
        switch(&mut inst, None, false).await.unwrap();
        assert!(inst.game_dir_binding.is_none());
        assert!(check(&inst).is_ok());
        assert_eq!(std::fs::read(profile.join("saves/fixture")).unwrap(), b"world fixture");
        assert_eq!(std::fs::read(outside.join("saves/fixture")).unwrap(), b"world fixture");
        std::fs::remove_dir_all(paths::instance_dir(&inst.id)).unwrap();
    }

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

    #[cfg(unix)]
    #[tokio::test]
    async fn profile_delete_distinguishes_unmodified_failure_from_pending_cleanup() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let stage = tempfile::tempdir().unwrap();
        let profile = stage.path().join("profile");
        let outside = stage.path().join("game-data");
        let hidden = stage.path().join(".arbuz-removed");
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("world.dat"), b"external world").unwrap();
        fs::write(profile.join("instance.json"), b"profile metadata").unwrap();
        attach(&profile.join("minecraft"), &outside).await.unwrap();

        fs::write(&hidden, b"cannot create cleanup folder here").unwrap();
        assert!(remove_profile_dir(&profile).await.is_err());
        assert_eq!(fs::read(profile.join("instance.json")).unwrap(), b"profile metadata");
        assert_eq!(fs::read_link(profile.join("minecraft")).unwrap(), outside);
        assert_eq!(fs::read(outside.join("world.dat")).unwrap(), b"external world");
        fs::remove_file(&hidden).unwrap();

        let denied = profile.join("read-only-content");
        fs::create_dir(&denied).unwrap();
        fs::write(denied.join("fixture"), b"local data").unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o500)).unwrap();
        let blocked = fs::write(denied.join("probe"), b"").is_err();
        let notice = remove_profile_dir(&profile).await.unwrap();
        assert!(!profile.exists());
        assert_eq!(fs::read(outside.join("world.dat")).unwrap(), b"external world");
        if blocked {
            assert!(notice.unwrap().contains("Очистка"));
            let remaining = fs::read_dir(&hidden).unwrap().next().unwrap().unwrap().path();
            assert!(!remaining.join("minecraft").exists(), "cleanup must not follow the external link");
            let protected = remaining.join("read-only-content");
            assert_eq!(fs::read(protected.join("fixture")).unwrap(), b"local data");
            fs::set_permissions(&protected, fs::Permissions::from_mode(0o700)).unwrap();
        } else {
            assert!(notice.is_none(), "elevated test runner was able to finish cleanup");
        }
    }
}
