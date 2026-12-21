use crate::error::{err, Res};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Имя папки данных — она лежит рядом с лаунчером или в профиле пользователя.
const FOLDER: &str = "arbuz-launcher";

/// Корень данных лаунчера.
///
/// Лаунчер портативный: настройки, аккаунты, профили, runtimes и instances
/// лежат в папке `arbuz-launcher` рядом с исполняемым файлом, а не в AppData.
///
/// Писать рядом с собой можно не всегда. Если не выходит (например, лаунчер
/// стоит в `Program Files`) или сам exe распакован в AppData — так делает
/// установщик, ставя лаунчер в `%LOCALAPPDATA%\Programs`, — берём
/// `%USERPROFILE%\arbuz-launcher`. AppData мы не трогаем в любом случае.
/// Свой путь можно задать переменной окружения `ARBUZ_DATA_DIR`.
/// Относительный путь отсчитывается от рабочего каталога лаунчера, не игры.
pub fn root() -> PathBuf {
    ROOT.get_or_init(resolve).path.clone()
}

struct DataRoot {
    path: PathBuf,
    reused: bool,
}

impl DataRoot {
    fn ordinary(path: PathBuf) -> Self { Self { path, reused: false } }

    fn require_existing_data(&self) -> Res<()> {
        if self.reused && !existing_data_dir(&self.path) {
            return err(format!(
                "Недоступна выбранная папка данных Arbuz: {}. Подключите накопитель или верните папку на место и нажмите «Повторить». Чтобы выбрать другую папку, запустите установщик заново.",
                self.path.display(),
            ));
        }
        Ok(())
    }

    fn prepare(&self) -> Res<()> {
        self.require_existing_data()?;
        // Never create a replacement for an explicitly selected previous root.
        if !self.reused { std::fs::create_dir_all(&self.path)?; }
        Ok(())
    }
}

static ROOT: OnceLock<DataRoot> = OnceLock::new();

pub(crate) fn has_selected_data_root() -> bool { ROOT.get_or_init(resolve).reused }
pub(crate) fn require_available_data_root() -> Res<()> { ROOT.get_or_init(resolve).require_existing_data() }
pub(crate) fn prepare_data_root() -> Res<()> { ROOT.get_or_init(resolve).prepare() }

fn existing_data_dir(path: &Path) -> bool {
    path.is_dir()
        && (path.join("config.json").is_file()
            || path.join("accounts.json").is_file()
            || std::fs::read_dir(path.join("instances")).is_ok_and(|mut children| children.next().is_some()))
}

fn anchor_data_root(path: PathBuf) -> PathBuf {
    // Don't canonicalize: the selected directory may need to be created, or
    // be an intentional symlink. Every argument given to Java uses this root
    // even though Java itself starts with a different working directory.
    std::path::absolute(&path).unwrap_or(path)
}

fn resolve() -> DataRoot {
    if let Some(dir) = std::env::var_os("ARBUZ_DATA_DIR") {
        if !dir.is_empty() {
            return DataRoot::ordinary(anchor_data_root(PathBuf::from(dir)));
        }
    }
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        if let Some(chosen) = exe.parent().and_then(|dir| selected_windows_data(windows_program_root(dir))) {
            return DataRoot { path: chosen, reused: true };
        }
    }
    if let Some(dir) = beside_exe() {
        if !in_appdata(&dir) && !in_program_files(&dir) && writable(&dir) {
            return DataRoot::ordinary(dir);
        }
    }
    DataRoot::ordinary(dirs::home_dir()
        .map(|home| home.join(FOLDER))
        .unwrap_or_else(|| anchor_data_root(PathBuf::from(FOLDER))))
}

// Program slots are installer-owned; game data, registration and updates
// always belong to the same parent as the historic desktop shortcut.
#[cfg(any(windows, test))]
pub(crate) fn windows_program_root(dir: &Path) -> &Path {
    let owned = matches!(dir.file_name().and_then(|n| n.to_str()), Some("arbuz-slot-a" | "arbuz-slot-b"))
        && std::fs::read(dir.join(".arbuz-managed-slot-v1")).ok().as_deref() == Some(b"ArbuzLauncher/slot/1");
    if owned { dir.parent().unwrap_or(dir) } else { dir }
}

/// `arbuz-launcher` рядом с exe. На Linux и macOS папка приложения бывает
/// только для чтения (или живёт до закрытия образа), поэтому — лишь Windows.
fn beside_exe() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    #[cfg(windows)]
    let dir = windows_program_root(&dir).to_path_buf();
    if !allows_adjacent_data(&dir) {
        return None;
    }
    // Лаунчер и так лежит в папке со своим именем — так ставит установщик,
    // `%USERPROFILE%\arbuz-launcher\arbuz-launcher.exe`. Тогда данные кладём
    // прямо туда, а не во вложенную папку с тем же названием.
    let named = dir
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case(FOLDER))
        .unwrap_or(false);
    Some(if named { dir } else { dir.join(FOLDER) })
}

