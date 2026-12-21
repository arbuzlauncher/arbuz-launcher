use crate::models::Config;
use crate::paths;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;
use tokio::sync::{oneshot, Mutex};

/// Ручной прокси из настроек: URL с логином и паролем либо `None`.
/// Живёт отдельно от `AppState`, чтобы его видели все HTTP-клиенты лаунчера
/// и чтобы смена настроек применялась без перезапуска.
static MANUAL_PROXY: Lazy<RwLock<Option<String>>> = Lazy::new(|| RwLock::new(None));

pub struct AppState {
    pub http: reqwest::Client,
    pub config: Mutex<Config>,
    /// instance id -> сигнал kill (None после запроса остановки, пока идёт очистка)
    pub running: Mutex<HashMap<String, Option<oneshot::Sender<()>>>>,
    /// Checked and set under the running-map lock; once the update helper
    /// starts, no subsequent game launch may register before process exit.
    pub(crate) update_gate: crate::update_gate::UpdateGate,
    // Serialize launch registration, deletion and directory changes per profile.
    profile_operations: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    /// instance id -> PID процесса игры (для монитора RAM/CPU).
    pub game_pids: Mutex<HashMap<String, u32>>,
    /// Живой монитор: один sysinfo::System на процесс, чтобы cpu_usage
    /// считался между опросами, а не с нуля.
    pub monitor: std::sync::Mutex<sysinfo::System>,
    pub(crate) ms_login: Mutex<crate::accounts::microsoft::MsLoginState>,
    /// Включён ли «Ускоритель лаунчера» (локальный прокси с фрагментацией).
    pub launcher_accel: Arc<AtomicBool>,
}

impl AppState {
    pub fn new() -> Self {
        // Общий таймаут запроса здесь недопустим: client.jar весит ~40 МБ и
        // на медленном канале качается дольше 30 секунд. Ограничиваем только
        // установку соединения и паузу между чтениями тела ответа.
        let cfg = load_config();
        let accel = crate::accelerator::start(cfg.launcher_accel);
        let launcher_accel = accel.enabled.clone();
        set_manual_proxy(&cfg);

        let mut builder = reqwest::Client::builder()
            .user_agent("ArbuzLauncher/1.0")
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(16)
            .redirect(crate::http::redirect_policy(false));

        // Один прокси-слой на все запросы: сначала ручной прокси из настроек,
        // иначе — локальный ускоритель (если он включён).
        let accel_url = if accel.port != 0 {
            // Логин и пароль ускорителя — прямо в URL: так reqwest сам
            // подставит заголовок Proxy-Authorization.
            Some(format!(
                "http://arbuz:{}@127.0.0.1:{}",
                accel.token, accel.port
            ))
        } else {
            None
        };
        let enabled = accel.enabled.clone();
        let proxy = reqwest::Proxy::custom(move |target| {
            if let Some(url) = manual_proxy_for(target) {
                return Some(url);
            }
            let accel_url = accel_url.as_ref()?;
            if !enabled.load(Ordering::Relaxed) {
                return None;
            }
            let scheme = target.scheme();
            let port = target.port_or_known_default();
            let host = target.host_str().unwrap_or("");
            let proxied = !is_local_host(host)
                && ((scheme == "https" && port == Some(443))
                    || (scheme == "http" && port == Some(80)));
            if proxied {
                Some(accel_url.clone())
            } else {
                None
            }
        });
        builder = builder.proxy(proxy);

        let http = builder.build().unwrap_or_else(|_| reqwest::Client::new());

        Self {
            http,
            config: Mutex::new(cfg),
            running: Mutex::new(HashMap::new()),
            update_gate: Default::default(),
            profile_operations: Mutex::new(HashMap::new()),
            game_pids: Mutex::new(HashMap::new()),
            monitor: std::sync::Mutex::new(sysinfo::System::new()),
            ms_login: Mutex::new(Default::default()),
            launcher_accel,
        }
    }

