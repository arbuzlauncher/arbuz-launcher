//! Maps a Java stack frame's binary class name to its mod archive for the
//! console. Only archive entry names and the mod's existing metadata are read.

use crate::{content, paths};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ClassOwner {
    pub name: String,
    /// Relative archive path such as `mods/foo.jar`.
    pub file: String,
}

fn class_path(class: &str) -> Option<String> {
    let class = class.trim();
    if class.len() > 400
        || !class.split('.').all(|segment| {
            !segment.is_empty()
                && segment.chars().all(|c| c.is_alphanumeric() || matches!(c, '$' | '_'))
        })
    {
        return None;
    }
    Some(class.replace('.', "/"))
}

fn find_jar(mods_dir: &Path, binary_class: &str) -> Option<PathBuf> {
    let path = class_path(binary_class)?;
    let exact = format!("{path}.class");
    let inner = format!("{path}$");
    let mut jars: Vec<_> = std::fs::read_dir(mods_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| {
            file.is_file()
                && file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        })
        .collect();
    jars.sort();

    // Prefer an exact match in any archive. Only use the first nested match
    // when the outer class is unavailable in every archive.
    let mut fallback = None;
    for jar in jars {
        let Ok(file) = std::fs::File::open(&jar) else {
            continue;
        };
        let Ok(mut archive) = zip::ZipArchive::new(file) else {
            continue;
        };
        if archive.by_name(&exact).is_ok_and(|entry| entry.is_file()) {
            return Some(jar);
        }
        if fallback.is_none()
            && archive
                .file_names()
                .any(|name| name.starts_with(&inner) && name.ends_with(".class") && !name[inner.len()..].contains('/'))
        {
            fallback = Some(jar);
        }
    }
    fallback
}

/// Find the installed mod archive for a class (including `Foo$1`).
pub async fn find_owner(id: &str, class: &str) -> crate::error::Res<Option<ClassOwner>> {
    paths::validate_instance_id(id)?;
    let game = paths::instance_minecraft_dir(id);
    let mods = game.join("mods");
    let class = class.to_owned();
    let Some(jar) = tokio::task::spawn_blocking(move || find_jar(&mods, &class)).await? else {
        return Ok(None);
    };
    let rel = content::rel_slash(jar.strip_prefix(&game).unwrap_or(&jar));
    let name = tokio::task::spawn_blocking(move || {
        let name = content::read_meta(&jar).0;
        if name.trim().is_empty() {
            jar.file_stem().and_then(|n| n.to_str()).unwrap_or("mod").to_owned()
        } else {
            name
        }
    }).await?;
    Ok(Some(ClassOwner { name, file: rel }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn archive(path: &Path, names: &[&str]) {
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for name in names {
            archive
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(b"inert fixture; not bytecode").unwrap();
        }
        archive.finish().unwrap();
    }

    #[test]
    fn console_class_attribution_follows_jar_entry_paths_and_exact_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("a-fallback.jar");
        let primary = dir.path().join("b-primary.jar");
        archive(
            &fallback,
            &[
                "com/example/Foo$Foreign.class",
                "com/example/Outer$1.class",
                "com/example/Lure$dir/fake.class",
            ],
        );
        archive(
            &primary,
            &[
                "com/example/Foo.class",
                "com/example/Foo$Inner.class",
                "Plain.class",
                "X.class",
            ],
        );
        assert_eq!(find_jar(dir.path(), "com.example.Foo"), Some(primary.clone()));
        assert_eq!(find_jar(dir.path(), "com.example.Foo$Inner"), Some(primary.clone()));
        assert_eq!(find_jar(dir.path(), "com.example.Outer"), Some(fallback.clone()));
        assert_eq!(find_jar(dir.path(), "com.example.Outer$1"), Some(fallback));
        assert_eq!(find_jar(dir.path(), "Plain"), Some(primary.clone()));
        assert_eq!(find_jar(dir.path(), "X"), Some(primary));
        for absent in ["com.example.Missing", "com.example.Lure", "com..example.Foo", "", "com/example/Foo"] {
            assert_eq!(find_jar(dir.path(), absent), None);
        }
    }
}
