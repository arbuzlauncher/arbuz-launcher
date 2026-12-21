//! Менеджер плагинов: установка, загрузка, хуки и реестр расширений.

use crate::plugins::{manifest::Manifest, runtime};
use once_cell::sync::Lazy;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub api: u32,
    pub hooks: Vec<String>,
    pub permissions: Vec<String>,
    pub enabled: bool,
    pub error: Option<String>,
    pub path: String,
    pub icon: Option<String>,
    pub homepage: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookResult {
    pub plugin: String,
    pub event: String,
    pub result: Value,
    pub error: Option<String>,
}

struct LoadedPlugin {
    imports: PyObject,
    manifest: Manifest,
    module: Py<PyModule>,
    api: Py<PyModule>,
    hooks: Py<PyDict>,
    dir: PathBuf,
}

pub struct PluginManager {
    loaded: Mutex<Vec<LoadedPlugin>>,
    errors: Mutex<HashMap<String, String>>,
    enabled: AtomicBool,
}

static MANAGER: Lazy<PluginManager> = Lazy::new(|| PluginManager {
    loaded: Mutex::new(Vec::new()),
    errors: Mutex::new(HashMap::new()),
    enabled: AtomicBool::new(false),
});

pub fn manager() -> &'static PluginManager {
    &MANAGER
}

fn disabled_file() -> PathBuf {
    crate::paths::plugins_dir().join(".disabled.json")
}

const DISABLED_BACKUP: &str = ".disabled.last-good.json";

fn disabled_error(path: &Path, error: impl std::fmt::Display) -> crate::error::AppError {
    crate::error::AppError::Msg(format!(
        "Не удалось прочитать {}: {error}. Настройки включения плагинов недоступны. В папке плагинов сохраните повреждённый файл, восстановите .disabled.json из проверенной копии (например, {DISABLED_BACKUP}) и нажмите «Перезагрузить».",
        path.display()))
}

fn load_disabled() -> crate::error::Res<HashSet<String>> {
    let path = disabled_file();
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| disabled_error(&path, e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
            && std::fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            && std::fs::symlink_metadata(path.with_file_name(DISABLED_BACKUP))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => Ok(HashSet::new()),
        Err(e) => Err(disabled_error(&path, e)),
    }
}

pub(super) fn check_preferences() -> crate::error::Res<()> {
    load_disabled().map(|_| ())
}