    pub async fn lock_profile_operation(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.profile_operations.lock().await;
            locks.retain(|_, weak| weak.strong_count() > 0);
            if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(Mutex::new(()));
                locks.insert(id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

/// Локальные адреса не гоняем через ускоритель: там DPI не мешает, а
/// UPnP/SSDP и свои сервисы должны работать напрямую.
pub(crate) fn is_local_host(host: &str) -> bool {
    let h = host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    let h = h.trim_end_matches('.');
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => local_v4(ip),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local()
                || ip.is_unicast_link_local() || ip.is_multicast()
                || ip.to_ipv4_mapped().is_some_and(local_v4)
        }
        Err(_) => false,
    }
}

fn local_v4(ip: std::net::Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
        || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast()
}

/// URL ручного прокси из настроек: HTTP, SOCKS5 или SOCKS5 с удалённым DNS.
fn manual_proxy_url(cfg: &Config) -> Option<String> {
    if !cfg.proxy_enabled {
        return None;
    }
    let host = cfg.proxy_host.trim();
    if host.is_empty() {
        return None;
    }
    let scheme = match cfg.proxy_kind.as_str() {
        "socks5" => "socks5",
        "socks5h" => "socks5h",
        _ => "http",
    };
    // IPv6 в URL должен быть в квадратных скобках.
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let auth = if cfg.proxy_user.trim().is_empty() {
        String::new()
    } else {
        format!(
            "{}:{}@",
            urlencoding::encode(cfg.proxy_user.trim()),
            urlencoding::encode(&cfg.proxy_pass)
        )
    };
    Some(format!("{scheme}://{auth}{host}:{}", cfg.proxy_port))
}

/// Запоминает ручной прокси для всех HTTP-клиентов лаунчера.
/// Вызывается при старте и при каждом сохранении настроек.
pub fn set_manual_proxy(cfg: &Config) {
    let url = manual_proxy_url(cfg);
    if let Ok(mut guard) = MANUAL_PROXY.write() {
        *guard = url;
    }
}

/// URL ручного прокси для конкретного запроса. Локальные адреса и не-HTTP
/// схемы идут напрямую: через прокси им делать нечего.
pub fn manual_proxy_for(target: &reqwest::Url) -> Option<String> {
    let guard = MANUAL_PROXY.read().ok()?;
    proxy_for_target(target, guard.as_deref()).map(str::to_owned)
}

// Решение не зависит от глобального состояния и тестируется без гонок.
fn proxy_for_target<'a>(target: &reqwest::Url, proxy: Option<&'a str>) -> Option<&'a str> {
    if !matches!(target.scheme(), "http" | "https")
        || is_local_host(target.host_str().unwrap_or(""))
    {
        return None;
    }
    proxy
}

