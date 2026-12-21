//! Stage changed files on the game volume; publish only after every download
//! and validation succeeds. Reversible writes keep the previous file until the
//! last (atomic) metadata write succeeds.
use crate::error::{err, AppError, Res};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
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
    checked: bool,
    prior_digest: Option<String>,
    published: Option<(PathBuf, String)>,
}

/// Track both physical forms, including absent paths, so newly encountered
/// outside edits cannot become owned or be hidden by a full-pack update.
#[derive(Debug, Default)]
pub(crate) struct ObservedFiles(BTreeMap<String, Option<String>>);

impl ObservedFiles {
    pub(crate) fn observe(&mut self, game: &Path, rel: &str) -> Res<()> {
        if !self.0.contains_key(rel) {
            let path = checked_destination(game, rel)?;
            self.0.insert(rel.to_owned(), current_digest(&path)?);
        }
        Ok(())
    }

    pub(crate) fn get(&self, rel: &str) -> Option<&String> {
        self.0.get(rel).and_then(Option::as_ref)
    }

    fn verify(&self, game: &Path, except: &BTreeSet<String>) -> Res<()> {
        for (rel, digest) in &self.0 {
            if !except.contains(rel) {
                verify_digest(&checked_destination(game, rel)?, digest.as_deref())?;
            }
        }
        Ok(())
    }
}

fn current_digest(path: &Path) -> Res<Option<String>> {
    super::existing_file(path)?.then(|| super::file_sha1(path)).transpose()
}

fn verify_digest(path: &Path, expected: Option<&str>) -> Res<()> {
    if current_digest(path)?.as_deref() != expected {
        return err(format!("Файл {} изменился во время обновления. Обновление не применено.", path.display()));
    }
    Ok(())
}

fn move_noclobber(from: &Path, dest: &Path) -> std::io::Result<()> {
    let mut temporary = tempfile::TempPath::try_from_path(from)?;
    // A failed move must never use TempPath's default removal of its source.
    temporary.disable_cleanup(true);
    temporary.persist_noclobber(dest).map_err(|e| e.error)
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
        self,
        remove: BTreeSet<String>,
        metadata: &Path,
        value: &T,
    ) -> Res<()> {
        self.commit_inner(remove, metadata, value, None)
    }

    pub(crate) fn commit_checked<T: Serialize>(
        self,
        remove: BTreeSet<String>,
        metadata: &Path,
        value: &T,
        observed: &ObservedFiles,
    ) -> Res<()> {
        self.commit_inner(remove, metadata, value, Some(observed))
    }

    fn commit_inner<T: Serialize>(
        mut self,
        remove: BTreeSet<String>,
        metadata: &Path,
        value: &T,
        observed: Option<&ObservedFiles>,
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
            let changed: BTreeSet<_> = remove.union(&files).cloned().collect();
            if let Some(observed) = observed {
                if changed.iter().any(|rel| !observed.0.contains_key(rel)) {
                    return err("В обновлении есть непроверенный путь. Файлы профиля не изменены.");
                }
                observed.verify(&self.game, &BTreeSet::new())?;
            }
            record_commit(self.work.path(), &files, &remove)?;
            for (rel, dest, backup) in paths {
                let staged = if files.contains(rel) {
                    Some(super::safe_join(&self.staged, rel)?)
                } else {
                    None
                };
                if let Some(observed) = observed {
                    apply_checked(dest, backup, staged, observed.get(rel).cloned(), &mut applied)?;
                } else {
                    apply_one(dest, backup, staged, &mut applied)?;
                }
            }
            if let Some(observed) = observed {
                observed.verify(&self.game, &changed)?;
                for step in &applied {
                    if let Some(backup) = &step.backup {
                        verify_digest(backup, step.prior_digest.as_deref())?;
                    }
                    verify_digest(&step.dest, step.published.as_ref().map(|(_, hash)| hash.as_str()))?;
                }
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
                    "Не удалось завершить операцию ({failure}) и полностью восстановить файлы ({e}). Сохранённые файлы в папке операции: {}",
                    self.work.path().display()
                ));
            }
            let _ = fs::remove_file(self.work.path().join(PENDING_MARKER));
            return Err(failure);
        }

        let _ = fs::remove_file(self.work.path().join(PENDING_MARKER));
        Ok(())
    }
}