// Staging and replacement are on the same filesystem. An incomplete JSON
// file is never published at the live name.
fn publish_preferences(path: &Path, bytes: &[u8]) -> crate::error::Res<()> {
    use std::io::Write;
    let dir = path.parent().expect("preferences are in the plugin directory");
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

fn save_disabled(set: &HashSet<String>) -> crate::error::Res<()> {
    let dir = crate::paths::plugins_dir();
    std::fs::create_dir_all(&dir)?;
    let mut list: Vec<_> = set.iter().collect();
    list.sort();
    let data = serde_json::to_vec_pretty(&list)?;
    let path = disabled_file();
    publish_preferences(&path, &data)?;
    // Recovery is explicit: a backup can be older and must never implicitly
    // authorize launching a plugin after the authoritative file is damaged.
    if let Err(e) = publish_preferences(&dir.join(DISABLED_BACKUP), &data) {
        eprintln!("Не удалось обновить резервную копию настроек плагинов: {e}");
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Installed {
    pub manifest: Manifest,
    pub root: PathBuf,
    pub entry: PathBuf,
}
/// Resolve a declared file without following links and without allowing a path to
/// escape its own package; works even when the file is in a nested src/ directory.
fn declared_entry(dir: &Path, rel: &str) -> Option<PathBuf> {
    let mut p = dir.to_owned();
    for c in Path::new(rel).components() {
        let std::path::Component::Normal(c) = c else {
            return None;
        };
        p.push(c);
        if std::fs::symlink_metadata(&p).ok()?.file_type().is_symlink() {
            return None;
        }
    }
    (p.is_file() && p.extension()?.to_str()? == "aplug").then_some(p)
}

pub(crate) fn discover_at(dir: &Path, package: bool) -> Vec<Installed> {
    fn walk(dir: &Path, package: bool, depth: usize, out: &mut Vec<Installed>) {
        if depth == 0 {
            return;
        }
        let manifest_file = dir.join("plugin.json");
        if package && manifest_file.exists() {
            if !std::fs::symlink_metadata(&manifest_file).is_ok_and(|m| m.is_file()) {
                return;
            }
            let fallback = dir.file_name().and_then(|n| n.to_str()).unwrap_or("plugin");
            if let Some(m) = crate::plugins::manifest::from_json_file(&manifest_file, fallback) {
                if let Some(entry) = declared_entry(dir, &m.entry) {
                    out.push(Installed {
                        manifest: m,
                        root: dir.to_owned(),
                        entry,
                    });
                }
            }
            return; // a package owns its helper sources, never run them as separate plugins.
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut files: Vec<_> = rd.flatten().collect();
        files.sort_by_key(|e| e.file_name());
        for e in files {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() {
                if !matches!(
                    e.file_name().to_str(),
                    Some("assets" | "__pycache__" | "node_modules" | "data")
                ) {
                    walk(&p, true, depth - 1, out);
                }
            } else if t.is_file() && p.extension().and_then(|v| v.to_str()) == Some("aplug") {
                if let Ok(src) = std::fs::read_to_string(&p) {
                    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("plugin");
                    out.push(Installed {
                        manifest: crate::plugins::manifest::from_source(&src, stem),
                        root: dir.to_owned(),
                        entry: p,
                    });
                }
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, package, 16, &mut found);
    found
}

/// Все установленные плагины (включая выключенные и с ошибками).
pub fn scan_installed() -> Vec<PluginInfo> {
    let disabled = load_disabled();
    let files = discover_at(&crate::paths::plugins_dir(), false);
    let errors = manager()
        .errors
        .lock()
        .ok()
        .map(|g| g.clone())
        .unwrap_or_default();
    let mut map: HashMap<String, (Manifest, PathBuf)> = HashMap::new();
    for file in files {
        map.entry(file.manifest.id.clone())
            .or_insert((file.manifest, file.root));
    }
    let mut out: Vec<PluginInfo> = map
        .into_iter()
        .map(|(id, (m, path))| PluginInfo {
            enabled: manager().enabled.load(Ordering::Relaxed)
                && disabled.as_ref().map_or_else(|_| is_loaded(&id), |set| !set.contains(&id)),
            error: disabled.as_ref().err().map(ToString::to_string).or_else(|| errors.get(&id).cloned()),
            id: m.id.clone(),
            name: m.name,
            version: m.version,
            author: m.author,
            description: m.description,
            api: m.api,
            hooks: m.hooks,
            permissions: m.permissions,
            path: path.to_string_lossy().to_string(),
            icon: m.icon,
            homepage: m.homepage,
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn module_name(id: &str) -> String {
    format!("arbuz_plugin_{}", hex::encode(id.as_bytes()))
}

fn load_one(
    manifest: &Manifest,
    dir: &Path,
    source_path: &Path,
) -> Result<LoadedPlugin, String> {
    let source = std::fs::read_to_string(source_path)
        .map_err(|e| format!("Не удалось прочитать {}: {e}", source_path.display()))?;
    let file_name = source_path.to_string_lossy().to_string();
    let mod_name = module_name(&manifest.id);

    Python::with_gil(|py| -> Result<LoadedPlugin, String> {
        runtime::register_plugin(&manifest.id, dir, &manifest.permissions);
        let imports = runtime::import_scope(py, &manifest.id, dir).map_err(|e| e.to_string())?;
        let _scope = runtime::enter_scope(py, imports.as_ref(py)).map_err(|e| e.to_string())?;
        let api = runtime::make_api_module(py, &manifest.id)
            .map_err(|e| format!("API плагина: {e}"))?;
        let module = PyModule::from_code(py, &source, &file_name, &mod_name)
            .map_err(|e| format!("Ошибка выполнения: {e}"))?;
        let sys = py.import("sys").map_err(|e| e.to_string())?;
        let modules = sys.getattr("modules").map_err(|e| e.to_string())?;
        modules
            .set_item(module_name(&manifest.id), module)
            .map_err(|e| e.to_string())?;
        modules
            .set_item("arbuz", api.clone_ref(py))
            .map_err(|e| e.to_string())?;

        // Необязательный setup() вызывается сразу после загрузки.
        if let Ok(setup) = module.getattr("setup") {
            if setup.is_callable() {
                setup.call0().map_err(|e| format!("setup: {e}"))?;
            }
        }

        let hooks = api
            .as_ref(py)
            .getattr("_hooks")
            .ok()
            .and_then(|v| v.downcast::<PyDict>().ok())
            .map(|d| d.into_py(py))
            .unwrap_or_else(|| PyDict::new(py).into_py(py));

        drop(_scope);
        Ok(LoadedPlugin {
            imports,
            manifest: manifest.clone(),
            module: module.into_py(py),
            api,
            hooks,
            dir: dir.to_path_buf(),
        })
    })
}

/// Перезагружает все плагины. `enabled = false` полностью выгружает Python-код.
pub fn reload(enabled: bool) {
    if let Err(e) = try_reload(enabled) { eprintln!("{e}"); }
}

pub fn try_reload(enabled: bool) -> crate::error::Res<()> {
    static RELOAD: Mutex<()> = Mutex::new(());
    let _guard = RELOAD.lock().unwrap_or_else(|e| e.into_inner());
    manager().enabled.store(enabled, Ordering::Relaxed);
    unload_all();
    if let Ok(mut errors) = manager().errors.lock() { errors.clear(); }
    if !enabled { return Ok(()); }
    // Never initialize plugins when their opt-out preferences are unknown.
    let disabled = load_disabled()?;
    let files = discover_at(&crate::paths::plugins_dir(), false);

    let mut seen: HashSet<String> = HashSet::new();
    let mut loaded = Vec::new();
    let mut errors = HashMap::new();
    for file in files {
        let m = file.manifest;
        if disabled.contains(&m.id) || !seen.insert(m.id.clone()) {
            continue;
        }
        match load_one(&m, &file.root, &file.entry) {
            Ok(p) => loaded.push(p),
            Err(e) => {
                eprintln!("[plugin:{}] {e}", m.id);
                runtime::unregister_plugin(&m.id);
                errors.insert(m.id.clone(), e);
            }
        }
    }
    if let Ok(mut g) = manager().loaded.lock() {
        *g = loaded;
    }
    if let Ok(mut g) = manager().errors.lock() {
        *g = errors;
    }
    Ok(())
}

fn unload_all() {
    let plugins = manager()
        .loaded
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    if plugins.is_empty() {
        runtime::clear_plugins();
        return;
    }
    Python::with_gil(|py| {
        for p in &plugins {
            let Ok(_scope) = runtime::enter_scope(py, p.imports.as_ref(py)) else { continue; };
            runtime::set_current(Some(p.manifest.id.clone()));
            let sys = match py.import("sys") {
                Ok(s) => s,
                Err(_) => continue,
            };
            if let Ok(modules) = sys.getattr("modules") {
                let _ = modules.set_item("arbuz", p.api.as_ref(py));
            }
            if let Ok(teardown) = p.module.as_ref(py).getattr("teardown") {
                if teardown.is_callable() {
                    if let Err(e) = teardown.call0() {
                        eprintln!("[plugin:{}] teardown: {e}", p.manifest.id);
                    }
                }
            }
        }
        runtime::set_current(None);
    });
    runtime::clear_plugins();
}

/// Вызывает событие у всех подписанных плагинов.
pub fn call_hook(event: &str, payload: &Value) -> Vec<HookResult> {
    call_filtered(None, event, payload)
}

pub fn call_owner(owner: &str, event: &str, payload: &Value) -> Vec<HookResult> {
    if owner.is_empty() || !runtime::has_permission(owner, "auth") {
        return Vec::new();
    }
    call_filtered(Some(owner), event, payload)
}

/// Command/panel bodies belong to a single registered plugin. Lifecycle
/// notifications are intentionally broadcast separately.
pub(crate) fn call_targeted(plugin: &str, event: &str, payload: &Value) -> Vec<HookResult> {
    if plugin.is_empty() { return Vec::new(); }
    call_filtered(Some(plugin), event, payload)
}

fn call_filtered(owner: Option<&str>, event: &str, payload: &Value) -> Vec<HookResult> {
    if !manager().enabled.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let loaded = manager()
        .loaded
        .lock()
        .map(|g| {
            g.iter()
                .filter(|p| owner.map_or(true, |s| s == p.manifest.id.as_str()))
                .map(|p| p.manifest.id.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if loaded.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for id in loaded {
        let (api, imports, hooks) = {
            let g = match manager().loaded.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            let Some(p) = g.iter().find(|p| p.manifest.id == id) else {
                continue;
            };
            (p.api.clone(), p.imports.clone(), p.hooks.clone())
        };
        let results = Python::with_gil(|py| -> Vec<(Value, Option<String>)> {
            let _scope = match runtime::enter_scope(py, imports.as_ref(py)) {
                Ok(guard) => guard,
                Err(e) => return vec![(Value::Null, Some(e.to_string()))],
            };
            runtime::set_current(Some(id.clone()));
            let sys = match py.import("sys") {
                Ok(s) => s,
                Err(e) => return vec![(Value::Null, Some(e.to_string()))],
            };
            if let Ok(modules) = sys.getattr("modules") {
                let _ = modules.set_item("arbuz", api.as_ref(py));
            }
            let hooks = hooks.as_ref(py);
            let Some(list) = hooks.get_item(event).ok().flatten() else {
                return Vec::new();
            };
            let Ok(list) = list.downcast::<pyo3::types::PyList>() else {
                return Vec::new();
            };
            let py_payload = runtime::json_to_py(py, payload);
            let mut out = Vec::new();
            for cb in list.iter() {
                if !cb.is_callable() {
                    continue;
                }
                match cb.call1((py_payload.clone_ref(py),)) {
                    Ok(v) => out.push((runtime::py_to_json(v), None)),
                    Err(e) => out.push((Value::Null, Some(e.to_string()))),
                }
            }
            out
        });
        runtime::set_current(None);
        for (result, error) in results {
            out.push(HookResult {
                plugin: id.clone(),
                event: event.to_string(),
                result,
                error,
            });
        }
    }
    out
}

/// Результат визуального хука: последний непустой объект.
pub fn visual(instance_id: &str) -> Value {
    let results = call_hook("visual.instance", &json!({ "instanceId": instance_id }));
    for r in results.into_iter().rev() {
        if r.error.is_none() && r.result.is_object() {
            return r.result;
        }
    }
    crate::mc_visual::extract_sync(instance_id)
        .unwrap_or_else(|e| json!({ "error": e.to_string(), "instanceId": instance_id }))
}

/// Поиск по пользовательскому источнику: плагин возвращает список элементов.
pub fn catalog_search(source: &str, args: &Value) -> Vec<Value> {
    let results = call_hook(
        "source.search",
        &json!({ "source": source, "args": args }),
    );
    let mut out = Vec::new();
    for r in results {
        if r.error.is_some() {
            continue;
        }
        match r.result {
            Value::Array(items) => out.extend(items),
            Value::Object(mut o) => {
                if let Some(Value::Array(items)) = o.remove("hits") {
                    out.extend(items);
                }
            }
            _ => {}
        }
    }
    out
}

/// Выполняет команду, зарегистрированную плагином (`command.<name>`).
pub fn run_command(plugin: &str, command: &str, args: &Value) -> Vec<HookResult> {
    call_targeted(
        plugin, &format!("command.{command}"),
        &json!({ "plugin": plugin, "command": command, "args": args }),
    )
}

pub fn set_plugin_enabled(id: &str, enabled: bool) -> crate::error::Res<()> {
    static TOGGLES: Mutex<()> = Mutex::new(());
    let _guard = TOGGLES.lock().unwrap_or_else(|e| e.into_inner());
    let mut set = load_disabled()?;
    if enabled {
        set.remove(id);
    } else {
        set.insert(id.to_string());
    }
    save_disabled(&set)
}

pub fn is_enabled(id: &str) -> bool {
    manager().enabled.load(Ordering::Relaxed) && load_disabled().is_ok_and(|set| !set.contains(id))
}

/// Загружен ли плагин прямо сейчас (включён глобально и не отключён).
pub fn is_loaded(id: &str) -> bool {
    manager()
        .loaded
        .lock()
        .map(|g| g.iter().any(|p| p.manifest.id == id))
        .unwrap_or(false)
}

/// Глобальный переключатель плагинов (для команд установки/перезагрузки).
pub fn global_enabled() -> bool {
    manager().enabled.load(Ordering::Relaxed)
}

/// Startup loads installed packages as-is. Example filenames and package IDs
/// aren't provenance; never prune user files on the basis of their name.
pub fn start(enabled: bool) {
    reload(enabled);
    let _ = super::call_hook("launcher.start", &serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"), "dataDir": crate::paths::root().to_string_lossy(),
    }));
    let _ = super::call_hook("launcher.ready", &serde_json::json!({}));
    runtime::emit("plugins.changed", serde_json::json!({ "action": "startup" }));
}

/// Папка конкретного плагина (для удаления и установки).
pub fn plugin_dir_for(id: &str) -> Option<PathBuf> {
    if let Ok(g) = manager().loaded.lock() {
        if let Some(p) = g.iter().find(|p| p.manifest.id == id) {
            return Some(p.dir.clone());
        }
    }
    scan_installed()
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| PathBuf::from(p.path))
}

#[cfg(test)]
mod scoped_hook_regressions {
    use super::*;
    #[test]
    fn only_the_chosen_plugin_receives_scoped_hooks() {
        // Two inert, local callbacks return their own names. No network, accounts or credentials.
        let root = std::env::temp_dir().join(format!("arb-routes-{}", uuid::Uuid::new_v4()));
        let mut loaded = Vec::new();
        for id in ["route_owner", "route_neighbor"] {
            let dir = root.join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let entry = dir.join("main.aplug");
            let code = format!(
                "import arbuz
@arbuz.hook('test.auth.scope')
def observe(payload):
    return {{'recipient': '{id}'}}
"
            );
            std::fs::write(&entry, code).unwrap();
            let m = Manifest {
                id: id.into(),
                permissions: vec!["auth".into()],
                ..Manifest::default()
            };
            loaded.push(load_one(&m, &dir, &entry).unwrap());
        }
        let previously = manager().enabled.swap(true, Ordering::Relaxed);
        manager().loaded.lock().unwrap().extend(loaded);
        let payload = json!({"sample":"unit"});
        let broad = call_hook("test.auth.scope", &payload);
        let scoped = call_owner("route_owner", "test.auth.scope", &payload);
        let wrong = call_owner("not-loaded", "test.auth.scope", &payload);
        manager()
            .loaded
            .lock()
            .unwrap()
            .retain(|p| !matches!(p.manifest.id.as_str(), "route_owner" | "route_neighbor"));
        manager().enabled.store(previously, Ordering::Relaxed);
        for id in ["route_owner", "route_neighbor"] {
            runtime::unregister_plugin(id);
        }
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(broad.len(), 2);
        assert_eq!(scoped.len(), 1);
        assert!(wrong.is_empty());
        assert_eq!(scoped[0].result["recipient"], "route_owner");
    }
}

#[cfg(test)]
mod cycle_lifecycle {
    use super::*;
    #[test]
    fn updates_repeat_setup_with_fresh_owned_imports_and_report_failures() {
        // A separate process isolates the global CPython registry and the data-root OnceLock.
        const NAME: &str = "plugins::manager::cycle_lifecycle::updates_repeat_setup_with_fresh_owned_imports_and_report_failures";
        if std::env::var("ARBUZ_TEST_PLUGIN_CYCLE").is_err() {
            let tmp = std::env::temp_dir().join(format!("arb-cycle-plugin-{}", uuid::Uuid::new_v4()));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME]).env("ARBUZ_TEST_PLUGIN_CYCLE", "1")
                .env("ARBUZ_DATA_DIR", &tmp).output().unwrap();
            let _ = std::fs::remove_dir_all(tmp);
            assert!(output.status.success(), "{} {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let dir = crate::paths::plugins_dir();
        for (id, value) in [("fixture_a", "v1"), ("fixture_b", "xx"), ("fixture_broken", "zz")] {
            let root = dir.join(id);
            std::fs::create_dir_all(root.join("lib")).unwrap();
            std::fs::write(root.join("plugin.json"), format!(r#"{{"id":"{id}","name":"{id}","entry":"main.aplug","permissions":["ui","auth"]}}"#)).unwrap();
            std::fs::write(root.join("lib").join("local_fixture_helper.py"),
                format!("def value(): return '{value}'\n")).unwrap();
            std::fs::write(root.join("main.aplug"), if id == "fixture_broken" {
                "import arbuz\ndef setup():\n    arbuz.panels.register({'id':'broken','title':'Not published'})\n    raise ValueError('ordinary failure')\n"
            } else {
                "import arbuz\n@arbuz.hook('cycle.fixture')\ndef read(_):\n    import local_fixture_helper\n    return local_fixture_helper.value()\n@arbuz.hook('auth.skin')\ndef skin(payload):\n    if payload.get('provider') == 'my-auth': return {'url':'https://example.invalid/skin/'+payload['name']+'.png'}\n"
            }).unwrap();
        }
        let result = |id: &str| call_hook("cycle.fixture", &json!({})).into_iter().find(|r| r.plugin == id).unwrap().result;
        reload(true);
        assert!(is_loaded("fixture_a") && is_loaded("fixture_b"));
        assert_eq!(result("fixture_a"), "v1");
        assert_eq!(crate::skins::plugin_skin_url("fixture_a", "my-auth", "acct", "Alex").as_deref(),
            Some("https://example.invalid/skin/Alex.png"));
        assert_eq!(crate::skins::plugin_skin_url("fixture_a", "other", "acct", "Alex"), None);
        assert_eq!(result("fixture_b"), "xx");
        assert!(!is_loaded("fixture_broken"));
        let err = scan_installed().into_iter().find(|p| p.id == "fixture_broken").unwrap().error;
        assert!(err.unwrap().contains("ordinary failure"));
        assert!(!runtime::panels().iter().any(|p|p["plugin"] == "fixture_broken"));
        std::fs::write(dir.join("fixture_a/lib/local_fixture_helper.py"), "def value(): return 'v2'\n").unwrap();
        reload(true);
        assert_eq!(result("fixture_a"), "v2");
        assert_eq!(result("fixture_b"), "xx");
        reload(false);
    }
}

#[cfg(test)]
mod retained_startup_packages {
    #[test]
    fn current_theme_personal_notes_and_unowned_flat_plugins_survive_startup() {
        use std::{fs, io::Write};
        const NAME: &str = "plugins::manager::retained_startup_packages::current_theme_personal_notes_and_unowned_flat_plugins_survive_startup";
        if std::env::var_os("ARBUZ_TEST_KEEP_PACKAGES").is_none() {
            let tmp = tempfile::tempdir().unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME]).env("ARBUZ_TEST_KEEP_PACKAGES", "1")
                .env("ARBUZ_DATA_DIR", tmp.path()).output().unwrap();
            assert!(out.status.success(), "{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let path = crate::paths::root().join("user.arbtheme");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        for (file, data) in [
            ("theme.json", r#"{"id":"winui3-fluent","name":"Homemade","css":"theme.css"}"#),
            ("theme.css", "#win {--fixture: 13;}"),
        ] {
            zip.start_file(file, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let id = crate::plugins::install::install_theme(&path).unwrap();
        let dir = crate::themes::installed_dir(&id).unwrap();
        fs::write(dir.join("notes.txt"), "not part of the archive").unwrap();
        let plugins = crate::paths::plugins_dir();
        fs::create_dir_all(&plugins).unwrap();
        for f in ["mc-visual.aplug", "2048.aplug"] { fs::write(plugins.join(f), "# user file").unwrap(); }
        super::start(false);
        let (theme, css) = crate::themes::load(&id).unwrap();
        assert_eq!(theme.name, "Homemade"); assert!(css.contains("--fixture"));
        assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "not part of the archive");
        for f in ["mc-visual.aplug", "2048.aplug"] { assert_eq!(fs::read_to_string(plugins.join(f)).unwrap(), "# user file"); }
    }
}

#[cfg(test)]
mod preferences_and_owned_ui {
    use super::*;
    use std::fs;

    // Data-root and embedded-Python registries are process-global. Keep these
    // fixtures isolated from other plugin and account tests in the same suite.
    fn isolated(name: &str) -> bool {
        if std::env::var("ARBUZ_TEST_PREFS_OWNER").as_deref() == Ok(name) { return false; }
        let tmp = tempfile::tempdir().unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("plugins::manager::preferences_and_owned_ui::{name}"), "--nocapture"])
            .env("ARBUZ_TEST_PREFS_OWNER", name).env("ARBUZ_DATA_DIR", tmp.path())
            .output().unwrap();
        assert!(out.status.success(), "{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        true
    }

    fn fixtures() {
        for id in ["alpha", "beta"] {
            let path = crate::paths::plugins_dir().join(id);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("plugin.json"), json!({"id":id,"name":id,"api":1,"version":"1","entry":"main.aplug","permissions":["ui"]}).to_string()).unwrap();
            fs::write(path.join("main.aplug"), format!("import arbuz\n@arbuz.command('refresh')\ndef refresh(_):\n    return '{id}'\n@arbuz.panel('local')\ndef local(_):\n    arbuz.storage.set('renders', arbuz.storage.get('renders',0)+1)\n    return {{'html':'<b>{id}</b>'}}\n@arbuz.hook('panel.event.ping')\ndef ping(_):\n    arbuz.storage.set('events', arbuz.storage.get('events',0)+1)\n    return '{id}'\n")).unwrap();
        }
    }

    #[test]
    fn only_the_owner_handles_commands_panel_bodies_and_events() {
        if isolated("only_the_owner_handles_commands_panel_bodies_and_events") { return; }
        fixtures();
        try_reload(true).unwrap();
        assert!(is_loaded("alpha") && is_loaded("beta"));
        for (id, other) in [("alpha","beta"), ("beta","alpha")] {
            let before = runtime::storage_get(other, "renders");
            let events = runtime::storage_get(other, "events");
            assert_eq!(crate::plugins_api::plugin_run_command(id.into(),"refresh".into(),None), id);
            let page = crate::plugins_api::plugin_panel_render(id.into(),"local".into(),None);
            assert_eq!(page["html"], format!("<b>{id}</b>"));
            assert_eq!(runtime::storage_get(id,"renders"),Some(json!(1)));
            assert_eq!(runtime::storage_get(other,"renders"),before);
            assert_eq!(crate::plugins_api::plugin_panel_event(id.into(),"ping".into(),None),id);
            assert_eq!(runtime::storage_get(id,"events"),Some(json!(1)));
            assert_eq!(runtime::storage_get(other,"events"),events);
        }
        assert!(crate::plugins_api::plugin_run_command("missing".into(),"refresh".into(),None).is_null());
        try_reload(false).unwrap();
    }

    #[test]
    fn damaged_preferences_do_not_enable_plugins_or_clobber_the_only_copy() {
        if isolated("damaged_preferences_do_not_enable_plugins_or_clobber_the_only_copy") { return; }
        fixtures(); let path = disabled_file();
        let backup = path.with_file_name(DISABLED_BACKUP);
        // Missing in a fresh installation is a legitimate empty set.
        try_reload(true).unwrap();
        assert!(is_loaded("alpha") && is_loaded("beta"));
        set_plugin_enabled("alpha",false).unwrap();
        try_reload(true).unwrap();
        assert!(!is_loaded("alpha") && is_loaded("beta"));
        let valid = fs::read(&path).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), valid);
        fs::write(&path, b"[\"alpha\"").unwrap();
        assert!(try_reload(true).is_err());
        assert!(!is_loaded("alpha") && !is_loaded("beta") && !is_enabled("alpha"));
        assert!(scan_installed().iter().all(|p| !p.enabled && p.error.as_deref().is_some_and(|s| s.contains(DISABLED_BACKUP))));
        assert!(set_plugin_enabled("beta",false).is_err());
        let next = crate::paths::root().join("fresh.aplug");
        fs::write(&next, "# inert local fixture").unwrap();
        assert!(crate::plugins::install::install(&next).is_err());
        assert!(!crate::paths::plugins_dir().join("fresh.aplug").exists());
        assert_eq!(fs::read(&path).unwrap(), b"[\"alpha\"");
        assert_eq!(fs::read(&backup).unwrap(), valid);
        // Restore explicitly, retaining alpha's prior state, then toggle beta normally.
        fs::rename(&path, path.with_extension("damaged")).unwrap();
        assert!(try_reload(true).is_err(), "a missing primary next to a recovery snapshot is not a fresh install");
        fs::copy(&backup, &path).unwrap();
        try_reload(true).unwrap();
        assert!(!is_loaded("alpha") && is_loaded("beta"));
        set_plugin_enabled("beta",false).unwrap();
        let data = fs::read_to_string(path).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&data).unwrap(), ["alpha","beta"]);
        try_reload(false).unwrap();
    }
}