// A portable ZIP has neither marker nor uninstaller. An installed copy
// without a readable scope (e.g. an old setup) must not share user data.
fn allows_adjacent_data(exe_dir: &Path) -> bool {
    match std::fs::read_to_string(exe_dir.join("arbuz-install-scope")) {
        Ok(scope) => scope.trim() == "CurrentUser",
        Err(e) if e.kind() == std::io::ErrorKind::NotFound =>
            matches!(std::fs::symlink_metadata(exe_dir.join("uninstall.exe")), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
        Err(_) => false,
    }
}

// A user-selected previous data folder is explicit. Never infer it across
// scopes or use an old file to switch portable/machine installations.
#[cfg(any(windows, test))]
fn selected_windows_data(program_root: &Path) -> Option<PathBuf> {
    if std::fs::read(program_root.join("arbuz-install-scope")).ok()?.as_slice() != b"CurrentUser"
        || !program_root.join("uninstall.exe").is_file()
    {
        return None;
    }
    let marker = program_root.join("arbuz-existing-data-v1");
    if std::fs::symlink_metadata(&marker).ok().is_none_or(|m| !m.is_file() || m.len() > 32768) {
        return None;
    }
    let bytes = std::fs::read(marker).ok()?;
    if bytes.is_empty() || bytes.len() % 2 != 0 { return None; }
    let text = String::from_utf16(&bytes.chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>()).ok()?;
    let path = PathBuf::from(text.trim_start_matches('\u{feff}'));
    (!text.contains('\0') && path.is_absolute()
        && !path.components().any(|c| matches!(c, std::path::Component::ParentDir)))
        .then_some(path)
}

/// Установщик ставит лаунчер внутрь AppData — тогда «рядом с ним» и означало
/// бы AppData, от которого мы уходим.
fn in_appdata(dir: &Path) -> bool {
    let s = dir.to_string_lossy().to_ascii_lowercase();
    s.contains("\\appdata\\") || s.contains("/appdata/")
}

/// `Program Files` может быть доступен на запись от администратора, но данные
/// там всё равно не место: при установке «для всех» уводим их в профиль.
fn in_program_files(dir: &Path) -> bool {
    let s = dir.to_string_lossy().to_ascii_lowercase();
    ["PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432"]
        .iter()
        .filter_map(|key| std::env::var_os(key))
        .filter(|value| !value.is_empty())
        .map(|value| PathBuf::from(value).to_string_lossy().to_ascii_lowercase())
        .any(|root| s == root || s.starts_with(&(root + "\\")))
}

/// Проверяем пробным файлом: права на запись не угадать по метаданным.
fn writable(dir: &Path) -> bool {
    if !dir.is_dir() && std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".arbuz-write-{}", uuid::Uuid::new_v4().simple()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => { drop(file); std::fs::remove_file(probe).is_ok() }
        Err(_) => false,
    }
}

pub fn config_file() -> PathBuf {
    root().join("config.json")
}

/// Первый запуск: файла config.json ещё нет — значит показываем визард знакомства.
pub fn first_run() -> bool {
    !config_file().exists()
}

pub fn accounts_file() -> PathBuf {
    root().join("accounts.json")
}

// runtimes/
pub fn runtimes_dir() -> PathBuf {
    root().join("runtimes")
}

pub fn java_dir(major: u8) -> PathBuf {
    runtimes_dir().join(format!("java{major}"))
}

pub fn authlib_jar() -> PathBuf {
    runtimes_dir().join("authlib-injector.jar")
}

/// Пользовательские обои главной.
pub fn wallpapers_dir() -> PathBuf {
    root().join("wallpapers")
}

pub fn installers_dir() -> PathBuf {
    runtimes_dir().join("installers")
}

pub fn tmp_dir() -> PathBuf {
    runtimes_dir().join("tmp")
}

// сканер модов
/// Веса и пороги сканера (правится вручную или продвинутыми настройками).
pub fn scanner_config_file() -> PathBuf {
    root().join("scanner.json")
}

/// Локальная база известной малвари (обновляется отдельно).
pub fn malware_db_file() -> PathBuf {
    root().join("malware_db.json")
}

/// Кэш результатов сканирования по SHA-256.
pub fn scanner_cache_dir() -> PathBuf {
    root().join("cache").join("scanner")
}

/// Ручные исключения сканера для профиля.
pub fn instance_scanner_json(id: &str) -> PathBuf {
    instance_dir(id).join("scanner.json")
}

/// Карантин заблокированных модов (параноидальный режим).
pub fn instance_quarantine_dir(id: &str) -> PathBuf {
    instance_dir(id).join("quarantine")
}

