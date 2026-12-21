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

// A legacy build could leave a partial regular file at the reserved name.
// Never replace it (it could still be useful for manual recovery).
fn existing_backup(path: &Path) -> Res<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {
            let bytes = std::fs::read(path)?;
            crate::servers::validate_servers_bytes(&bytes).map_err(|e| {
                crate::error::AppError::Msg(format!("Повреждена резервная копия {}: {e}. Список не изменён.", path.display()))
            })?;
            Ok(true)
        }
        Ok(_) => crate::error::err(format!("Путь резервной копии занят: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

struct OwnedBackup {
    path: std::path::PathBuf,
    file: same_file::Handle,
}

impl OwnedBackup {
    fn publish(path: &Path, staged: tempfile::NamedTempFile) -> Res<Option<Self>> {
        // Open an identity handle to the completed tempfile before publication.
        let file = same_file::Handle::from_file(staged.reopen()?)?;
        match staged.persist_noclobber(path) {
            Ok(_) => Ok(Some(Self { path: path.into(), file })),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                if existing_backup(path)? { Ok(None) } else { Err(e.error.into()) }
            }
            Err(e) => Err(e.error.into()),
        }
    }

    fn remove_if_unused(self, change: &Change) -> Res<()> {
        // Only retract our exact still-unmodified snapshot if the live
        // original is still present. Never remove an older/foreign backup.
        let Some(old) = change.previous.as_deref() else { return Ok(()); };
        let meta = match std::fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if !meta.is_file() || same_file::Handle::from_path(&self.path)? != self.file
            || require_plain_destination(&change.path).is_err()
            || !matches(&self.path, Some(old))? || !matches(&change.path, Some(old))? {
            return crate::error::err(format!("Резервная копия сохранена: {}", self.path.display()));
        }
        let path = self.path.clone();
        drop(self);
        std::fs::remove_file(path)?;
        Ok(())
    }
}

struct Change {
    path: std::path::PathBuf,
    previous: Option<Vec<u8>>,
    next: Vec<u8>,
}

async fn plan_servers(src: &Path, dst: &Path) -> Res<Option<Change>> {
    let Some(incoming) = read_optional(src).await? else { return Ok(None) };
    crate::servers::validate_servers_bytes(&incoming)?;
    let previous = read_optional(dst).await?;
    if let Some(old) = &previous {
        if *old == incoming { return Ok(None); }
        crate::servers::validate_servers_bytes(old)?;
    }
    Ok(Some(Change { path: dst.into(), previous, next: incoming }))
}

/// Persist replaces a directory entry, not its symlink target. Do not silently
/// sever a user's deliberately linked option/list file when committing changes.
fn require_plain_destination(path: &Path) -> Res<()> {
    use std::io::ErrorKind::NotFound;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            let is_reparse = {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let is_reparse = false;
            if metadata.is_file() && !is_reparse {
                Ok(())
            } else {
                crate::error::err(format!("Синхронизация не заменяет ссылки и другие нестандартные файлы: {}", path.display()))
            }
        }
        Err(e) if e.kind() == NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn stage(path: &Path, bytes: &[u8]) -> Res<tempfile::NamedTempFile> {
    use std::io::Write;
    let parent = path.parent().ok_or_else(|| std::io::Error::other("Нет папки назначения"))?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    if let Ok(meta) = std::fs::metadata(path) { tmp.as_file().set_permissions(meta.permissions())?; }
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

fn matches(path: &Path, bytes: Option<&[u8]>) -> Res<bool> {
    match std::fs::read(path) {
        Ok(actual) => Ok(bytes == Some(actual.as_slice())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(bytes.is_none()),
        Err(e) => Err(e.into()),
    }
}

fn commit_changes(changes: Vec<Change>, before: impl Fn(usize) -> Res<()>) -> Res<()> {
    commit_changes_with(changes, before, |temp, path| temp.persist(path).map(|_| ()).map_err(|e| e.error))
}

fn commit_changes_with(
    changes: Vec<Change>,
    before: impl Fn(usize) -> Res<()>,
    replace: impl Fn(tempfile::NamedTempFile, &Path) -> std::io::Result<()>,
) -> Res<()> {
    // Don't let a concurrent Sync in this process use an unpublished or
    // provisional first backup. External file changes are checked separately.
    static COMMIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _commit = COMMIT.lock().unwrap_or_else(|e| e.into_inner());
    let mut staged = Vec::new();
    for change in changes {
        let path = &change.path;
        require_plain_destination(path)?;
        let next = stage(path, &change.next)?;
        let rollback = change.previous.as_deref().map(|old| stage(path, old)).transpose()?;
        let original = if path.file_name().is_some_and(|name| name == "servers.dat") {
            if let Some(old) = &change.previous {
                let backup = path.with_file_name("servers.dat.bak-sync");
                let temp = if existing_backup(&backup)? { None } else { Some(stage(&backup, old)?) };
                Some((backup, temp))
            } else { None }
        } else { None };
        staged.push((change, next, rollback, original));
    }
    let mut committed: Vec<(Change, Option<tempfile::NamedTempFile>, Option<OwnedBackup>)> = Vec::new();
    for (index, (change, next, rollback, original)) in staged.into_iter().enumerate() {
        let mut published = None;
        let result = (|| -> Res<()> {
            before(index)?;
            require_plain_destination(&change.path)?;
            if !matches(&change.path, change.previous.as_deref())? {
                return crate::error::err("Файл изменился во время синхронизации");
            }
            if let Some((path, temp)) = original {
                if !existing_backup(&path)? {
                    let Some(temp) = temp else {
                        return crate::error::err("Резервная копия изменилась во время синхронизации");
                    };
                    published = OwnedBackup::publish(&path, temp)?;
                }
                // The original must be durable before committing the replacement.
                #[cfg(unix)]
                std::fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
            }
            require_plain_destination(&change.path)?;
            replace(next, &change.path)?;
            Ok(())
        })();
        if let Err(failure) = result {
            let mut problems = Vec::new();
            if let Some(provisional) = published {
                if let Err(e) = provisional.remove_if_unused(&change) { problems.push(e.to_string()); }
            }
            for (prev, backup, provisional) in committed.into_iter().rev() {
                let current = require_plain_destination(&prev.path).is_ok()
                    && matches(&prev.path, Some(&prev.next)).unwrap_or(false);
                let path = &prev.path;
                match backup {
                    Some(tmp) if current => {
                        if let Err(e) = tmp.persist(path) {
                            let why = e.error.to_string();
                            let recovery = e.file.keep().ok().map(|(_, p)| p);
                            problems.push(format!("{}: {why}, копия: {recovery:?}", path.display()));
                        }
                    }
                    Some(tmp) => {
                        let recovery = tmp.keep().ok().map(|(_, p)| p);
                        problems.push(format!("{} уже изменён, копия: {recovery:?}", path.display()));
                    }
                    None if current => if let Err(e) = std::fs::remove_file(path) { problems.push(e.to_string()); },
                    None => problems.push(format!("{} уже изменён", path.display())),
                }
                if let Some(provisional) = provisional {
                    if let Err(e) = provisional.remove_if_unused(&prev) { problems.push(e.to_string()); }
                }
            }
            if problems.is_empty() { return Err(failure); }
            return crate::error::err(format!("{failure}; не всё удалось откатить: {}", problems.join("; ")));
        }
        committed.push((change, rollback, published));
    }
    Ok(())
}

#[cfg(test)]
async fn sync_server_list(src: &Path, dst: &Path) -> Res<()> {
    commit_changes(plan_servers(src, dst).await?.into_iter().collect(), |_| Ok(()))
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

/// Preserve comments, duplicates, whitespace, order, newline style and a
/// missing final newline. Minecraft applies the last occurrence of a key.
fn update_selected(text: &str, master: &BTreeMap<String, String>, selected: &[String]) -> Option<String> {
    let target = parse_options(text);
    let mut last: BTreeMap<&str, usize> = BTreeMap::new();
    for (n, line) in text.split_inclusive('\n').enumerate() {
        let ln = line.trim();
        if !ln.starts_with('#') {
            if let Some((k, _)) = ln.split_once(':') { last.insert(k.trim(), n); }
        }
    }
    let changes: BTreeMap<usize, &str> = selected.iter().filter_map(|k| {
        let incoming = master.get(k)?;
        let n = *last.get(k.as_str())?;
        (target.get(k)? != incoming).then_some((n, incoming.as_str()))
    }).collect();
    if changes.is_empty() { return None; }
    let mut out = String::with_capacity(text.len());
    for (n, line) in text.split_inclusive('\n').enumerate() {
        if let Some(v) = changes.get(&n) {
            let (before, tail) = line.split_once(':').expect("indexed option");
            let body = tail.trim_end_matches(['\n', '\r']);
            let lead = body.len() - body.trim_start().len();
            let end = lead + body[lead..].trim_end().len();
            out.push_str(before); out.push(':'); out.push_str(&tail[..lead]);
            out.push_str(v); out.push_str(&tail[end..]);
        } else { out.push_str(line); }
    }
    Some(out)
}

/// Confirmed external folders must still be the master that was selected.
/// Preserve the read semantics of unmarked older bindings and fresh local games.
fn require_sync_master_binding(game: &Path, profile: &crate::models::Instance) -> Res<()> {
    let external = profile.game_dir.as_deref();
    let binding = profile.game_dir_binding.as_deref();
    if external.is_some() && binding.is_some() {
        crate::gamedir::require_bound_game_directory(game, external, binding)
    } else {
        crate::gamedir::require_readable_game_binding(game, external)
    }
}

/// Ключи и значения из options.txt главного профиля (для списка в UI).
pub async fn master_keys(master: &str) -> Res<BTreeMap<String, String>> {
    let profile = crate::store::read_instance(master).await?;
    let game = paths::instance_minecraft_dir(master);
    require_sync_master_binding(&game, &profile)?;
    let options = read_options(&game).await?;
    require_sync_master_binding(&game, &profile)?;
    Ok(options)
}

async fn read_options(game: &Path) -> Res<BTreeMap<String, String>> {
    match tokio::fs::read_to_string(game.join("options.txt")).await {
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
    // The configuration can remember an unavailable master after a partial
    // restore. Orphaned game files don't make it an active profile.
    let Ok(master_profile) = crate::store::read_instance(&st.master).await else { return Ok(()); };
    let source_game = paths::instance_minecraft_dir(&st.master);
    let target_game = paths::instance_minecraft_dir(id);
    require_sync_master_binding(&source_game, &master_profile)?;

    let mut changes = Vec::new();
    // options.txt: подмешиваем выбранные ключи.
    if !st.keys.is_empty() {
        let master = read_options(&source_game).await?;
        if !master.is_empty() {
            let path = target_game.join("options.txt");
            if let Some(bytes) = read_optional(&path).await? {
                let text = std::str::from_utf8(&bytes).map_err(|e| crate::error::AppError::Msg(format!("Некорректная кодировка options.txt: {e}")))?;
                if let Some(data) = update_selected(text, &master, &st.keys) {
                    changes.push(Change { path, previous: Some(bytes), next: data.into_bytes() });
                }
            }
            // Нет options.txt у цели — игра ещё не запускалась: нечего
            // подмешивать, версии ключей неизвестны.
        }
    }

    // servers.dat: перенос списка серверов главного профиля (замена,
    // старый файл остаётся рядом как servers.dat.bak-sync).
    if st.servers_dat {
        let src = source_game.join("servers.dat");
        let dst = target_game.join("servers.dat");
        changes.extend(plan_servers(&src, &dst).await?);
    }
    let Ok(current_master) = crate::store::read_instance(&st.master).await else { return Ok(()); };
    if current_master.game_dir != master_profile.game_dir
        || current_master.game_dir_binding != master_profile.game_dir_binding
    {
        return crate::error::err("Папка главного профиля изменилась во время синхронизации. Повторите запуск.");
    }
    tokio::task::spawn_blocking(move || {
        require_sync_master_binding(&source_game, &master_profile)?;
        commit_changes(changes, |_| Ok(()))
    }).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn servers(names: &[&str]) -> Vec<u8> {
        use fastnbt::Value as N;
        use std::collections::HashMap;
        let entries = names.iter().map(|name| N::Compound(HashMap::from([
            ("name".into(), N::String((*name).into())),
            ("ip".into(), N::String("fixture.invalid".into())),
            ("example_mod:flag".into(), N::Long(42)),
        ]))).collect();
        fastnbt::to_bytes(&HashMap::from([("servers", N::List(entries))])).unwrap()
    }

    #[tokio::test]
    async fn repeated_server_list_sync_keeps_original_backup() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let (src, dst, backup) = (dir.join("master.dat"), dir.join("servers.dat"), dir.join("servers.dat.bak-sync"));
        let (original, first, empty) = (servers(&["original"]), servers(&["first"]), servers(&[]));
        std::fs::write(&dst, &original).unwrap();
        std::fs::write(&src, &first).unwrap();
        sync_server_list(&src, &dst).await.unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), first);
        sync_server_list(&src, &dst).await.unwrap();
        std::fs::write(&src, &empty).unwrap();
        sync_server_list(&src, &dst).await.unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), empty);
        assert_eq!(std::fs::read(&backup).unwrap(), original);
    }

    async fn register_fixture_master(id: &str) {
        let inst: crate::models::Instance = serde_json::from_value(serde_json::json!({
            "id": id, "name": "Fixture master", "mcVersion": "1.21.1", "loader": "vanilla",
            "biome": "plains", "ramMinMb": 512, "ramMaxMb": 2048, "javaMajor": 21,
            "jvmArgs": "", "width": 854, "height": 480, "fullscreen": false, "playtimeSec": 0,
            "playtimeDays": {}, "created": 1
        })).unwrap();
        crate::store::write_instance(&inst).await.unwrap();
    }

    #[tokio::test]
    async fn an_orphaned_master_copies_neither_options_nor_server_list() {
        let master = uuid::Uuid::new_v4().simple().to_string();
        let target = uuid::Uuid::new_v4().simple().to_string();
        let src = paths::instance_minecraft_dir(&master);
        let dst = paths::instance_minecraft_dir(&target);
        for dir in [&src, &dst] { std::fs::create_dir_all(dir).unwrap(); }
        let original = servers(&["target"]);
        let incoming = servers(&["orphan"]);
        std::fs::write(src.join("options.txt"), b"gamma:1.0\n").unwrap();
        std::fs::write(src.join("servers.dat"), &incoming).unwrap();
        std::fs::write(dst.join("options.txt"), b"gamma:0.2\n").unwrap();
        std::fs::write(dst.join("servers.dat"), &original).unwrap();
        let settings = SyncSettings { master: master.clone(), keys: vec!["gamma".into()], servers_dat: true };
        for broken in [false, true] {
            if broken { std::fs::write(paths::instance_json(&master), b"{damaged").unwrap(); }
            apply_before_launch(&target, &settings).await.unwrap();
            assert_eq!(std::fs::read(dst.join("options.txt")).unwrap(), b"gamma:0.2\n");
            assert_eq!(std::fs::read(dst.join("servers.dat")).unwrap(), original);
            assert!(!dst.join("servers.dat.bak-sync").exists());
        }
        register_fixture_master(&master).await;
        apply_before_launch(&target, &settings).await.unwrap();
        assert_eq!(std::fs::read(dst.join("options.txt")).unwrap(), b"gamma:1.0\n");
        assert_eq!(std::fs::read(dst.join("servers.dat")).unwrap(), incoming);
        assert_eq!(std::fs::read(dst.join("servers.dat.bak-sync")).unwrap(), original);
        for id in [&master, &target] { std::fs::remove_dir_all(paths::instance_dir(id)).unwrap(); }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unmounted_game_binding_is_not_a_valid_empty_worlds_servers_or_master_options_list() {
        use fastnbt::Value as N;
        use std::{collections::HashMap, io::Write};
        let profile_id = uuid::Uuid::new_v4().simple().to_string();
        let new_id = uuid::Uuid::new_v4().simple().to_string();
        register_fixture_master(&profile_id).await;
        register_fixture_master(&new_id).await;
        let temp = tempfile::tempdir().unwrap();
        let disk = temp.path().join("game on external drive");
        let save = disk.join("saves/world");
        std::fs::create_dir_all(&save).unwrap();
        let level = N::Compound(HashMap::from([("Data".into(), N::Compound(HashMap::from([
            ("LevelName".into(), N::String("Fixture world".into())),
        ])))]));
        let mut gz = flate2::write::GzEncoder::new(
            std::fs::File::create(save.join("level.dat")).unwrap(), flate2::Compression::default());
        gz.write_all(&fastnbt::to_bytes(&level).unwrap()).unwrap();
        gz.finish().unwrap();
        std::fs::write(disk.join("servers.dat"), servers(&["Fixture server"])).unwrap();
        std::fs::write(disk.join("options.txt"), b"gamma:1.0\n").unwrap();
        let mut profile = crate::store::read_instance(&profile_id).await.unwrap();
        profile.game_dir = Some(disk.to_string_lossy().into_owned());
        crate::store::write_instance(&profile).await.unwrap();
        let binding = paths::instance_minecraft_dir(&profile_id);
        std::os::unix::fs::symlink(&disk, &binding).unwrap();

        // An ordinary new profile may not yet have a minecraft directory.
        assert!(!paths::instance_minecraft_dir(&new_id).exists());
        assert!(crate::content::worlds(&new_id).await.unwrap().is_empty());
        assert!(crate::servers::list_servers(&new_id).await.unwrap().is_empty());
        assert!(master_keys(&new_id).await.unwrap().is_empty());
        let target = paths::instance_minecraft_dir(&new_id);
        std::fs::create_dir_all(&target).unwrap();
        let sync = SyncSettings { master: profile_id.clone(), keys: vec!["gamma".into()], servers_dat: true };
        std::fs::write(target.join("options.txt"), b"gamma:0.2\n").unwrap();
        let original = servers(&["Previous server"]);
        std::fs::write(target.join("servers.dat"), &original).unwrap();

        let detached = temp.path().join("temporarily detached");
        std::fs::rename(&disk, &detached).unwrap();
        for error in [
            crate::content::worlds(&profile_id).await.err().unwrap(),
            crate::servers::list_servers(&profile_id).await.err().unwrap(),
            master_keys(&profile_id).await.err().unwrap(),
            apply_before_launch(&new_id, &sync).await.unwrap_err(),
        ] {
            assert!(error.to_string().contains("Внешняя папка игры недоступна"));
        }
        assert_eq!(std::fs::read_link(&binding).unwrap(), disk);
        assert_eq!(std::fs::read(target.join("options.txt")).unwrap(), b"gamma:0.2\n");
        assert_eq!(std::fs::read(target.join("servers.dat")).unwrap(), original);
        assert!(!target.join("servers.dat.bak-sync").exists());

        std::fs::rename(&detached, &disk).unwrap();
        assert_eq!(crate::content::worlds(&profile_id).await.unwrap()[0].name, "Fixture world");
        assert_eq!(crate::servers::list_servers(&profile_id).await.unwrap()[0].name, "Fixture server");
        assert_eq!(master_keys(&profile_id).await.unwrap()["gamma"], "1.0");
        apply_before_launch(&new_id, &sync).await.unwrap();
        assert_eq!(std::fs::read(target.join("options.txt")).unwrap(), b"gamma:1.0\n");
        for id in [&profile_id, &new_id] { std::fs::remove_dir_all(paths::instance_dir(id)).unwrap(); }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sync_accepts_only_the_confirmed_external_master_at_the_same_path() {
        let master = uuid::Uuid::new_v4().simple().to_string();
        let target = uuid::Uuid::new_v4().simple().to_string();
        register_fixture_master(&master).await;

        let temporary = tempfile::tempdir().unwrap();
        let selected = temporary.path().join("selected drive slot");
        let retired = temporary.path().join("selected drive temporarily absent");
        let replacement = temporary.path().join("different drive removed");
        std::fs::create_dir(&selected).unwrap();
        let intended = servers(&["Intended master"]);
        std::fs::write(selected.join("servers.dat"), &intended).unwrap();
        std::fs::write(selected.join("options.txt"), b"gamma:0.9\n").unwrap();

        // Existing unmarked external bindings continue to work without
        // requiring the folder picker until a marker has been recorded.
        let mut profile = crate::store::read_instance(&master).await.unwrap();
        crate::gamedir::attach(&paths::instance_minecraft_dir(&master), &selected).await.unwrap();
        profile.game_dir = Some(selected.to_string_lossy().into_owned());
        crate::store::write_instance(&profile).await.unwrap();
        assert_eq!(master_keys(&master).await.unwrap()["gamma"], "0.9");
        crate::gamedir::switch(&mut profile, selected.to_str(), false).await.unwrap();
        assert!(profile.game_dir_binding.is_some());
        assert_eq!(master_keys(&master).await.unwrap()["gamma"], "0.9");

        let output = paths::instance_minecraft_dir(&target);
        std::fs::create_dir_all(&output).unwrap();
        let local = b"gamma:0.2\nunrelated:retained\n";
        let original = servers(&["Unchanged recipient"]);
        std::fs::write(output.join("options.txt"), local).unwrap();
        std::fs::write(output.join("servers.dat"), &original).unwrap();
        let settings = SyncSettings { master: master.clone(), keys: vec!["gamma".into()], servers_dat: true };

        std::fs::rename(&selected, &retired).unwrap();
        std::fs::create_dir(&selected).unwrap();
        std::fs::write(selected.join("servers.dat"), servers(&["Different installation"])).unwrap();
        std::fs::write(selected.join("options.txt"), b"gamma:0.4\n").unwrap();
        for other_marker in [None, Some("00000000000000000000000000000000")] {
            if let Some(marker) = other_marker {
                std::fs::write(selected.join(".arbuz-game-binding-v1"), marker).unwrap();
            }
            assert!(master_keys(&master).await.unwrap_err().to_string().contains("недоступна или изменилась"));
            assert!(apply_before_launch(&target, &settings).await.unwrap_err().to_string().contains("недоступна или изменилась"));
            assert_eq!(std::fs::read(output.join("options.txt")).unwrap(), local);
            assert_eq!(std::fs::read(output.join("servers.dat")).unwrap(), original);
            assert!(!output.join("servers.dat.bak-sync").exists());
        }

        std::fs::rename(&selected, &replacement).unwrap();
        std::fs::rename(&retired, &selected).unwrap();
        assert_eq!(master_keys(&master).await.unwrap()["gamma"], "0.9");
        apply_before_launch(&target, &settings).await.unwrap();
        assert_eq!(std::fs::read(output.join("options.txt")).unwrap(), b"gamma:0.9\nunrelated:retained\n");
        assert_eq!(std::fs::read(output.join("servers.dat")).unwrap(), intended);
        assert_eq!(std::fs::read(output.join("servers.dat.bak-sync")).unwrap(), original);
        for id in [&master, &target] { std::fs::remove_dir_all(paths::instance_dir(id)).unwrap(); }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sync_refuses_to_replace_a_link_and_leaves_other_requested_destinations_alone() {
        let master = uuid::Uuid::new_v4().simple().to_string();
        let target = uuid::Uuid::new_v4().simple().to_string();
        let source = paths::instance_minecraft_dir(&master);
        let recipient = paths::instance_minecraft_dir(&target);
        register_fixture_master(&master).await;
        for dir in [&source, &recipient] { std::fs::create_dir_all(dir).unwrap(); }
        let temp = tempfile::tempdir().unwrap();
        let input = servers(&["Master"]);
        let previous = servers(&["Original"]);
        std::fs::write(source.join("options.txt"), b"gamma:1.0\n").unwrap();
        std::fs::write(source.join("servers.dat"), &input).unwrap();
        let sync = SyncSettings { master: master.clone(), keys: vec!["gamma".into()], servers_dat: true };
        for linked_file in ["options.txt", "servers.dat"] {
            for (file, bytes) in [("options.txt", &b"gamma:0.2\n"[..]), ("servers.dat", &previous)] {
                let destination = recipient.join(file);
                if file == linked_file {
                    std::fs::write(temp.path().join(file), bytes).unwrap();
                    std::os::unix::fs::symlink(temp.path().join(file), destination).unwrap();
                } else {
                    std::fs::write(destination, bytes).unwrap();
                }
            }

            let error = apply_before_launch(&target, &sync).await.unwrap_err().to_string();
            assert!(error.contains("не заменяет ссылки") && error.contains(linked_file));
            assert_eq!(std::fs::read_link(recipient.join(linked_file)).unwrap(), temp.path().join(linked_file));
            assert_eq!(std::fs::read(recipient.join("options.txt")).unwrap(), b"gamma:0.2\n");
            assert_eq!(std::fs::read(recipient.join("servers.dat")).unwrap(), previous);
            assert!(!recipient.join("servers.dat.bak-sync").exists());
            for file in ["options.txt", "servers.dat"] { std::fs::remove_file(recipient.join(file)).unwrap(); }
        }
        assert_eq!(std::fs::read(temp.path().join("options.txt")).unwrap(), b"gamma:0.2\n");
        assert_eq!(std::fs::read(temp.path().join("servers.dat")).unwrap(), previous);
        std::fs::write(recipient.join("options.txt"), b"gamma:0.2\n").unwrap();
        std::fs::write(recipient.join("servers.dat"), &previous).unwrap();
        apply_before_launch(&target, &sync).await.unwrap();
        assert_eq!(std::fs::read(recipient.join("options.txt")).unwrap(), b"gamma:1.0\n");
        assert_eq!(std::fs::read(recipient.join("servers.dat")).unwrap(), input);
        assert_eq!(std::fs::read(recipient.join("servers.dat.bak-sync")).unwrap(), previous);
        for id in [&master, &target] { std::fs::remove_dir_all(paths::instance_dir(id)).unwrap(); }
    }

    #[tokio::test]
    async fn corrupt_master_servers_never_commits_selected_options() {
        let master = uuid::Uuid::new_v4().simple().to_string();
        let target = uuid::Uuid::new_v4().simple().to_string();
        let src = paths::instance_minecraft_dir(&master);
        let dst = paths::instance_minecraft_dir(&target);
        for dir in [&src, &dst] { std::fs::create_dir_all(dir).unwrap(); }
        register_fixture_master(&master).await;
        let options = b"gamma:0.2\nunrelated:retained\n";
        let original = servers(&["target"]);
        std::fs::write(src.join("options.txt"), b"gamma:1.0\n").unwrap();
        std::fs::write(src.join("servers.dat"), b"truncated server list").unwrap();
        std::fs::write(dst.join("options.txt"), options).unwrap();
        std::fs::write(dst.join("servers.dat"), &original).unwrap();
        let settings = SyncSettings { master: master.clone(), keys: vec!["gamma".into()], servers_dat: true };
        assert!(apply_before_launch(&target, &settings).await.is_err());
        assert_eq!(std::fs::read(dst.join("options.txt")).unwrap(), options);
        assert_eq!(std::fs::read(dst.join("servers.dat")).unwrap(), original);
        assert!(!dst.join("servers.dat.bak-sync").exists());
        let replacement = servers(&["master"]);
        std::fs::write(src.join("servers.dat"), &replacement).unwrap();
        apply_before_launch(&target, &settings).await.unwrap();
        assert_eq!(std::fs::read(dst.join("options.txt")).unwrap(), b"gamma:1.0\nunrelated:retained\n");
        assert_eq!(std::fs::read(dst.join("servers.dat")).unwrap(), replacement);
        assert_eq!(std::fs::read(dst.join("servers.dat.bak-sync")).unwrap(), original);
        for id in [&master, &target] { std::fs::remove_dir_all(paths::instance_dir(id)).unwrap(); }
    }

    #[test]
    fn sync_rollback_restores_first_file_if_second_write_fails_after_staging() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("options.txt");
        let second = dir.path().join("servers.dat");
        let before_list = servers(&["before"]);
        let after_list = servers(&["after"]);
        std::fs::write(&first, b"gamma:0.2").unwrap();
        std::fs::write(&second, &before_list).unwrap();
        let failure = commit_changes(vec![
            Change { path: first.clone(), previous: Some(b"gamma:0.2".to_vec()), next: b"gamma:1.0".to_vec() },
            Change { path: second.clone(), previous: Some(before_list.clone()), next: after_list },
        ], |index| {
            if index != 1 { return Ok(()); }
            assert_eq!(std::fs::read(&first).unwrap(), b"gamma:1.0");
            crate::error::err("injected replacement failure")
        });
        assert!(failure.unwrap_err().to_string().contains("injected replacement failure"));
        assert_eq!(std::fs::read(&first).unwrap(), b"gamma:0.2");
        assert_eq!(std::fs::read(&second).unwrap(), before_list);
        assert!(!second.with_file_name("servers.dat.bak-sync").exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn failed_first_replacement_retracts_only_its_backup_and_retry_keeps_latest_original() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("servers.dat");
        let backup = dir.path().join("servers.dat.bak-sync");
        let options = dir.path().join("options.txt");
        let a = servers(&["first server"]);
        let edited = servers(&["first server", "added after failure"]);
        let master = servers(&["master server"]);
        let changes = |previous: &[u8]| vec![
            Change { path: options.clone(), previous: Some(b"gamma:0.2".to_vec()), next: b"gamma:1.0".to_vec() },
            Change { path: dst.clone(), previous: Some(previous.to_vec()), next: master.clone() },
        ];
        let fail = |next: tempfile::NamedTempFile, path: &Path| {
            if path == dst {
                assert!(backup.exists());
                return Err(std::io::Error::other("simulated ordinary replacement error"));
            }
            next.persist(path).map(|_| ()).map_err(|e| e.error)
        };
        std::fs::write(&options, b"gamma:0.2").unwrap();
        std::fs::write(&dst, &a).unwrap();
        assert!(commit_changes_with(changes(&a), |_| Ok(()), fail).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), a);
        assert_eq!(std::fs::read(&options).unwrap(), b"gamma:0.2");
        assert!(!backup.exists());
        std::fs::write(&dst, &edited).unwrap();
        commit_changes(changes(&edited), |_| Ok(())).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), edited);
        assert_eq!(std::fs::read(&dst).unwrap(), master);
        assert_eq!(std::fs::read(&options).unwrap(), b"gamma:1.0");

        // A genuine first backup remains unchanged even if a later attempt fails.
        std::fs::write(&options, b"gamma:0.2").unwrap();
        assert!(commit_changes_with(changes(&master), |_| Ok(()), fail).is_err());
        assert_eq!(std::fs::read(&backup).unwrap(), edited);
    }

    #[tokio::test]
    async fn corrupt_master_never_modifies_target_or_snapshot() {
        use fastnbt::Value as N;
        use std::collections::HashMap;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let (src, dst, backup) = (dir.join("master.dat"), dir.join("servers.dat"), dir.join("servers.dat.bak-sync"));
        let latest = servers(&["new user entry"]);
        let original = servers(&["old snapshot"]);
        let mut truncated = latest.clone(); truncated.pop();
        let mut trailing = latest.clone(); trailing.push(0);
        let invalid = [
            vec![], truncated, trailing,
            fastnbt::to_bytes(&HashMap::from([("other", N::List(vec![]))])).unwrap(),
            fastnbt::to_bytes(&HashMap::from([("servers", N::String("not a list".into()))])).unwrap(),
            fastnbt::to_bytes(&HashMap::from([("servers", N::List(vec![N::String("not a compound".into())]))])).unwrap(),
            fastnbt::to_bytes(&HashMap::from([("servers", N::List(vec![
                N::List(vec![N::String("tuple".into()), N::String("example.invalid".into())]),
            ]))])).unwrap(),
        ];
        for damaged in invalid {
            std::fs::write(&src, damaged).unwrap();
            assert!(sync_server_list(&src, &dst).await.is_err());
            assert!(!dst.exists() && !backup.exists());
            std::fs::write(&dst, &latest).unwrap();
            assert!(sync_server_list(&src, &dst).await.is_err());
            assert!(!backup.exists());
            std::fs::write(&backup, &original).unwrap();
            assert!(sync_server_list(&src, &dst).await.is_err());
            assert_eq!(std::fs::read(&dst).unwrap(), latest);
            assert_eq!(std::fs::read(&backup).unwrap(), original);
            std::fs::remove_file(&dst).unwrap(); std::fs::remove_file(&backup).unwrap();
        }
    }

    #[tokio::test]
    async fn corrupt_or_unavailable_backup_leaves_destination_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let (src, dst, backup) = (dir.join("master.dat"), dir.join("servers.dat"), dir.join("servers.dat.bak-sync"));
        let latest = servers(&["changed since first backup"]);
        std::fs::write(&dst, &latest).unwrap();
        std::fs::write(&src, servers(&["master"])).unwrap();
        for incomplete in [&[][..], &latest[..latest.len()/2]] {
            std::fs::write(&backup, incomplete).unwrap();
            assert!(sync_server_list(&src, &dst).await.is_err());
            assert_eq!(std::fs::read(&dst).unwrap(), latest);
            assert_eq!(std::fs::read(&backup).unwrap(), incomplete);
        }
        std::fs::remove_file(&backup).unwrap(); std::fs::create_dir(&backup).unwrap();
        assert!(sync_server_list(&src, &dst).await.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), latest);
    }

    #[test]
    fn concurrent_backup_publications_never_clobber_the_winner() {
        use std::sync::Barrier;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("servers.dat.bak-sync");
        let choices = (0..8).map(|i| servers(&[&format!("first {i}")])).collect::<Vec<_>>();
        let ready = Barrier::new(choices.len());
        std::thread::scope(|s| {
            for data in &choices {
                s.spawn(|| { let tmp = stage(&path, data).unwrap(); ready.wait(); OwnedBackup::publish(&path, tmp).unwrap(); });
            }
        });
        let winner = std::fs::read(&path).unwrap();
        assert!(choices.contains(&winner));
        assert!(OwnedBackup::publish(&path, stage(&path, &servers(&["later"])).unwrap()).unwrap().is_none());
        assert_eq!(std::fs::read(&path).unwrap(), winner);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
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
    fn only_last_selected_value_changes_and_identical_values_are_noop() {
        let input = "# file\r\nfov:65\r\n\r\ngamma:1\r\nfov : 70 \r\ncustom:unchanged:tail";
        let selected = vec!["gamma".into(), "fov".into(), "missing".into()];
        let master = opts(&[("fov","90"),("gamma","1"),("missing","x")]);
        let out = update_selected(input,&master,&selected).unwrap();
        assert_eq!(out, input.replace(" 70 ", " 90 "));
        assert_eq!(update_selected(&out,&master,&selected), None);
    }
}