/// Синхронная загрузка config.json (вызывается до старта рантайма).
fn load_config() -> Config {
    if let Err(e) = migrate_legacy_dir() { eprintln!("Не удалось перенести данные лаунчера: {e}"); }
    // Нет config.json — это первый запуск, показываем визард знакомства.
    // У существующего файла поля `onboarded` может не быть: тогда значение
    // берётся из Config::default() (true), чтобы визард не всплывал заново.
    let fresh = paths::first_run();
    let mut cfg: Config = std::fs::read_to_string(paths::config_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if fresh {
        cfg.onboarded = false;
    }
    cfg.sanitize();
    // ИИ-клиент читает провайдера и ключ из глобальных настроек, чтобы не
    // протаскивать AppState через все вызовы.
    crate::ai::set_settings(&cfg);
    cfg
}

/// Один раз переносим данные из старых мест (`%APPDATA%\Quarry` после
/// переименования лаунчера и `%APPDATA%\Arbuz Launcher` — до того, как данные
/// переехали в свою папку рядом с лаунчером), чтобы не потерять профили,
/// аккаунты и настройки.
pub(crate) fn migrate_legacy_dir() -> std::io::Result<()> {
    let Some(base) = dirs::data_dir() else { return Ok(()) };
    // An override or explicit Windows relocation already chose its data set.
    if paths::has_selected_data_root()
        || std::env::var_os("ARBUZ_DATA_DIR").filter(|p| !p.is_empty()).is_some()
    {
        return Ok(());
    }
    migrate_candidates(&[base.join("Quarry"), base.join("Arbuz Launcher")], &paths::root())
}

// An install folder, an empty instances placeholder or an empty/stale
// predecessor is not by itself evidence that this is a player data source.
fn legacy_data(path: &std::path::Path) -> bool {
    ["config.json", "accounts.json"].iter().any(|name| path.join(name).is_file())
        || std::fs::read_dir(path.join("instances")).is_ok_and(|mut children| children.next().is_some())
}

const PENDING_SOURCE_HEADER: &[u8] = b"arbuz-legacy-source-v2\n";

fn pending_source(source: &std::path::Path) -> Vec<u8> {
    let mut record = PENDING_SOURCE_HEADER.to_vec();
    // Compare with known local candidates, never construct a path from the
    // file. Preserve filesystem-native path units (including non-UTF-8 Unix).
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        record.extend_from_slice(source.as_os_str().as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        record.extend(source.as_os_str().encode_wide().flat_map(u16::to_le_bytes));
    }
    record
}

fn migrate_candidates(sources: &[std::path::PathBuf], new: &std::path::Path) -> std::io::Result<()> {
    let marker = new.join(".arbuz-legacy-imported");
    let pending_path = new.join(".arbuz-legacy-pending");
    let old_marker = match std::fs::read(&marker) {
        Ok(v) if v == b"1" => true,
        Ok(_) => return Ok(()), // completed v2, or an unfamiliar marker
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    let pending = match std::fs::read(&pending_path) {
        Ok(v) => Some(v),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(record) = pending {
        let source = sources.iter().find(|source| pending_source(source) == record);
        let Some(old) = source else {
            // The old one-byte marker cannot establish which directory was
            // chosen. Never guess based on whichever directory exists today.
            return Err(std::io::Error::other(format!(
                "Не удалось определить прежний источник миграции. Сохраните резервную копию данных и переместите файл {} вручную, только убедившись, какая папка должна импортироваться.",
                pending_path.display(),
            )));
        };
        if old == new || !legacy_data(old) {
            return Err(std::io::Error::other(format!(
                "Прежняя папка миграции недоступна: {}. Верните её на место и повторите.",
                old.display(),
            )));
        }
        copy_legacy(old, new, true)?;
        let _ = std::fs::remove_file(pending_path);
        return Ok(());
    }
    let has_destination = ["config.json", "accounts.json", "instances"].iter()
        .any(|name| new.join(name).symlink_metadata().is_ok());
    if !old_marker && has_destination { return Ok(()); }
    let mut skipped_empty = false;
    for old in sources {
        if old == new || !old.is_dir() { continue; }
        if !legacy_data(old) { skipped_empty = true; continue; }
        // v1 did not record its source. Recover missing data only when the
        // earlier source was empty or the target untouched.
        if old_marker && has_destination && !skipped_empty { return Ok(()); }
        write_migration_marker(new, &pending_path, &pending_source(old))?;
        copy_legacy(old, new, old_marker)?;
        let _ = std::fs::remove_file(pending_path);
        return Ok(());
    }
    Ok(())
}

fn write_migration_marker(new: &std::path::Path, path: &std::path::Path, value: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(new)?;
    let mut file = tempfile::NamedTempFile::new_in(new)?;
    std::io::Write::write_all(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn copy_legacy(old: &std::path::Path, new: &std::path::Path, recovery: bool) -> std::io::Result<()> {
    let marker = new.join(".arbuz-legacy-imported");
    std::fs::create_dir_all(new)?;
    let source=std::fs::canonicalize(old)?;
    let destination=std::fs::canonicalize(new)?;
    if source.starts_with(&destination) || destination.starts_with(&source) {
        return Err(std::io::Error::other("Папки миграции пересекаются"));
    }
    let stage = paths::TempDir::new_in(new, "legacy")?;
    let staged=stage.path().join("data");
    copy_dir(&source, &staged, &source, &destination)?;
    let mut published=Vec::new();
    let result=(||->std::io::Result<()>{
        for entry in std::fs::read_dir(&staged)? {
            let entry=entry?;
            let name = entry.file_name();
            if matches!(name.to_str(), Some(".arbuz-legacy-imported" | ".arbuz-legacy-pending")) { continue; }
            let dest=new.join(&name);
            if let Ok(metadata) = dest.symlink_metadata() {
                if !recovery { return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists,format!("Существует: {}",dest.display()))); }
                // Only real, disjoint instance directories can be added.
                // Do not blend two versions of an existing profile or follow
                // a junction into an external game folder.
                #[cfg(windows)]
                let reparse = std::os::windows::fs::MetadataExt::file_attributes(&metadata) & 0x400 != 0;
                #[cfg(not(windows))]
                let reparse = false;
                if name == "instances" && metadata.is_dir() && !reparse && entry.file_type()?.is_dir() {
                    for child in std::fs::read_dir(entry.path())? {
                        let child=child?; let target=dest.join(child.file_name());
                        if !child.file_type()?.is_dir() || target.symlink_metadata().is_ok() { continue; }
                        std::fs::rename(child.path(), &target)?;
                        published.push((target, child.path()));
                    }
                }
                continue;
            }
            std::fs::rename(entry.path(),&dest)?;
            published.push((dest,entry.path()));
        }
        write_migration_marker(new, &marker, b"2")
    })();
    if result.is_err() {for (dest,stage) in published.into_iter().rev(){let _=std::fs::rename(dest,stage);}}
    result
}

fn copy_dir(
    from: &std::path::Path,
    to: &std::path::Path,
    source: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let target = to.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&path)?;
        #[cfg(windows)]
        let reparse = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0;
        #[cfg(not(windows))]
        let reparse = false;
        if reparse || meta.file_type().is_symlink() {
            let profile = from.strip_prefix(source).ok()
                .and_then(|path| path.parent().zip(path.file_name()));
            if entry.file_name() == "minecraft"
                && profile.is_some_and(|(parent, id)| parent == std::path::Path::new("instances")
                    && id.to_str().is_some_and(|id| paths::validate_instance_id(id).is_ok()))
            {
                let profile_json = from.join("instance.json");
                let info = std::fs::symlink_metadata(&profile_json)?;
                #[cfg(windows)]
                let safe = std::os::windows::fs::MetadataExt::file_attributes(&info) & 0x400 == 0;
                #[cfg(not(windows))]
                let safe = true;
                if safe && info.is_file() {
                    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(profile_json)?)?;
                    if let Some(configured) = json.get("gameDir").and_then(serde_json::Value::as_str) {
                        crate::gamedir::clone_legacy_binding(&path, &target, std::path::Path::new(configured), [source, destination])?;
                        continue;
                    }
                }
            }
            return Err(std::io::Error::new(std::io::ErrorKind::Unsupported,
                format!("Ссылка в старой папке данных: перенесите её вручную ({})", path.display())));
        } else if meta.is_dir() {
            copy_dir(&path, &target, source, destination)?;
        } else if meta.is_file() {
            std::fs::copy(&path, target)?;
        } else {
            return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Неподдерживаемый тип файла в старой папке данных"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_local_host, manual_proxy_url};
    use crate::models::Config;

    #[test]
    fn legacy_migration_handles_precreated_install_directory_and_existing_profiles() {
        let tmp=crate::paths::TempDir::new_in(&std::env::temp_dir(),"legacy-probe").unwrap();
        let old=tmp.path().join("old"); let new=tmp.path().join("install");
        std::fs::create_dir_all(old.join("instances/a/saves")).unwrap(); std::fs::create_dir(&new).unwrap();
        std::fs::write(old.join("instances/a/saves/world"),"world").unwrap();
        std::fs::write(new.join("launcher.exe"),"untouched").unwrap();
        super::migrate_candidates(std::slice::from_ref(&old),&new).unwrap();
        assert_eq!(std::fs::read_to_string(new.join("instances/a/saves/world")).unwrap(),"world");
        std::fs::write(new.join("instances/a/saves/world"),"updated").unwrap();
        super::migrate_candidates(std::slice::from_ref(&old),&new).unwrap();
        assert_eq!(std::fs::read_to_string(new.join("instances/a/saves/world")).unwrap(),"updated");
        assert_eq!(std::fs::read_to_string(old.join("instances/a/saves/world")).unwrap(),"world");
        assert_eq!(std::fs::read_to_string(new.join("launcher.exe")).unwrap(),"untouched");
    }
    #[test]
    fn only_a_populated_source_finishes_migration_and_v1_repairs_do_not_replace_local_edits() {
        let t = tempfile::tempdir().unwrap();
        let olds = [t.path().join("Quarry"), t.path().join("Arbuz Launcher")];
        let dest = t.path().join("new");
        std::fs::create_dir_all(olds[0].join("instances")).unwrap();
        super::migrate_candidates(&olds, &dest).unwrap();
        assert!(!dest.join(".arbuz-legacy-imported").exists());
        std::fs::create_dir_all(olds[1].join("instances/p/saves")).unwrap();
        std::fs::write(olds[1].join("instances/p/saves/local.txt"), b"world").unwrap();
        std::fs::write(olds[1].join("config.json"), b"old prefs").unwrap();
        super::migrate_candidates(&olds, &dest).unwrap();
        assert_eq!(std::fs::read(dest.join("instances/p/saves/local.txt")).unwrap(), b"world");
        assert_eq!(std::fs::read(dest.join(".arbuz-legacy-imported")).unwrap(), b"2");
        let repair = t.path().join("after-empty-migration");
        std::fs::create_dir_all(repair.join("instances/own")).unwrap();
        std::fs::write(repair.join(".arbuz-legacy-imported"), b"1").unwrap();
        std::fs::write(repair.join("config.json"), b"current prefs").unwrap();
        super::migrate_candidates(&olds, &repair).unwrap();
        assert_eq!(std::fs::read(repair.join("instances/p/saves/local.txt")).unwrap(), b"world");
        assert!(repair.join("instances/own").is_dir());
        assert_eq!(std::fs::read(repair.join("config.json")).unwrap(), b"current prefs");
        std::fs::remove_dir_all(repair.join("instances/p")).unwrap();
        super::migrate_candidates(&olds, &repair).unwrap();
        assert!(!repair.join("instances/p").exists());
    }
    #[tokio::test]
    async fn legacy_migration_keeps_external_bindings_without_copying_their_targets() {
        let t = tempfile::tempdir().unwrap();
        let old = t.path().join("old");
        let dest = t.path().join("new");
        let external = t.path().join("external");
        let id = "0123456789abcdef0123456789abcdef";
        let linked = old.join("instances").join(id);
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        std::fs::create_dir_all(old.join("instances/local/saves")).unwrap();
        std::fs::write(old.join("instances/local/saves/world"), b"local").unwrap();
        std::fs::write(external.join("world"), b"external").unwrap();
        std::fs::write(linked.join("instance.json"), serde_json::to_vec(
            &serde_json::json!({"gameDir": external})
        ).unwrap()).unwrap();
        crate::gamedir::attach(&linked.join("minecraft"), &external).await.unwrap();
        super::migrate_candidates(&[old.clone()], &dest).unwrap();
        let moved = dest.join("instances").join(id).join("minecraft");
        assert_eq!(std::fs::canonicalize(&moved).unwrap(), std::fs::canonicalize(&external).unwrap());
        assert_eq!(std::fs::read(dest.join("instances/local/saves/world")).unwrap(), b"local");
        crate::gamedir::unlink(&moved).await.unwrap();
        assert_eq!(std::fs::read(external.join("world")).unwrap(), b"external");
        assert_eq!(std::fs::read(linked.join("minecraft/world")).unwrap(), b"external");
        assert!(!dest.join(".arbuz-legacy-pending").exists());
    }

    #[cfg(unix)]
    #[test]
    fn legacy_copy_failure_is_remembered_after_a_new_config_appears() {
        let t = tempfile::tempdir().unwrap();
        let old = t.path().join("old");
        let dest = t.path().join("new");
        std::fs::create_dir_all(old.join("instances/one")).unwrap();
        std::fs::write(old.join("instances/one/instance.json"), b"{}").unwrap();
        std::fs::write(old.join("config.json"), b"legacy").unwrap();
        std::os::unix::fs::symlink(t.path().join("unknown"), old.join("unknown")).unwrap();
        assert!(super::migrate_candidates(&[old.clone()], &dest).is_err());
        assert!(dest.join(".arbuz-legacy-pending").is_file());
        assert!(!dest.join("instances").exists());
        std::fs::write(dest.join("config.json"), b"new settings").unwrap();
        std::fs::remove_file(old.join("unknown")).unwrap();
        super::migrate_candidates(&[old], &dest).unwrap();
        assert_eq!(std::fs::read(dest.join("config.json")).unwrap(), b"new settings");
        assert!(dest.join("instances/one/instance.json").is_file());
        assert!(!dest.join(".arbuz-legacy-pending").exists());
    }
    #[cfg(unix)]
    #[test]
    fn interrupted_legacy_migration_stays_bound_to_the_first_source() {
        use std::{fs, os::unix::fs::symlink};
        let tmp = tempfile::tempdir().unwrap();
        let olds = [tmp.path().join("Quarry"), tmp.path().join("Arbuz Launcher")];
        let dest = tmp.path().join("current");
        let held = tmp.path().join("repairing");
        for (root, id) in olds.iter().zip(["first", "second"]) {
            let profile = root.join("instances").join(id);
            fs::create_dir_all(&profile).unwrap();
            fs::write(profile.join("instance.json"), id).unwrap();
        }
        symlink("unrelated", olds[0].join("unsupported")).unwrap();
        assert!(super::migrate_candidates(&olds, &dest).is_err());
        let marker = dest.join(".arbuz-legacy-pending");
        let expected = fs::read(&marker).unwrap();
        assert_eq!(expected, super::pending_source(&olds[0]));
        fs::rename(&olds[0], &held).unwrap();
        let error = super::migrate_candidates(&olds, &dest).unwrap_err();
        assert!(error.to_string().contains(&*olds[0].to_string_lossy()));
        assert_eq!(fs::read(&marker).unwrap(), expected);
        assert!(!dest.join(".arbuz-legacy-imported").exists());
        assert!(!dest.join("instances").exists());
        fs::rename(&held, &olds[0]).unwrap();
        fs::remove_file(olds[0].join("unsupported")).unwrap();
        super::migrate_candidates(&olds, &dest).unwrap();
        assert_eq!(fs::read(dest.join("instances/first/instance.json")).unwrap(), b"first");
        assert!(!dest.join("instances/second").exists());
        assert!(!marker.exists());
        let older = tmp.path().join("older retry");
        fs::create_dir(&older).unwrap();
        fs::write(older.join(".arbuz-legacy-pending"), b"1").unwrap();
        assert!(super::migrate_candidates(&olds, &older).is_err());
        assert!(!older.join("instances").exists());
        assert!(!older.join(".arbuz-legacy-imported").exists());
    }

    #[test]
    fn manual_proxy_url_builds_http_and_socks() {
        let mut cfg = Config::default();
        assert_eq!(manual_proxy_url(&cfg), None, "по умолчанию прокси выключен");

        cfg.proxy_enabled = true;
        cfg.proxy_host = " 127.0.0.1 ".into();
        cfg.proxy_port = 8080;
        cfg.proxy_user = "user".into();
        cfg.proxy_pass = "p@ss word".into();
        assert_eq!(
            manual_proxy_url(&cfg).as_deref(),
            Some("http://user:p%40ss%20word@127.0.0.1:8080")
        );

        cfg.proxy_user.clear();
        cfg.proxy_pass.clear();
        cfg.proxy_kind = "socks5h".into();
        cfg.proxy_host = "::1".into();
        cfg.proxy_port = 1080;
        assert_eq!(
            manual_proxy_url(&cfg).as_deref(),
            Some("socks5h://[::1]:1080")
        );

        cfg.proxy_host = "   ".into();
        assert_eq!(
            manual_proxy_url(&cfg),
            None,
            "пустой хост — прокси не нужен"
        );
    }

    #[test]
    fn local_hosts_bypass_proxy() {
        assert!(is_local_host("localhost"));
        assert!(is_local_host("127.0.0.1"));
        assert!(is_local_host("[::1]"));
        assert!(is_local_host("192.168.0.1"));
        assert!(is_local_host("10.1.2.3"));
        assert!(is_local_host("LOCALHOST."));
        assert!(is_local_host("sub.localhost"));
        assert!(is_local_host("[::ffff:127.0.0.1]"));
        assert!(is_local_host("fd00::1"));
        assert!(is_local_host("fe80::1"));
        assert!(!is_local_host("api.modrinth.com"));
    }

    #[test]
    fn manual_proxy_applies_only_to_remote_http() {
        let mut cfg = Config::default();
        cfg.proxy_enabled = true;
        cfg.proxy_host = "127.0.0.1".into();
        cfg.proxy_port = 9999;
        let proxy = manual_proxy_url(&cfg);

        let remote = reqwest::Url::parse("https://api.modrinth.com/v2/search").unwrap();
        assert_eq!(
            super::proxy_for_target(&remote, proxy.as_deref()),
            Some("http://127.0.0.1:9999")
        );
        let local = reqwest::Url::parse("http://localhost:8080/x").unwrap();
        assert_eq!(super::proxy_for_target(&local, proxy.as_deref()), None);
        let local_https = reqwest::Url::parse("https://[fd00::1]/x").unwrap();
        assert_eq!(super::proxy_for_target(&local_https, proxy.as_deref()), None);
        assert_eq!(super::proxy_for_target(&remote, None), None);
    }

    /// Живая проверка: ручной прокси с логином и паролем действительно
    /// используется клиентом. В роли прокси — локальный ускоритель.
    #[tokio::test]
    #[ignore = "network"]
    async fn live_manual_proxy_routes_requests() {
        let accel = crate::accelerator::start(true);
        if accel.port == 0 {
            return;
        }
        let mut cfg = Config::default();
        cfg.proxy_enabled = true;
        cfg.proxy_host = "127.0.0.1".into();
        cfg.proxy_port = accel.port as u32;
        cfg.proxy_user = "arbuz".into();
        cfg.proxy_pass = accel.token.clone();
        super::set_manual_proxy(&cfg);

        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::custom(super::manual_proxy_for))
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        let res = client
            .get("https://api.modrinth.com/v2/search?query=sodium&limit=1")
            .header("User-Agent", "ArbuzLauncher/1.0")
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(res.status().is_success(), "status {}", res.status());

        super::set_manual_proxy(&Config::default());
    }
}
