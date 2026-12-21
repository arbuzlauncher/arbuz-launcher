//! Commit verified installer output. Only publish validated files, and
//! restore the previous library generation if any later replacement fails.
use crate::error::{err, AppError, Res};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

struct Change {
    rel: PathBuf,
    next: PathBuf,
    live: PathBuf,
    old: Option<PathBuf>,
}

fn snapshot(src: &Path, dst: &Path) -> io::Result<()> {
    // All temp entries have unique private names. Copy only if the volume
    // doesn't implement links (or if the installer's stage is on another disk).
    fs::create_dir_all(dst.parent().unwrap())?;
    fs::hard_link(src, dst).or_else(|_| fs::copy(src, dst).map(|_| ()))
}

fn ensure_parents(root: &Path, rel: &Path, created: &mut Vec<PathBuf>) -> Res<()> {
    let mut at = root.to_path_buf();
    for piece in rel.parent().into_iter().flat_map(|p| p.components()) {
        at.push(piece);
        match fs::create_dir(&at) {
            Ok(()) => created.push(at.clone()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists && fs::symlink_metadata(&at)?.is_dir() => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) fn install(work: &Path, profile: &str, versions: &Path, libraries: &Path) -> Res<()> {
    install_with(work, profile, versions, libraries, |src, dst| fs::rename(src, dst))
}

fn install_with(
    work: &Path, profile: &str, versions: &Path, libraries: &Path,
    mut replace: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Res<()> {
    let staged_profile = work.join("versions").join(profile);
    if !fs::symlink_metadata(&staged_profile)?.is_dir() {
        return err("Временная папка профиля загрузчика не найдена");
    }
    fs::create_dir_all(versions)?;
    let vjournal = tempfile::Builder::new().prefix(".arbuz-install-").tempdir_in(versions)?;
    let previous = vjournal.path().join(profile);
    let live_profile = versions.join(profile);

    let mut files = Vec::new();
    let artifacts = work.join("libraries");
    match fs::symlink_metadata(&artifacts) {
        Ok(meta) if meta.is_dir() => {
            for entry in walkdir::WalkDir::new(&artifacts).min_depth(1).sort_by_file_name() {
                let entry = entry.map_err(|e| AppError::Msg(e.to_string()))?;
                if entry.file_type().is_dir() { continue; }
                if !entry.file_type().is_file() { return err("Некорректный файл установленной библиотеки"); }
                files.push(entry.into_path());
            }
        }
        Ok(_) => return err("Некорректная папка установленных библиотек"),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    // Prepare everything on the appropriate destination volume before the
    // first mutation. Preserve original stage bytes, so a failed run may retry.
    let ljournal = if files.is_empty() { None } else {
        fs::create_dir_all(libraries)?;
        Some(tempfile::Builder::new().prefix(".arbuz-install-").tempdir_in(libraries)?)
    };
    let mut changes = Vec::with_capacity(files.len());
    if let Some(j) = &ljournal {
        for src in files {
            let rel = src.strip_prefix(&artifacts).map_err(|e| AppError::Msg(e.to_string()))?.to_owned();
            let live = libraries.join(&rel);
            let next = j.path().join("next").join(&rel);
            snapshot(&src, &next)?;
            let old = match fs::symlink_metadata(&live) {
                Ok(m) if m.is_file() => {
                    let backup = j.path().join("previous").join(&rel);
                    snapshot(&live, &backup)?;
                    Some(backup)
                }
                Ok(_) => return err(format!("Не изменён нетипичный путь библиотеки: {}", live.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            changes.push(Change { rel, next, live, old });
        }
    }

    let mut published = 0;
    let mut backed_up = false;
    let mut created = Vec::new();
    let result: Res<()> = (|| {
        for file in &changes {
            ensure_parents(libraries, &file.rel, &mut created)?;
            replace(&file.next, &file.live)?;
            published += 1;
        }
        match fs::rename(&live_profile, &previous) {
            Ok(()) => backed_up = true,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        replace(&staged_profile, &live_profile)?;
        Ok(())
    })();
    if let Err(cause) = result {
        let mut errors = Vec::new();
        if backed_up {
            if let Err(e) = fs::rename(&previous, &live_profile) { errors.push(e); }
        }
        for file in changes[..published].iter().rev() {
            let undo = match &file.old {
                Some(backup) => fs::rename(backup, &file.live),
                None => fs::remove_file(&file.live),
            };
            if let Err(e) = undo { errors.push(e); }
        }
        // Only empty directories created by this invocation can be removed.
        for dir in created.iter().rev() { let _ = fs::remove_dir(dir); }
        if !errors.is_empty() {
            // These journals are not part of the outer TempDir that is about
            // to be removed. Retain the remaining original bytes for recovery.
            let mut retained = vec![vjournal.keep().display().to_string()];
            if let Some(j) = ljournal { retained.push(j.keep().display().to_string()); }
            return err(format!("{cause}. Не удалось полностью отменить установку ({errors:?}); резервные файлы: {}", retained.join(", ")));
        }
        return Err(cause);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn read_only_versions_root_leaves_shared_libs_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let versions=temp.path().join("versions");
        let libs=temp.path().join("libs");
        let work=temp.path().join("work");
        put(&versions.join("example/example.json"),b"before");
        put(&libs.join("demo/a.jar"),b"shared before");
        put(&work.join("versions/example/example.json"),b"after");
        put(&work.join("libraries/demo/a.jar"),b"shared after");
        let original_perm=fs::metadata(&versions).unwrap().permissions();
        fs::set_permissions(&versions, fs::Permissions::from_mode(0o555)).unwrap();
        // Privileged CI can write despite mode bits; the injected replacement
        // test below exercises both rollback points on every platform.
        if fs::File::create(versions.join(".can-write")).is_err() {
            let r=install(&work,"example",&versions,&libs);
            fs::set_permissions(&versions,original_perm).unwrap();
            assert!(r.is_err());
            assert_eq!(fs::read(versions.join("example/example.json")).unwrap(),b"before");
            assert_eq!(fs::read(libs.join("demo/a.jar")).unwrap(),b"shared before");
        } else {
            fs::set_permissions(&versions,original_perm).unwrap();
        }
    }

    #[test]
    fn failed_publication_restores_old_profile_and_every_library_and_can_retry() {
        for failure in ["c.jar", "profile"] {
            let tmp = tempfile::tempdir().unwrap();
            let work = tmp.path().join("stage");
            let versions = tmp.path().join("versions");
            let libs = tmp.path().join("libraries");
            put(&versions.join("profile/profile.json"), b"old version");
            put(&versions.join("sibling/sibling.json"), b"other profile");
            put(&libs.join("one/a.jar"), b"old shared bytes");
            put(&libs.join("one/untouched.jar"), b"unrelated file");
            put(&libs.join("three/c.jar"), b"old final file");
            put(&work.join("versions/profile/profile.json"), b"new version");
            for rel in ["one/a.jar", "second/new/b.jar", "three/c.jar"] {
                put(&work.join("libraries").join(rel), b"new library");
            }
            let mut attempted = Vec::new();
            let error = install_with(&work, "profile", &versions, &libs, |src, dst| {
                let name = dst.file_name().unwrap().to_string_lossy().to_string();
                attempted.push(name.clone());
                if name == failure { return Err(io::Error::from(ErrorKind::PermissionDenied)); }
                fs::rename(src, dst)
            }).unwrap_err();
            assert!(matches!(error, AppError::Io(e) if e.kind() == ErrorKind::PermissionDenied));
            assert_eq!(attempted.first().map(String::as_str), Some("a.jar"));
            assert!(attempted.contains(&"b.jar".into()));
            assert_eq!(fs::read(versions.join("profile/profile.json")).unwrap(), b"old version");
            assert_eq!(fs::read(versions.join("sibling/sibling.json")).unwrap(), b"other profile");
            assert_eq!(fs::read(libs.join("one/a.jar")).unwrap(), b"old shared bytes");
            assert_eq!(fs::read(libs.join("three/c.jar")).unwrap(), b"old final file");
            assert_eq!(fs::read(libs.join("one/untouched.jar")).unwrap(), b"unrelated file");
            assert!(!libs.join("second").exists());
            assert!(!fs::read_dir(&libs).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".arbuz")));
            install(&work, "profile", &versions, &libs).unwrap();
            assert_eq!(fs::read(versions.join("profile/profile.json")).unwrap(), b"new version");
            assert_eq!(fs::read(libs.join("second/new/b.jar")).unwrap(), b"new library");
        }
    }
}