pub(crate) fn checked_destination(game: &Path, rel: &str) -> Res<PathBuf> {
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
        checked: false,
        prior_digest: None,
        published: None,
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

fn apply_checked(
    dest: PathBuf,
    backup_path: PathBuf,
    staged: Option<PathBuf>,
    expected: Option<String>,
    applied: &mut Vec<Applied>,
) -> Res<()> {
    verify_digest(&dest, expected.as_deref())?;
    // Check staged data before moving anything on the live side.
    let published = staged
        .map(|from| super::file_sha1(&from).map(|hash| (from, hash)))
        .transpose()?;
    let backup = if expected.is_some() {
        if let Some(parent) = backup_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&dest, &backup_path)?;
        Some(backup_path)
    } else {
        None
    };
    applied.push(Applied {
        dest,
        backup,
        installed: false,
        checked: true,
        prior_digest: expected,
        published,
    });
    let step = applied.last_mut().expect("registered operation");
    if let Some(backup) = &step.backup {
        // An external editor may have won between validation and rename.
        verify_digest(backup, step.prior_digest.as_deref())?;
    }
    if let Some((from, _)) = &step.published {
        if let Some(parent) = step.dest.parent() {
            fs::create_dir_all(parent)?;
        }
        move_noclobber(from, &step.dest)?;
        step.installed = true;
    }
    Ok(())
}

fn rollback_one(step: Applied) -> Res<()> {
    if !step.checked {
        if step.installed {
            fs::remove_file(&step.dest)?;
        }
        if let Some(backup) = step.backup {
            fs::rename(backup, &step.dest)?;
        }
        return Ok(());
    }

    if step.installed {
        let (scratch, installed_digest) = step.published.as_ref().expect("published operation");
        // Capture and inspect these bytes: do not unlink a user's edit made
        // between a preflight digest and the filesystem operation.
        verify_digest(&step.dest, Some(installed_digest))?;
        move_noclobber(&step.dest, scratch)?;
        if let Err(changed) = verify_digest(scratch, Some(installed_digest)) {
            move_noclobber(scratch, &step.dest)?;
            return Err(changed);
        }
    }
    if let Some(backup) = step.backup {
        // If an outside writer recreated the destination, keep both its
        // live copy and our on-volume backup for explicit recovery.
        move_noclobber(&backup, &step.dest)?;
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
    fn checked_publication_rolls_back_after_metadata_error() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game");
        let tx = Transaction::new(&game).unwrap();
        fs::write(game.join("overwrite.txt"), b"original").unwrap();
        fs::write(game.join("retire.txt"), b"retired original").unwrap();
        let mut observed = ObservedFiles::default();
        for rel in ["overwrite.txt", "retire.txt", "add.txt"] {
            observed.observe(&game, rel).unwrap();
        }
        fs::write(tx.stage().join("overwrite.txt"), b"updated").unwrap();
        fs::write(tx.stage().join("add.txt"), b"new").unwrap();
        let missing = temp.path().join("missing/receipt.json");
        assert!(tx.commit_checked(BTreeSet::from(["retire.txt".into()]), &missing, &"v2", &observed).is_err());
        assert_eq!(fs::read(game.join("overwrite.txt")).unwrap(), b"original");
        assert_eq!(fs::read(game.join("retire.txt")).unwrap(), b"retired original");
        assert!(!game.join("add.txt").exists());
        assert!(require_ready(&game).is_ok());
    }

    #[test]
    fn checked_rollback_does_not_replace_an_independent_live_edit() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("live.txt");
        let backup = temp.path().join("previous.txt");
        let staged = temp.path().join("staged.txt");
        fs::write(&dest, b"managed old").unwrap();
        fs::write(&staged, b"managed new").unwrap();
        let expected = current_digest(&dest).unwrap();
        let mut steps = Vec::new();
        apply_checked(dest.clone(), backup.clone(), Some(staged.clone()), expected, &mut steps).unwrap();
        fs::write(&dest, b"independent edit").unwrap();
        assert!(rollback_one(steps.pop().unwrap()).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"independent edit");
        assert_eq!(fs::read(&backup).unwrap(), b"managed old");
        assert!(!staged.exists());
        // A no-clobber move also preserves the only source copy on failure.
        assert!(move_noclobber(&backup, &dest).is_err());
        assert_eq!(fs::read(backup).unwrap(), b"managed old");
    }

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