// plugins/ и темы
/// Установленные Python-плагины (`.aplug`) и распакованные архивы `.arbz`.
pub fn plugins_dir() -> PathBuf {
    root().join("plugins")
}

/// Пользовательские Python-библиотеки, общие для всех плагинов.
///
/// Плагин может написать свой модуль в `<data>/libs/` и импортировать его
/// обычным `import`. Папка добавляется в `sys.path` при загрузке плагинов.
pub fn libs_dir() -> PathBuf {
    root().join("libs")
}

/// Кэш плагинов: извлечённые ассеты, картинки, вычисленные данные.
pub fn plugin_cache_dir(id: &str) -> PathBuf {
    root().join("cache").join("plugins").join(id)
}

/// Пользовательские темы оформления (`theme.json` + `theme.css`).
pub fn themes_dir() -> PathBuf {
    root().join("themes")
}

/// Кэш визуала Minecraft: панорамы, кнопки, цвета по версии.
pub fn mc_visual_cache_dir(version: &str) -> PathBuf {
    root().join("cache").join("mc-visual").join(version)
}

/// Скачанные обновления лаунчера.
pub fn updates_dir() -> PathBuf {
    root().join("updates")
}

/// Портативный Python для плагинов (если лаунчер поставлен с ним).
pub fn python_dir() -> PathBuf {
    root().join("python")
}

// shared/
pub fn shared_dir() -> PathBuf {
    root().join("shared")
}

pub fn libraries_dir() -> PathBuf {
    shared_dir().join("libraries")
}

pub fn assets_dir() -> PathBuf {
    shared_dir().join("assets")
}

pub fn assets_indexes_dir() -> PathBuf {
    assets_dir().join("indexes")
}

pub fn assets_objects_dir() -> PathBuf {
    assets_dir().join("objects")
}

pub fn versions_dir() -> PathBuf {
    shared_dir().join("versions")
}

pub fn version_dir(id: &str) -> PathBuf {
    versions_dir().join(id)
}

pub fn version_json(id: &str) -> PathBuf {
    version_dir(id).join(format!("{id}.json"))
}

pub fn version_jar(id: &str) -> PathBuf {
    version_dir(id).join(format!("{id}.jar"))
}

// instances/
pub fn instances_dir() -> PathBuf {
    root().join("instances")
}

/// Кэш распакованных из архивов иконок контента.
pub fn icons_cache_dir() -> PathBuf {
    root().join("cache").join("icons")
}

pub fn instance_dir(id: &str) -> PathBuf {
    instances_dir().join(id)
}

/// Проверяет, что `id` — идентификатор профиля, созданный лаунчером
/// (`Uuid::new_v4().simple()`: 32 строчных hex-символа). Не даёт `..` и
/// разделителям вывести путь за пределы `instances/`.
pub fn validate_instance_id(id: &str) -> Res<()> {
    let ok = id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if ok {
        Ok(())
    } else {
        err("Некорректный идентификатор профиля")
    }
}

pub fn instance_json(id: &str) -> PathBuf {
    instance_dir(id).join("instance.json")
}

pub fn instance_content_json(id: &str) -> PathBuf {
    instance_dir(id).join("content.json")
}

/// gameDir профиля.
pub fn instance_minecraft_dir(id: &str) -> PathBuf {
    instance_dir(id).join("minecraft")
}

pub fn instance_natives_dir(id: &str) -> PathBuf {
    instance_dir(id).join("natives")
}

