//! Карантин (параноидальный режим): заблокированные моды переносятся в
//! `<instance>/quarantine/` и не удаляются.

use crate::error::{err, Res};
use std::path::Path;

/// Имя файла в карантине не должно выходить за пределы папки.
fn safe_name(name: &str) -> Res<String> {
    let n = name.trim();
    if n.is_empty()
        || n.len() > 200
        || n.contains(['/', '\\', ':', '\0'])
        || n == "."
        || n == ".."
        || n.starts_with('.')
    {
        return err("Некорректное имя файла");
    }
    Ok(n.to_string())
}

/// Проверка хеша непосредственно перед переносом.
pub(crate) fn matches_hash(path: &Path, expected: &str) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(mut file) = std::fs::File::open(path) else { return false; };
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).is_ok() && hex::encode(hash.finalize()).eq_ignore_ascii_case(expected)
}

/// Не перезаписывает существующий файл, включая гонку между проверкой и переносом.
fn move_no_replace(src: &Path, dst: &Path) -> Res<()> {
    match std::fs::hard_link(src, dst) {
        Ok(()) => {},
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e.into()),
        Err(_) => {
            let mut input = std::fs::File::open(src)?;
            let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
            if let Err(e) = std::io::copy(&mut input, &mut output).and_then(|_| output.sync_all()) {
                drop(output);
                let _ = std::fs::remove_file(dst);
                return Err(e.into());
            }
        }
    }
    if let Err(e) = std::fs::remove_file(src) {
        let _ = std::fs::remove_file(dst);
        return Err(e.into());
    }
    Ok(())
}

/// Переносит файл в папку карантина. Если имя занято — добавляет суффикс.
/// Возвращает имя файла в карантине.
pub(crate) fn move_file(src: &Path, quarantine_dir: &Path, name: &str) -> Res<String> {
    let name = safe_name(name)?;
    std::fs::create_dir_all(quarantine_dir)?;
    let mut dst = quarantine_dir.join(&name);
    let stem = Path::new(&name).file_stem().and_then(|s| s.to_str()).unwrap_or("mod");
    let ext = Path::new(&name).extension().and_then(|s| s.to_str()).unwrap_or("jar");
    let mut i = 1u32;
    while dst.exists() {
        if i > 999 {
            return err("В карантине уже есть такой файл");
        }
        dst = quarantine_dir.join(format!("{stem}.{i}.{ext}"));
        i += 1;
    }
    move_no_replace(src, &dst)?;
    Ok(dst.file_name().and_then(|s| s.to_str()).unwrap_or(&name).to_string())
}

/// Список файлов в карантине.
pub(crate) fn list(quarantine_dir: &Path) -> Res<Vec<String>> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(quarantine_dir) {
        Ok(rd) => rd,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(error) => return Err(error.into()),
    };
    for entry in rd {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            if let Some(name) = entry.file_name().to_str() {
                out.push(name.to_string());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Возвращает файл из карантина в указанную папку.
pub(crate) fn restore(quarantine_dir: &Path, mods_dir: &Path, name: &str) -> Res<()> {
    let name = safe_name(name)?;
    let src = quarantine_dir.join(&name);
    if !src.is_file() {
        return err("Файла нет в карантине");
    }
    std::fs::create_dir_all(mods_dir)?;
    move_no_replace(&src, &mods_dir.join(&name))?;
    Ok(())
}

/// Окончательно удаляет файл из карантина.
pub(crate) fn remove(quarantine_dir: &Path, name: &str) -> Res<()> {
    let name = safe_name(name)?;
    let src = quarantine_dir.join(&name);
    if !src.is_file() {
        return err("Файла нет в карантине");
    }
    std::fs::remove_file(&src)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arbuz-quar-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn move_and_restore_round_trip() {
        let dir = tmp("rt");
        let mods = dir.join("mods");
        let q = dir.join("quarantine");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("evil.jar"), b"jar").unwrap();

        let name = move_file(&mods.join("evil.jar"), &q, "evil.jar").expect("move");
        assert_eq!(name, "evil.jar");
        assert!(!mods.join("evil.jar").exists());
        assert!(q.join("evil.jar").is_file());
        assert_eq!(list(&q).unwrap(), vec!["evil.jar".to_string()]);

        restore(&q, &mods, "evil.jar").expect("restore");
        assert!(mods.join("evil.jar").is_file());
        assert!(list(&q).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_quarantine_is_empty_but_invalid_path_is_an_error() {
        let dir = tmp("list_error");
        let path = dir.join("quarantine");
        assert!(list(&path).unwrap().is_empty());
        std::fs::write(&path, b"not a directory").unwrap();
        assert!(list(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn name_collision_gets_suffix() {
        let dir = tmp("col");
        let q = dir.join("q");
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(dir.join("a.jar"), b"1").unwrap();
        std::fs::write(dir.join("b.jar"), b"2").unwrap();
        let first = move_file(&dir.join("a.jar"), &q, "a.jar").unwrap();
        let second = move_file(&dir.join("b.jar"), &q, "a.jar").unwrap();
        assert_eq!(first, "a.jar");
        assert_ne!(second, "a.jar");
        assert!(q.join(&second).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_does_not_overwrite() {
        let dir = tmp("restore_collision");
        let mods = dir.join("mods");
        let q = dir.join("q");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(mods.join("same.jar"), b"original").unwrap();
        std::fs::write(q.join("same.jar"), b"quarantined").unwrap();
        assert!(restore(&q, &mods, "same.jar").is_err());
        assert_eq!(std::fs::read(mods.join("same.jar")).unwrap(), b"original");
        assert_eq!(std::fs::read(q.join("same.jar")).unwrap(), b"quarantined");
    }

    #[test]
    fn traversal_names_rejected() {
        let dir = tmp("tr");
        assert!(safe_name("../evil.jar").is_err());
        assert!(safe_name("C:\\x").is_err());
        assert!(safe_name("").is_err());
        assert!(safe_name("normal-mod.jar").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
