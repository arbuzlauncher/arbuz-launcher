//! Синхронизация настроек между инстансами (Б1).
//!
//! Пользователь выбирает «главный» профиль и набор ключей options.txt
//! (+ опционально servers.dat). Перед запуском любого другого профиля
//! лаунчер подмешивает ТОЛЬКО выбранные ключи, причём только те, что целевая
//! версия игры знает (ключ уже присутствует в её options.txt) — в разных
//! версиях Minecraft наборы ключей отличаются. Файл целиком не копируется.

use crate::error::Res;
use crate::paths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use tokio::io::AsyncWriteExt;

/// Атомарная запись байтов: временный файл + rename (как у JSON в store).
pub(crate) async fn write_bytes_atomic(path: &Path, data: &[u8]) -> Res<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    tokio::fs::create_dir_all(parent).await?;
    let tmp = parent.join(format!(".arbuz-sync-{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .await?;
    let result = async {
        file.write_all(data).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&tmp, path).await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    result?;
    Ok(())
}

async fn read_optional(path: &Path) -> Res<Option<Vec<u8>>> {
    match tokio::fs::read(path).await {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

async fn ensure_original_backup(path: &Path, data: &[u8]) -> Res<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(m) if m.is_file() => return Ok(()),
        Ok(_) => {
            return crate::error::err(format!("Путь резервной копии занят: {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // A profile has at most one start in preparation. Create the backup with
    // exclusive creation anyway, so concurrent jobs can never overwrite it.
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    let result = async {
        file.write_all(data).await?;
        file.sync_all().await
    }
    .await;
    drop(file);
    if result.is_err() {
        let _ = tokio::fs::remove_file(path).await;
    }
    result?;
    Ok(())
}

async fn sync_server_list(src: &Path, dst: &Path) -> Res<()> {
    let Some(incoming) = read_optional(src).await? else {
        return Ok(());
    };
    if let Some(old) = read_optional(dst).await? {
        if old == incoming {
            return Ok(());
        }
        let backup = dst.with_file_name("servers.dat.bak-sync");
        // Don't touch the live file if the original cannot be safely kept.
        ensure_original_backup(&backup, &old).await?;
    }
    write_bytes_atomic(dst, &incoming).await
}

/// Настройки синхронизации (в config.json).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncSettings {
    /// id главного профиля.
    pub master: String,
    /// Выбранные ключи options.txt.
    pub keys: Vec<String>,
    /// Переносить servers.dat (список серверов).
    pub servers_dat: bool,
}

/// Разбирает options.txt в (ключ -> значение). Строки без ':' пропускаются.
pub(crate) fn parse_options(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            out.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    out
}

/// Собирает текст options.txt из карты (сортировка ключей устойчива —
/// как в BTreeMap).
pub(crate) fn render_options(map: &BTreeMap<String, String>) -> String {
    let mut s = String::new();
    for (k, v) in map {
        s.push_str(&format!("{k}:{v}\n"));
    }
    s
}

/// Подмешивает выбранные ключи из `master` в `target` (in-memory).
/// Подмешиваются только ключи, которые целевой файл уже знает: у другой
/// версии игры их может не быть, такие пропускаются. Возвращает фактически
/// применённые ключи.
pub(crate) fn merge_options(
    master: &BTreeMap<String, String>,
    target: &mut BTreeMap<String, String>,
    selected: &[String],
) -> Vec<String> {
    let mut applied = Vec::new();
    for key in selected {
        if let Some(v) = master.get(key) {
            if target.contains_key(key) && target.get(key) != Some(v) {
                target.insert(key.clone(), v.clone());
                applied.push(key.clone());
            } else if target.contains_key(key) {
                applied.push(key.clone());
            }
        }
    }
    applied
}

fn options_path(id: &str) -> std::path::PathBuf {
    paths::instance_minecraft_dir(id).join("options.txt")
}

/// Ключи и значения из options.txt главного профиля (для списка в UI).
pub async fn master_keys(master: &str) -> Res<BTreeMap<String, String>> {
    crate::paths::validate_instance_id(master)?;
    match tokio::fs::read_to_string(options_path(master)).await {
        Ok(text) => Ok(parse_options(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

/// Применяет синхронизацию к профилю `id` перед запуском. Главный профиль
/// и профили без options.txt пропускаются тихо.
pub async fn apply_before_launch(id: &str, st: &SyncSettings) -> Res<()> {
    if st.master.is_empty() || st.keys.is_empty() && !st.servers_dat {
        return Ok(());
    }
    if id == st.master {
        return Ok(());
    }
    crate::paths::validate_instance_id(id)?;
    crate::paths::validate_instance_id(&st.master)?;

    // options.txt: подмешиваем выбранные ключи.
    if !st.keys.is_empty() {
        let master = master_keys(&st.master).await.unwrap_or_default();
        if !master.is_empty() {
            let path = options_path(id);
            if let Ok(text) = tokio::fs::read_to_string(&path).await {
                let mut target = parse_options(&text);
                let applied = merge_options(&master, &mut target, &st.keys);
                if !applied.is_empty() {
                    let data = render_options(&target);
                    write_bytes_atomic(&path, data.as_bytes()).await?;
                }
            }
            // Нет options.txt у цели — игра ещё не запускалась: нечего
            // подмешивать, версии ключей неизвестны.
        }
    }

    // servers.dat: перенос списка серверов главного профиля (замена,
    // старый файл остаётся рядом как servers.dat.bak-sync).
    if st.servers_dat {
        let src = paths::instance_minecraft_dir(&st.master).join("servers.dat");
        let dst = paths::instance_minecraft_dir(id).join("servers.dat");
        sync_server_list(&src, &dst).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repeated_server_list_sync_keeps_original_backup() {
        let dir = std::env::temp_dir().join(format!("arbuz-sync-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let src = dir.join("master.dat");
        let dst = dir.join("servers.dat");
        let backup = dir.join("servers.dat.bak-sync");
        tokio::fs::write(&dst, b"original").await.unwrap();
        tokio::fs::write(&src, b"one").await.unwrap();
        sync_server_list(&src, &dst).await.unwrap();
        sync_server_list(&src, &dst).await.unwrap();
        tokio::fs::write(&src, b"two").await.unwrap();
        sync_server_list(&src, &dst).await.unwrap();
        assert_eq!(tokio::fs::read(&dst).await.unwrap(), b"two");
        assert_eq!(tokio::fs::read(&backup).await.unwrap(), b"original");
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    async fn unavailable_backup_leaves_destination_unchanged() {
        let dir = std::env::temp_dir().join(format!("arbuz-sync-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(dir.join("servers.dat.bak-sync"))
            .await
            .unwrap();
        let src = dir.join("master.dat");
        let dst = dir.join("servers.dat");
        tokio::fs::write(&dst, b"original").await.unwrap();
        tokio::fs::write(&src, b"new").await.unwrap();
        assert!(sync_server_list(&src, &dst).await.is_err());
        assert_eq!(tokio::fs::read(&dst).await.unwrap(), b"original");
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn parse_options_skips_comments_and_garbage() {
        let text = "# комментарий\nfov:70.0\nkey_key.forward:key.keyboard.w\n\nбез двоеточия\n";
        let m = parse_options(text);
        assert_eq!(m.get("fov").map(String::as_str), Some("70.0"));
        assert_eq!(
            m.get("key_key.forward").map(String::as_str),
            Some("key.keyboard.w")
        );
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn render_round_trips() {
        let m = opts(&[("a", "1"), ("b", "2")]);
        let text = render_options(&m);
        assert_eq!(parse_options(&text), m);
    }

    #[test]
    fn merge_only_known_keys_and_changed_values() {
        let master = opts(&[
            ("fov", "90.0"),
            ("gamma", "1.0"),
            ("soundCategory_music", "0.2"),
        ]);
        // Целевая версия знает fov и gamma, не знает soundCategory_music.
        let mut target = opts(&[("fov", "70.0"), ("gamma", "1.0"), ("renderDistance", "12")]);
        let applied = merge_options(
            &master,
            &mut target,
            &["fov".into(), "gamma".into(), "soundCategory_music".into()],
        );
        assert_eq!(target.get("fov").map(String::as_str), Some("90.0"));
        assert_eq!(target.get("gamma").map(String::as_str), Some("1.0"));
        assert!(!target.contains_key("soundCategory_music"));
        assert_eq!(applied, vec!["fov".to_string(), "gamma".to_string()]);
        // renderDistance не тронут.
        assert_eq!(target.get("renderDistance").map(String::as_str), Some("12"));
    }
}