/// Путь к файлу иконки профиля (имя файла из поля `icon`).
pub fn instance_icon(id: &str, file: &str) -> PathBuf {
    instance_dir(id).join(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_setup_reuses_only_an_explicit_per_user_data_folder() {
        let dirs = tempfile::tempdir().unwrap();
        let old = dirs.path().join("Старое место 🍉");
        let new = dirs.path().join("new install");
        let slot = new.join("arbuz-slot-a");
        std::fs::create_dir_all(old.join("instances/one")).unwrap();
        std::fs::write(old.join("instances/one/instance.json"), b"original").unwrap();
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join(".arbuz-managed-slot-v1"), b"ArbuzLauncher/slot/1").unwrap();
        assert_eq!(windows_program_root(&slot), new);
        let marker = new.join("arbuz-existing-data-v1");
        let encode = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        std::fs::write(&marker, encode(&old.to_string_lossy())).unwrap();
        assert_eq!(selected_windows_data(&new), None);
        std::fs::write(new.join("uninstall.exe"), []).unwrap();
        std::fs::write(new.join("arbuz-install-scope"), b"AllUsers").unwrap();
        assert_eq!(selected_windows_data(&new), None);
        std::fs::write(new.join("arbuz-install-scope"), b"CurrentUser").unwrap();
        assert_eq!(selected_windows_data(windows_program_root(&slot)), Some(old.clone()));
        assert_eq!(std::fs::read(old.join("instances/one/instance.json")).unwrap(), b"original");
        std::fs::write(marker, encode("relative")).unwrap();
        assert_eq!(selected_windows_data(&new), None);
    }

    #[test]
    fn unavailable_selected_data_does_not_create_new_directory_and_can_retry() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("selected previous data");
        let moved = tmp.path().join("folder temporarily moved");
        let root = DataRoot { path: path.clone(), reused: true };

        fs::create_dir_all(path.join("instances/profile")).unwrap();
        let profile = path.join("instances/profile/instance.json");
        fs::write(&profile, b"preserved").unwrap();
        assert!(root.prepare().is_ok());
        fs::rename(&path, &moved).unwrap();
        let error = root.prepare().unwrap_err().to_string();
        assert!(error.contains(&*path.to_string_lossy()));
        assert!(!path.exists());
        fs::create_dir(&path).unwrap();
        assert!(root.prepare().is_err(), "empty replacement must not look like the bound data");
        assert!(!path.join("config.json").exists());
        fs::remove_dir(&path).unwrap();
        fs::rename(&moved, &path).unwrap();
        assert!(root.prepare().is_ok());
        assert_eq!(fs::read(&profile).unwrap(), b"preserved");
        let fresh = tmp.path().join("ordinary first launch");
        DataRoot::ordinary(fresh.clone()).prepare().unwrap();
        assert!(fresh.is_dir());
    }

    #[test]
    fn only_portable_or_known_user_install_uses_adjacent_data() {
        let d = TempDir::new_in(&std::env::temp_dir(), "scope-test").unwrap();
        assert!(allows_adjacent_data(d.path()));
        std::fs::write(d.path().join("uninstall.exe"), []).unwrap();
        assert!(!allows_adjacent_data(d.path()));
        let marker = d.path().join("arbuz-install-scope");
        for (scope, allowed) in [("AllUsers", false), ("current?", false), ("CurrentUser", true)] {
            std::fs::write(&marker, scope).unwrap();
            assert_eq!(allows_adjacent_data(d.path()), allowed);
        }
    }

    #[test]
    fn appdata_paths_are_recognized() {
        assert!(in_appdata(Path::new(
            r"C:\Users\me\AppData\Local\Programs\arbuz-launcher"
        )));
        assert!(in_appdata(Path::new(
            r"c:\users\me\appdata\roaming\arbuz-launcher"
        )));
        assert!(!in_appdata(Path::new(r"D:\Games\arbuz-launcher")));
        assert!(!in_appdata(Path::new(r"C:\Users\me\arbuz-launcher")));
    }

    #[cfg(windows)]
    #[test]
    fn program_files_is_not_portable() {
        let root = std::env::var_os("PROGRAMFILES").unwrap_or_default();
        if root.is_empty() {
            return;
        }
        let dir = PathBuf::from(root).join("Arbuz Launcher");
        assert!(in_program_files(&dir));
        assert!(!in_program_files(Path::new(r"D:\Games\arbuz-launcher")));
    }

    #[test]
    fn relative_data_root_is_anchored_before_selecting_the_game_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        let folder = format!("portable data {}", uuid::Uuid::new_v4().simple());
        let root = anchor_data_root(PathBuf::from(".").join(&folder));
        assert!(root.is_absolute());
        assert_eq!(root, cwd.join(&folder));
        assert!(!root.exists(), "anchoring does not create or resolve the directory");
        assert_eq!(anchor_data_root(root.clone()), root);
        for entry in ["shared/versions/client.jar", "runtimes/java25/bin/java",
                      "instances/test/minecraft", "shared/assets"] {
            assert_eq!(root.join(entry), cwd.join(&folder).join(entry));
        }
    }

    #[test]
    fn instance_id_accepts_uuid_simple() {
        assert!(validate_instance_id("0123456789abcdef0123456789abcdef").is_ok());
    }

    #[test]
    fn instance_id_rejects_traversal_and_odd_input() {
        assert!(validate_instance_id("..").is_err());
        assert!(validate_instance_id("../..").is_err());
        assert!(validate_instance_id("0123456789abcdef0123456789abcdef/..").is_err());
        assert!(validate_instance_id("0123456789ABCDEF0123456789abcdef").is_err());
        assert!(validate_instance_id("0123456789abcdef").is_err());
        assert!(validate_instance_id("0123456789abcdef0123456789abcdeg").is_err());
        assert!(validate_instance_id("").is_err());
    }
}

/// Private sibling directory for staged files. Publishing with rename keeps
/// incomplete artifacts out of cache lookups; cancellation cleans staging.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new_in(parent: &Path, purpose: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(parent)?;
        let path = parent.join(format!(
            ".arbuz-{purpose}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
