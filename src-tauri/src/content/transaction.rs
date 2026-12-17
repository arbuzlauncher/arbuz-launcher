//! Stage changed files on the game volume; publish only after every download
//! and validation succeeds. Reversible writes keep the previous file until the
//! last (atomic) metadata write succeeds.
use crate::error::{err, AppError, Res};
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

const TRANSACTION_PREFIX: &str = ".arbuz-transaction-";
const PENDING_MARKER: &str = "commit-in-progress.json";

/// A previous process may have died between two commits. Leave every
/// byte alone; only an inspected/repaired folder may be used again.
pub(crate) fn require_ready(game: &Path) -> Res<()> {
    let dir = match fs::read_dir(game) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in dir {
        let entry = entry?;
        let name = entry.file_name();
        let valid = name
            .to_str()
            .and_then(|s| s.strip_prefix(TRANSACTION_PREFIX))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        if !valid || !entry.file_type()?.is_dir() {
            continue;
        }
        let work = entry.path();
        match fs::symlink_metadata(work.join(PENDING_MARKER)) {
            Ok(_) => return err(format!(
                "Обновление файлов профиля было прервано. Проверьте незавершённую операцию в {} и её резервные копии previous перед запуском. Лаунчер не изменяет эти файлы автоматически.",
                work.display()
            )),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn record_commit(work: &Path, install: &BTreeSet<String>, remove: &BTreeSet<String>) -> Res<()> {
    let journal = serde_json::to_vec_pretty(&serde_json::json!({
        "version": 1, "install": install, "remove": remove,
    }))?;
    let mut marker = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(work.join(PENDING_MARKER))?;
    marker.write_all(&journal)?;
    marker.sync_all()?;
    // Directory fsync is available on Unix. On Windows this detects
    // process interruption, not all power-loss/orderings of directory writes.
    #[cfg(unix)]
    fs::File::open(work)?.sync_all()?;
    Ok(())
}

pub(crate) struct ScratchDir {
    path: PathBuf,
    keep: bool,
}

impl ScratchDir {
    pub(crate) fn new(parent: &Path, purpose: &str) -> Res<Self> {
        fs::create_dir_all(parent)?;
        let path = parent.join(format!(
            ".arbuz-{purpose}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&path)?;
        Ok(Self { path, keep: false })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

pub(crate) struct Transaction {
    game: PathBuf,
    work: ScratchDir,
    staged: PathBuf,
}

struct Applied {
    dest: PathBuf,
    backup: Option<PathBuf>,
    installed: bool,
}

impl Transaction {
    pub(crate) fn new(game: &Path) -> Res<Self> {
        require_ready(game)?;
        let work = ScratchDir::new(game, "transaction")?;
        let staged = work.path().join("files");
        fs::create_dir(&staged)?;
        Ok(Self {
            game: game.to_path_buf(),
            work,
            staged,
        })
    }

    pub(crate) fn stage(&self) -> &Path {
        &self.staged
    }

    pub(crate) fn commit<T: Serialize>(
        mut self,
        remove: BTreeSet<String>,
        metadata: &Path,
        value: &T,
    ) -> Res<()> {
        let mut files = BTreeSet::new();
        for entry in walkdir::WalkDir::new(&self.staged) {
            let entry = entry.map_err(|e| AppError::Msg(e.to_string()))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(&self.staged)
                .map_err(|e| AppError::Msg(e.to_string()))?;
            files.insert(super::rel_slash(rel));
        }

        let dir = self.work.path().join("previous");
        fs::create_dir(&dir)?;
        let mut applied = Vec::new();
        let data = serde_json::to_vec_pretty(value)?;
        let result = (|| {
            // Validate all paths before touching any existing files.
            let paths: Vec<_> = remove
                .union(&files)
                .map(|rel| {
                    Ok((
                        rel,
                        checked_destination(&self.game, rel)?,
                        super::safe_join(&dir, rel)?,
                    ))
                })
                .collect::<Res<_>>()?;
            record_commit(self.work.path(), &files, &remove)?;
            for (rel, dest, backup) in paths {
                let staged = if files.contains(rel) {
                    Some(super::safe_join(&self.staged, rel)?)
                } else {
                    None
                };
                apply_one(dest, backup, staged, &mut applied)?;
            }
            write_metadata(metadata, &data)
        })();

        if let Err(failure) = result {
            let mut rollback_error = None;
            while let Some(step) = applied.pop() {
                if let Err(e) = rollback_one(step) {
                    rollback_error.get_or_insert(e);
                }
            }
            if let Some(e) = rollback_error {
                self.work.keep = true;
                return err(format!(
                    "Не удалось завершить операцию ({failure}) и полностью восстановить файлы ({e}). Резервные копии: {}",
                    dir.display()
                ));
            }
            let _ = fs::remove_file(self.work.path().join(PENDING_MARKER));
            return Err(failure);
        }

        let _ = fs::remove_file(self.work.path().join(PENDING_MARKER));
        Ok(())
    }
}

fn checked_destination(game: &Path, rel: &str) -> Res<PathBuf> {
    let path =
        super::safe_rel(rel).ok_or_else(|| AppError::Msg("Недопустимый путь файла".into()))?;
    let mut walk = game.to_path_buf();
    for piece in path.components() {
        walk.push(piece);
        match fs::symlink_metadata(&walk) {
            Ok(m) if m.file_type().is_symlink() => {
                return err(format!("Нельзя заменять файл через ссылку: {rel}"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(walk)
}

fn apply_one(
    dest: PathBuf,
    backup_path: PathBuf,
    staged: Option<PathBuf>,
    applied: &mut Vec<Applied>,
) -> Res<()> {
    let backup = match fs::symlink_metadata(&dest) {
        Ok(m) if m.is_file() => {
            if let Some(parent) = backup_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&dest, &backup_path)?;
            Some(backup_path)
        }
        Ok(_) => return err(format!("Вместо файла существует папка: {}", dest.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    applied.push(Applied {
        dest,
        backup,
        installed: false,
    });
    if let Some(src) = staged {
        let step = applied.last_mut().expect("registered operation");
        if let Some(parent) = step.dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(src, &step.dest)?;
        step.installed = true;
    }
    Ok(())
}

fn rollback_one(step: Applied) -> std::io::Result<()> {
    if step.installed {
        fs::remove_file(&step.dest)?;
    }
    if let Some(backup) = step.backup {
        fs::rename(backup, &step.dest)?;
    }
    Ok(())
}

fn write_metadata(path: &Path, bytes: &[u8]) -> Res<()> {
    let tmp = path.with_file_name(format!(".arbuz-meta-{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| -> Res<()> {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_commit_is_reported_without_touching_backups() {
        let tmp = ScratchDir::new(&std::env::temp_dir(), "transaction-test").unwrap();
        let game = tmp.path().join("minecraft");
        let tx = Transaction::new(&game).unwrap();
        let work = tx.work.path();
        // An abandoned download that never began committing is harmless.
        assert!(require_ready(&game).is_ok());
        let previous = work.join("previous");
        fs::create_dir(&previous).unwrap();
        fs::write(previous.join("sample.txt"), b"original").unwrap();
        fs::write(game.join("sample.txt"), b"partially applied").unwrap();
        record_commit(
            work,
            &BTreeSet::from(["sample.txt".into()]),
            &BTreeSet::new(),
        )
        .unwrap();

        let error = require_ready(&game).unwrap_err().to_string();
        assert!(error.contains(&work.to_string_lossy().to_string()));
        assert!(Transaction::new(&game).is_err());
        assert_eq!(fs::read(previous.join("sample.txt")).unwrap(), b"original");
        assert_eq!(
            fs::read(game.join("sample.txt")).unwrap(),
            b"partially applied"
        );
    }

    #[test]
    fn commit_replaces_and_removes_only_managed_files() {
        let tmp = ScratchDir::new(&std::env::temp_dir(), "transaction-test").unwrap();
        let game = tmp.path().join("minecraft");
        let tx = Transaction::new(&game).unwrap();
        fs::create_dir_all(game.join("config")).unwrap();
        fs::write(game.join("config/old.txt"), "old").unwrap();
        fs::write(game.join("config/user.txt"), "user").unwrap();
        fs::create_dir(tx.stage().join("config")).unwrap();
        fs::write(tx.stage().join("config/new.txt"), "new").unwrap();
        let metadata = tmp.path().join("pack.json");
        tx.commit(BTreeSet::from(["config/old.txt".into()]), &metadata, &"v2")
            .unwrap();
        assert_eq!(
            fs::read_to_string(game.join("config/new.txt")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(game.join("config/user.txt")).unwrap(),
            "user"
        );
        assert!(!game.join("config/old.txt").exists());
        assert_eq!(fs::read_to_string(metadata).unwrap(), "\"v2\"");
        require_ready(&game).unwrap();
    }

    #[test]
    fn failed_metadata_restores_replaced_and_removed_files() {
        let tmp = ScratchDir::new(&std::env::temp_dir(), "transaction-test").unwrap();
        let game = tmp.path().join("minecraft");
        let tx = Transaction::new(&game).unwrap();
        fs::write(game.join("a.txt"), "old").unwrap();
        fs::write(game.join("b.txt"), "removed").unwrap();
        fs::write(tx.stage().join("a.txt"), "new").unwrap();
        fs::write(tx.stage().join("c.txt"), "new file").unwrap();
        let impossible = tmp.path().join("missing/pack.json");
        assert!(tx
            .commit(BTreeSet::from(["b.txt".into()]), &impossible, &"v2")
            .is_err());
        assert_eq!(fs::read_to_string(game.join("a.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(game.join("b.txt")).unwrap(), "removed");
        assert!(!game.join("c.txt").exists());
        require_ready(&game).unwrap();
    }
}
