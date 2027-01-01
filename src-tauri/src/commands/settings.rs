use super::*;

// ---------------------------------------------------------------------------
// ЭТАП 1
// ---------------------------------------------------------------------------

/// Never deliver secret material to extension events or exported files.
fn public_config(cfg: &Config) -> Config {
    let mut shown = cfg.clone();
    if !shown.curseforge_api_key.is_empty() {
        shown.curseforge_api_key = CF_KEY_MASK.into();
    }
    if !shown.proxy_pass.is_empty() {
        shown.proxy_pass = PROXY_PASS_MASK.into();
    }
    if !shown.ai_api_key.is_empty() {
        shown.ai_api_key = AI_KEY_MASK.into();
    }
    shown
}

fn read_settings_export(text: &str, current: &Config) -> Res<Config> {
    let envelope: serde_json::Value = serde_json::from_str(text)?;
    let fields = if envelope.get("format").is_some() {
        if envelope["format"] != "arbuz-launcher-settings" || envelope["version"] != 1 {
            return err("Неизвестный формат или версия файла настроек Arbuz Launcher");
        }
        &envelope["settings"]
    } else {
        &envelope
    };
    let Some(fields) = fields.as_object() else {
        return err("Это не файл настроек Arbuz Launcher");
    };
    // These three fields are present even in a legacy full settings export.
    if !fields.get("lang").is_some_and(|v| v.is_string())
        || !fields.get("style").is_some_and(|v| v.is_string())
        || !fields.get("dark").is_some_and(|v| v.is_boolean())
    {
        return err("Это не файл настроек Arbuz Launcher");
    }
    // Global backups cannot replace local, per-profile appearance. Older RC3
    // exports and legacy full settings can still contain that field.
    let mut merged = serde_json::to_value(current)?;
    for (key, value) in fields {
        if !matches!(
            key.as_str(),
            "activeAccount" | "aiApiKey" | "curseforgeApiKey" | "proxyPass" | "defaultJavaPath" | "homeProfiles"
        ) {
            merged[key.as_str()] = value.clone();
        }
    }
    let mut cfg: Config = serde_json::from_value(merged)?;
    cfg.sanitize();
    // A settings file cannot choose an executable or override an explicitly selected JVM.
    if current.default_java_path.is_some() {
        cfg.default_java = current.default_java;
    }
    // Never redirect a saved credential to the service on another computer.
    if cfg.ai_provider != current.ai_provider || cfg.ai_base_url != current.ai_base_url {
        cfg.ai_api_key.clear();
    }
    if cfg.proxy_host != current.proxy_host
        || cfg.proxy_port != current.proxy_port
        || cfg.proxy_kind != current.proxy_kind
        || cfg.proxy_user != current.proxy_user
    {
        cfg.proxy_pass.clear();
    }
    Ok(cfg)
}

#[tauri::command]
pub async fn get_config(app: AppHandle, state: State<'_, AppState>) -> Res<Config> {
    // Читаем под тем же мьютексом, под которым пишет set_config, иначе
    // параллельный вызов может вернуть в память устаревший снимок.
    let mut guard = state.config.lock().await;
    paths::require_available_data_root()?;
    tokio::task::spawn_blocking(crate::state::migrate_legacy_dir).await??;
    let cfg = read_config().await?;
    crate::plugins::hook(
        "config.load",
        serde_json::json!({ "config": public_config(&cfg) }),
    );
    *guard = cfg.clone();
    state
        .launcher_accel
        .store(cfg.launcher_accel, std::sync::atomic::Ordering::Relaxed);
    crate::state::set_manual_proxy(&cfg);
    crate::ai::set_settings(&cfg);
    // Ключ CurseForge, пароль прокси и API-ключ ИИ в webview не отдаём — только маску.
    let shown = public_config(&cfg);
    drop(guard);
    crate::start_storage_services(&app);
    Ok(shown)
}

#[tauri::command]
pub async fn set_config(
    state: State<'_, AppState>,
    mut cfg: Config,
    fields: Option<Vec<String>>,
) -> Res<()> {
    // Значения из webview приводим к безопасным диапазонам до записи на диск.
    cfg.sanitize();
    // Плагины могут изменить конфиг до сохранения (например, включить свою тему).
    let hook = crate::plugins::call_hook(
        "config.before_save",
        &serde_json::to_value(public_config(&cfg)).unwrap_or_default(),
    );
    for r in hook {
        if r.error.is_some() {
            continue;
        }
        if r.result.get("cancel").and_then(|v| v.as_bool()).unwrap_or(false) {
            return err("Сохранение настроек отменено плагином");
        }
        if let Some(v) = r.result.get("config") {
            if let Ok(mut next) = serde_json::from_value::<Config>(v.clone()) {
                next.sanitize();
                // The hook can edit presentation, not credential material or its destinations.
                next.curseforge_api_key = cfg.curseforge_api_key.clone();
                next.proxy_pass = cfg.proxy_pass.clone();
                next.proxy_host = cfg.proxy_host.clone();
                next.proxy_user = cfg.proxy_user.clone();
                next.proxy_port = cfg.proxy_port;
                next.proxy_kind = cfg.proxy_kind.clone();
                next.default_java_path = cfg.default_java_path.clone();
                next.default_java = cfg.default_java;
                next.ai_api_key = cfg.ai_api_key.clone();
                next.ai_provider = cfg.ai_provider.clone();
                next.ai_base_url = cfg.ai_base_url.clone();
                cfg = next;
            }
        }
    }
    let _config = store::CONFIG_WRITE_LOCK.lock().await;
    let mut guard = state.config.lock().await;
    // Account selection belongs to account commands, not a delayed UI snapshot.
    let disk = read_config().await?;
    if let Some(fields) = fields {
        let changes = serde_json::to_value(&cfg)?;
        let mut latest = serde_json::to_value(&disk)?;
        for field in fields {
            if field != "activeAccount" && latest.get(&field).is_some() {
                if let Some(v) = changes.get(&field) {
                    latest[&field] = v.clone();
                }
            }
        }
        cfg = serde_json::from_value(latest)?;
        cfg.sanitize();
    }
    if cfg.default_java_path != disk.default_java_path {
        validate_java_path(cfg.default_java_path.as_deref().unwrap_or("")).await?;
    }
    // A masked/unchanged credential cannot follow a new endpoint. An explicit fresh key can.
    let moved_proxy = cfg.proxy_host != disk.proxy_host
        || cfg.proxy_kind != disk.proxy_kind
        || cfg.proxy_port != disk.proxy_port
        || cfg.proxy_user != disk.proxy_user;
    if moved_proxy && (cfg.proxy_pass == PROXY_PASS_MASK || cfg.proxy_pass == disk.proxy_pass) {
        cfg.proxy_pass.clear();
    }
    let moved_ai = cfg.ai_provider != disk.ai_provider || cfg.ai_base_url != disk.ai_base_url;
    if moved_ai && (cfg.ai_api_key == AI_KEY_MASK || cfg.ai_api_key == disk.ai_api_key) {
        cfg.ai_api_key.clear();
    }
    cfg.active_account = disk.active_account;
    // Пришла маска — значит ключ не меняли, оставляем сохранённый.
    if cfg.curseforge_api_key == CF_KEY_MASK {
        cfg.curseforge_api_key = disk.curseforge_api_key;
    }
    if cfg.proxy_pass == PROXY_PASS_MASK {
        cfg.proxy_pass = disk.proxy_pass;
    }
    if cfg.ai_api_key == AI_KEY_MASK {
        cfg.ai_api_key = disk.ai_api_key;
    }
    store::write_json_atomic(&paths::config_file(), &cfg).await?;
    state
        .launcher_accel
        .store(cfg.launcher_accel, std::sync::atomic::Ordering::Relaxed);
    crate::state::set_manual_proxy(&cfg);
    crate::ai::set_settings(&cfg);
    let was_plugins_enabled = guard.plugins_enabled;
    *guard = cfg;
    let now_plugins_enabled = guard.plugins_enabled;
    let snapshot = serde_json::to_value(public_config(&guard)).unwrap_or_default();
    drop(guard);
    drop(_config);
    let _ = crate::plugins::call_hook("config.after_save", &snapshot);
    crate::plugins::hook("config.changed", snapshot);
    if was_plugins_enabled != now_plugins_enabled {
        crate::plugins::manager::reload(now_plugins_enabled);
        crate::plugins::runtime::emit(
            "plugins.changed",
            serde_json::json!({ "action": "global" }),
        );
    }
    Ok(())
}

/// Экспорт настроек в JSON. Ключ CurseForge, пароль прокси и API-ключ ИИ в файл не попадают.
#[tauri::command]
pub async fn export_settings(state: State<'_, AppState>, path: String) -> Res<()> {
    let mut cfg = state.config.lock().await.clone();
    // Executables selected on this device are not portable configuration.
    cfg.default_java_path = None;
    cfg.curseforge_api_key = CF_KEY_MASK.to_string();
    if !cfg.proxy_pass.is_empty() {
        cfg.proxy_pass = PROXY_PASS_MASK.to_string();
    }
    if !cfg.ai_api_key.is_empty() {
        cfg.ai_api_key = AI_KEY_MASK.to_string();
    }
    let p = settings_path(&path)?;
    crate::plugins::hook(
        "config.export.before",
        serde_json::json!({ "path": p.to_string_lossy() }),
    );
    write_settings_export(&p, &cfg).await?;
    crate::plugins::hook("config.export.after", serde_json::json!({ "path": p.to_string_lossy() }));
    Ok(())
}

async fn write_settings_export(path: &std::path::Path, cfg: &Config) -> Res<()> {
    // An export is often a backup written over an earlier copy. Stage all
    // serialized bytes beside it before replacing that usable copy.
    let mut portable = serde_json::to_value(cfg)?;
    if let Some(fields) = portable.as_object_mut() {
        fields.remove("homeProfiles");
    }
    store::write_json_atomic(
        path,
        &serde_json::json!({"format":"arbuz-launcher-settings","version":1,"settings":portable}),
    ).await
}

/// Импорт настроек из JSON. Возвращает применённый конфиг.
#[tauri::command]
pub async fn import_settings(state: State<'_, AppState>, path: String) -> Res<Config> {
    let p = settings_path(&path)?;
    let meta = tokio::fs::metadata(&p).await?;
    if meta.len() > 1024 * 1024 {
        return err("Файл настроек слишком большой");
    }
    let text = tokio::fs::read_to_string(&p).await?;
    crate::plugins::hook("config.import.before", serde_json::json!({ "path": p.to_string_lossy() }));
    let config_lock = store::CONFIG_WRITE_LOCK.lock().await;
    let mut guard = state.config.lock().await;
    let current = read_config().await?;
    let mut cfg = read_settings_export(&text, &current)?;
    // Визард знакомства после импорта не нужен.
    cfg.onboarded = true;
    store::write_json_atomic(&paths::config_file(), &cfg).await?;
    state
        .launcher_accel
        .store(cfg.launcher_accel, std::sync::atomic::Ordering::Relaxed);
    crate::state::set_manual_proxy(&cfg);
    crate::ai::set_settings(&cfg);
    let plugins_changed = guard.plugins_enabled != cfg.plugins_enabled;
    *guard = cfg.clone();
    drop(guard);
    drop(config_lock);
    if plugins_changed {
        crate::plugins::manager::reload(cfg.plugins_enabled);
        crate::plugins::runtime::emit(
            "plugins.changed",
            serde_json::json!({ "action": "global" }),
        );
    }
    let mut shown = cfg;
    if !shown.curseforge_api_key.is_empty() {
        shown.curseforge_api_key = CF_KEY_MASK.to_string();
    }
    if !shown.proxy_pass.is_empty() {
        shown.proxy_pass = PROXY_PASS_MASK.to_string();
    }
    if !shown.ai_api_key.is_empty() {
        shown.ai_api_key = AI_KEY_MASK.to_string();
    }
    crate::plugins::hook("config.import.after", serde_json::to_value(&shown).unwrap_or_default());
    Ok(shown)
}

#[cfg(test)]
mod import_regressions {
    use super::*;
    use serde_json::json;
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn failed_export_keeps_the_old_backup_under_a_real_short_write() {
        const CHILD: &str = "ARBUZ_TEST_SETTINGS_EXPORT_FILE_LIMIT";
        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new("/bin/sh")
                .args(["-c", r#"trap '' XFSZ; ulimit -f 1 || exit 100; exec "$@""#, "sh"])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", "commands::settings::import_regressions::failed_export_keeps_the_old_backup_under_a_real_short_write", "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(child.status.success(), "{} {}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let export = tmp.path().join("settings-backup.json");
        let previous = br#"{"format":"arbuz-launcher-settings","version":1,"settings":{"lang":"ru","style":"flat","dark":true}}"#;
        std::fs::write(&export, previous).unwrap();
        let mut cfg = Config::default();
        for n in 0..200 {
            cfg.plugin_settings.insert(format!("plugin-{n}"), json!({"fixture":"saved preference"}));
        }
        assert!(write_settings_export(&export, &cfg).await.is_err());
        assert_eq!(std::fs::read(&export).unwrap(), previous);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        assert!(read_settings_export(std::str::from_utf8(previous).unwrap(), &cfg).is_ok());
    }

    const RED_PROFILE: &str = "af01af01af01af01af01af01af01af01";
    const BLUE_PROFILE: &str = "be02be02be02be02be02be02be02be02";

    fn config_with_profile_appearance() -> Config {
        let mut cfg = Config::default();
        cfg.style = "melon-ice".into();
        cfg.home_profiles.insert(
            RED_PROFILE.into(),
            crate::models::HomeAppearance { cover: "campfire".into(), accent: "#994400".into() },
        );
        cfg
    }

    #[tokio::test]
    async fn global_export_omits_profile_appearance_but_keeps_global_theme() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("settings.json");
        let cfg = config_with_profile_appearance();
        write_settings_export(&file, &cfg).await.unwrap();
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(document["format"], "arbuz-launcher-settings");
        assert_eq!(document["version"], 1);
        assert_eq!(document["settings"]["style"], "melon-ice");
        assert!(document["settings"].get("homeProfiles").is_none());
        let ordinary = serde_json::to_value(&cfg).unwrap();
        assert_eq!(ordinary["homeProfiles"][RED_PROFILE]["cover"], "campfire");
    }

    #[test]
    fn global_import_preserves_local_profile_appearance_in_both_formats() {
        let current = config_with_profile_appearance();
        for incoming in [
            json!({ (RED_PROFILE): {"cover":"the-end"}, (BLUE_PROFILE): {"cover":"melon-ice"} }),
            json!({}),
            json!(null),
        ] {
            let raw = json!({"lang":"en","style":"the-end","dark":true,"homeProfiles":incoming});
            for file in [
                raw.clone(),
                json!({"format":"arbuz-launcher-settings","version":1,"settings":raw}),
            ] {
                let restored = read_settings_export(&file.to_string(), &current).unwrap();
                assert_eq!(restored.lang, "en");
                assert_eq!(restored.style, "the-end");
                assert_eq!(restored.home_profiles.len(), 1);
                assert_eq!(restored.home_profiles[RED_PROFILE].cover, "campfire");
                assert_eq!(restored.home_profiles[RED_PROFILE].accent, "#994400");
            }
        }
    }

    #[test]
    fn imports_require_export_metadata_or_legacy_signature() {
        let cur = Config::default();
        for bad in [
            r#"{}"#,
            r#"{"worlds":[]}"#,
            r#"{"lang":"en","style":false,"dark":true}"#,
            r#"{"format":"arbuz-launcher-settings","version":2,"settings":{}}"#,
        ] {
            assert!(read_settings_export(bad, &cur).is_err());
        }
    }

    #[test]
    fn imports_cannot_replace_the_selected_local_java_executable() {
        let local = Config {
            default_java: 21,
            default_java_path: Some("/local/jvm/bin/java".into()),
            ..Config::default()
        };
        let raw = r#"{"lang":"en","style":"flat","dark":true,"defaultJava":17,"defaultJavaPath":"/imported/jvm/bin/java"}"#;
        let imported = read_settings_export(raw, &local).unwrap();
        assert_eq!(imported.default_java_path, local.default_java_path);
        assert_eq!(imported.default_java, 21);

        let without_override = read_settings_export(raw, &Config::default()).unwrap();
        assert!(without_override.default_java_path.is_none());
        assert_eq!(without_override.default_java, 17);
    }

    #[test]
    fn imports_preserve_local_secrets_and_all_shipped_locales() {
        let mut cur = Config::default();
        cur.ai_api_key = "local-fixture".into();
        cur.curseforge_api_key = "cf-fixture".into();
        cur.proxy_pass = "proxy-fixture".into();
        cur.active_account = Some("local-record".into());
        let mut raw = serde_json::to_value(&cur).unwrap();
        raw["activeAccount"] = json!("foreign-record");
        raw["aiApiKey"] = json!("different-fixture");
        raw["proxyPass"] = json!("");
        for lang in ["ar", "az", "fa", "he", "hy", "pt"] {
            raw["lang"] = json!(lang);
            let d = json!({"format":"arbuz-launcher-settings","version":1,"settings":raw});
            let c = read_settings_export(&d.to_string(), &cur).unwrap();
            assert_eq!(c.lang, lang);
            assert_eq!(c.ai_api_key, "local-fixture");
            assert_eq!(c.proxy_pass, "proxy-fixture");
            assert_eq!(c.active_account.as_deref(), Some("local-record"));
            let red = public_config(&c);
            assert_ne!(red.ai_api_key, c.ai_api_key);
            assert_ne!(red.curseforge_api_key, c.curseforge_api_key);
        }
        raw["proxyHost"] = json!("example.invalid");
        raw["aiBaseUrl"] = json!("https://example.invalid/v1");
        let c = read_settings_export(&raw.to_string(), &cur).unwrap();
        assert!(c.ai_api_key.is_empty());
        assert!(c.proxy_pass.is_empty());
    }
}

/// Путь к файлу настроек: абсолютный, без `..`, с расширением `.json`.
fn settings_path(raw: &str) -> Res<std::path::PathBuf> {
    let p = raw.trim();
    if p.is_empty() {
        return err("Не указан файл настроек");
    }
    if p.contains("..") {
        return err("Некорректный путь к файлу настроек");
    }
    let path = std::path::PathBuf::from(p);
    if !path.is_absolute() {
        return err("Укажите полный путь к файлу настроек");
    }
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("json"))
        .unwrap_or(false)
    {
        return err("Файл настроек должен быть .json");
    }
    Ok(path)
}

/// The UI only needs a pack's identity. Keep large ownership receipts on disk
/// and in the plugin hook. This response type must never be written back.
#[derive(serde::Serialize)]
#[serde(transparent)]
pub struct InstanceList(Vec<Instance>);

impl InstanceList {
    fn for_ui(mut list: Vec<Instance>) -> Self {
        for inst in &mut list {
            if let Some(pack) = &mut inst.pack {
                pack.files = Vec::new();
                pack.hashes.clear();
                pack.ownership_recorded = false;
            }
        }
        Self(list)
    }
}

#[tauri::command]
pub async fn list_instances() -> Res<InstanceList> {
    let list = load_instances().await?;
    if crate::plugins::manager::global_enabled() {
        crate::plugins::hook(
            "instance.list",
            serde_json::json!({ "count": list.len(), "instances": &list }),
        );
    }
    Ok(InstanceList::for_ui(list))
}

#[tauri::command]
pub async fn create_instance(
    state: State<'_, AppState>,
    name: String,
    mc_version: Option<String>,
    loader: Loader,
) -> Res<Instance> {
    let mc = match mc_version {
        Some(v) if !v.trim().is_empty() => v,
        _ => latest_release(&state.http).await?,
    };

    let count = load_instances().await?.len();
    let biome = BIOMES[count % BIOMES.len()].to_string();
    let id = Uuid::new_v4().simple().to_string();
    let created = chrono::Utc::now().timestamp();

    let hook = crate::plugins::call_hook(
        "instance.create.before",
        &serde_json::json!({
            "id": id.clone(),
            "name": name.clone(),
            "mcVersion": mc.clone(),
            "loader": loader.label(),
        }),
    );
    if hook
        .iter()
        .any(|r| r.result.get("cancel").and_then(|v| v.as_bool()).unwrap_or(false))
    {
        return err("Создание профиля отменено плагином");
    }

    let instance = Instance {
        id: id.clone(),
        name,
        mc_version: mc.clone(),
        loader,
        loader_version: None,
        biome,
        icon: None,
        icon_preset: None,
        wallpaper: None,
        ram_min_mb: 1024,
        ram_max_mb: 4096,
        java_major: default_java(&mc),
        java_path: None,
        jvm_args: String::new(),
        width: 1280,
        height: 720,
        fullscreen: false,
        playtime_sec: 0,
        playtime_days: std::collections::BTreeMap::new(),
        last_played: None,
        scanner_mode: None,
        created,
        pack: None,
        game_dir: None,
        game_dir_binding: None,
    };

    tokio::fs::create_dir_all(paths::instance_dir(&id)).await?;
    let game_dir = paths::instance_minecraft_dir(&id);
    for sub in ["mods", "config", "saves", "resourcepacks", "shaderpacks", "logs"] {
        tokio::fs::create_dir_all(game_dir.join(sub)).await?;
    }

    store::write_json_atomic(&paths::instance_json(&id), &instance).await?;
    let _ = crate::plugins::call_hook(
        "instance.create.after",
        &serde_json::to_value(&instance).unwrap_or_default(),
    );
    Ok(instance)
}

/// Имя файла иконки профиля: одна безопасная компонента пути.
fn valid_icon_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\'])
        && crate::content::safe_rel(name).is_some()
}

const EDITABLE_INSTANCE_FIELDS: &[&str] = &[
    "name", "mcVersion", "loader", "loaderVersion", "biome", "iconPreset", "wallpaper",
    "ramMinMb", "ramMaxMb", "javaMajor", "javaPath", "jvmArgs", "width", "height",
    "fullscreen", "scannerMode",
];

fn merge_instance_patch(
    instance: &Instance,
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Res<Instance> {
    let mut object = serde_json::to_value(instance)?;
    let fields = object.as_object_mut().ok_or_else(|| AppError::Msg("Некорректный профиль".into()))?;
    for (key, value) in patch {
        if !EDITABLE_INSTANCE_FIELDS.contains(&key.as_str()) {
            return err(format!("Недопустимое поле профиля: {key}"));
        }
        fields.insert(key.clone(), value.clone());
    }
    Ok(serde_json::from_value(object)?)
}

#[tauri::command]
pub async fn update_instance(
    state: State<'_, AppState>,
    id: String,
    patch: serde_json::Map<String, serde_json::Value>,
) -> Res<()> {
    paths::validate_instance_id(&id)?;
    let operation = state.lock_profile_operation(&id).await;
    // Do not recreate a removed profile or overwrite state managed by launch/import.
    let original = store::read_instance(&id).await?;
    let mut instance = merge_instance_patch(&original, &patch)?;
    let hook = crate::plugins::call_hook(
        "instance.update.before",
        &serde_json::to_value(&instance).unwrap_or_default(),
    );
    for r in hook {
        if r.error.is_some() {
            continue;
        }
        if r.result.get("cancel").and_then(|v| v.as_bool()).unwrap_or(false) {
            return err("Изменение профиля отменено плагином");
        }
        if let Some(fields) = r.result.get("instance").and_then(|v| v.as_object()) {
            // Hooks may change settings, but cannot redirect a write or replace
            // runtime-owned metadata from a stale plugin snapshot.
            let editable = fields.iter()
                .filter(|(key, _)| EDITABLE_INSTANCE_FIELDS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            instance = merge_instance_patch(&instance, &editable)?;
        }
    }
    if instance.java_path != original.java_path {
        validate_java_path(instance.java_path.as_deref().unwrap_or("")).await?;
    }
    // Existing imported pins remain usable offline. Only a new pin or a
    // change of target must be validated against that exact loader+MC list.
    let target_changed = instance.loader != original.loader || instance.mc_version != original.mc_version;
    if target_changed && !patch.contains_key("loaderVersion") && instance.loader_version == original.loader_version {
        instance.loader_version = None;
    }
    if instance.loader == Loader::Vanilla {
        instance.loader_version = None;
    } else if target_changed || instance.loader_version != original.loader_version {
        if let Some(pin) = instance.loader_version.as_deref() {
            let options = crate::loaders::versions(&state.http, instance.loader, &instance.mc_version).await?;
            if !crate::loaders::pin_matches(instance.loader, &instance.mc_version, pin, &options) {
                return err("Эта версия загрузчика не поддерживает выбранную версию Minecraft");
            }
        }
    }
    if instance.jvm_args.contains('\0') {
        return err("Недопустимые JVM-аргументы");
    }
    store::write_instance(&instance).await?;
    drop(operation);
    let _ = crate::plugins::call_hook(
        "instance.update.after",
        &serde_json::to_value(&instance).unwrap_or_default(),
    );
    Ok(())
}

/// Своя папка игры: `path = None` — вернуть папку профиля.
#[tauri::command]
pub async fn set_instance_game_dir(state: State<'_, AppState>, id: String, path: Option<String>, fresh_local: Option<bool>) -> Res<Instance> {
    paths::validate_instance_id(&id)?;
    if let Some(msg) = crate::plugins::hook_cancel(
        "instance.game_dir.before",
        serde_json::json!({ "id": id, "path": path }),
    ) {
        return err(&msg);
    }
    let operation = state.lock_profile_operation(&id).await;
    if state.running.lock().await.contains_key(&id) {
        return err("Профиль уже запущен");
    }
    let mut inst = store::read_instance(&id).await?;
    crate::gamedir::switch(&mut inst, path.as_deref(), fresh_local.unwrap_or(false)).await?;
    drop(operation);
    crate::plugins::hook(
        "instance.game_dir.after",
        serde_json::json!({ "id": id, "instance": &inst }),
    );
    Ok(inst)
}

#[tauri::command]
pub async fn delete_instance(state: State<'_, AppState>, id: String) -> Res<Option<String>> {
    paths::validate_instance_id(&id)?;
    let hook = crate::plugins::call_hook("instance.delete.before", &serde_json::json!({ "id": id }));
    if hook
        .iter()
        .any(|r| r.result.get("cancel").and_then(|v| v.as_bool()).unwrap_or(false))
    {
        return err("Удаление профиля отменено плагином");
    }
    let operation = state.lock_profile_operation(&id).await;
    if state.running.lock().await.contains_key(&id) {
        return err("Профиль уже запущен");
    }
    let pending = crate::gamedir::remove_profile_dir(&paths::instance_dir(&id)).await?;
    drop(operation);
    let _ = crate::plugins::call_hook("instance.delete.after", &serde_json::json!({ "id": id, "cleanupPending": pending.is_some() }));
    Ok(pending)
}

enum IconSource {
    File(std::path::PathBuf),
    Download(Vec<u8>),
}

/// Only our documented legacy names and our own generated filenames may be removed.
fn managed_icon(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else { return false; };
    matches!(ext, "png" | "jpg" | "jpeg" | "ico") &&
        (stem == "icon" || stem.strip_prefix("icon-").is_some_and(|s| Uuid::parse_str(s).is_ok()))
}

/// Publish the metadata pointer only after the new private file is complete.
/// Until then the previously selected bytes (including a self-selected source) stay intact.
async fn replace_profile_icon(instance: Instance, input: Option<(IconSource, &str)>) -> Res<Instance> {
    let dir = paths::instance_dir(&instance.id);
    replace_profile_icon_at(&dir, instance, input).await
}

async fn replace_profile_icon_at(dir: &std::path::Path, mut instance: Instance, input: Option<(IconSource, &str)>) -> Res<Instance> {
    use tokio::io::AsyncWriteExt;
    let old = instance.icon.clone();
    if let Some((source, ext)) = input {
        if let (IconSource::File(path), Some(previous)) = (&source, old.as_deref().filter(|n| valid_icon_name(n))) {
            if let (Ok(src), Ok(dst)) = (tokio::fs::canonicalize(path).await, tokio::fs::canonicalize(dir.join(previous)).await) {
                if src == dst { return Ok(instance); }
            }
        }
        let name = format!("icon-{}.{}", Uuid::new_v4(), ext);
        let path = dir.join(&name);
        let mut output = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await?;
        let staged = async {
            match source {
                IconSource::File(src) => {
                    let mut reader = tokio::fs::File::open(src).await?;
                    tokio::io::copy(&mut reader, &mut output).await?;
                }
                IconSource::Download(bytes) => output.write_all(&bytes).await?,
            }
            output.flush().await?;
            output.sync_all().await
        }.await;
        drop(output);
        if let Err(e) = staged {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(e.into());
        }
        instance.icon = Some(name);
    } else {
        instance.icon = None;
    }
    if let Err(e) = store::write_json_atomic(&dir.join("instance.json"), &instance).await {
        if let Some(staged) = &instance.icon { let _ = tokio::fs::remove_file(dir.join(staged)).await; }
        return Err(e);
    }
    if let Some(previous) = old.filter(|n| managed_icon(n)) {
        // Failure here leaves only an unreferenced old file, never a broken live icon.
        let _ = tokio::fs::remove_file(dir.join(previous)).await;
    }
    Ok(instance)
}

#[tauri::command]
pub async fn set_instance_icon(state: State<'_, AppState>, id: String, source_path: String) -> Res<Instance> {
    paths::validate_instance_id(&id)?;
    let src = std::path::PathBuf::from(&source_path);
    if source_path.contains("..") || !src.is_absolute() {
        return err("Некорректный путь к иконке");
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "ico") {
        return err("Поддерживаются только PNG, JPG и ICO");
    }
    match tokio::fs::metadata(&src).await {
        Ok(m) if m.is_file() => {}
        _ => return err("Файл иконки не найден"),
    }

    let operation = state.lock_profile_operation(&id).await;
    let instance = store::read_instance(&id).await?;
    let instance = replace_profile_icon(instance, Some((IconSource::File(src), &ext))).await?;
    drop(operation);
    crate::plugins::hook(
        "instance.icon.after",
        serde_json::json!({ "id": id, "instance": &instance }),
    );
    Ok(instance)
}

#[tauri::command]
pub async fn set_instance_icon_url(state: State<'_, AppState>, id: String, url: String) -> Res<Instance> {
    paths::validate_instance_id(&id)?;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return err("Некорректный адрес иконки");
    }
    let resp = state.http.get(&url).send().await?;
    let bytes = resp.error_for_status()?.bytes().await?;
    if bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
        return err("Иконка слишком большая");
    }
    let operation = state.lock_profile_operation(&id).await;
    let instance = store::read_instance(&id).await?;
    let instance = replace_profile_icon(instance, Some((IconSource::Download(bytes.to_vec()), "png"))).await?;
    drop(operation);
    crate::plugins::hook(
        "instance.icon.after",
        serde_json::json!({ "id": id, "instance": &instance, "url": url }),
    );
    Ok(instance)
}

#[tauri::command]
pub async fn clear_instance_icon(state: State<'_, AppState>, id: String) -> Res<Instance> {
    paths::validate_instance_id(&id)?;
    let operation = state.lock_profile_operation(&id).await;
    let instance = store::read_instance(&id).await?;
    let instance = replace_profile_icon(instance, None).await?;
    drop(operation);
    crate::plugins::hook(
        "instance.icon.after",
        serde_json::json!({ "id": id, "instance": &instance, "cleared": true }),
    );
    Ok(instance)
}

#[tauri::command]
pub async fn open_instance_folder(app: AppHandle, id: String) -> Res<()> {
    paths::validate_instance_id(&id)?;
    let dir = paths::instance_minecraft_dir(&id);
    tokio::fs::create_dir_all(&dir).await?;
    crate::plugins::hook(
        "instance.folder.open",
        serde_json::json!({ "id": id, "path": dir.to_string_lossy() }),
    );
    open_path(&app, &dir)?;
    Ok(())
}

/// Консоль игры из `logs/latest.log` — её видно даже после перезапуска
/// лаунчера, когда живых строк в памяти уже нет.
#[tauri::command]
pub async fn read_game_log(id: String, tail: Option<usize>) -> Res<Vec<String>> {
    paths::validate_instance_id(&id)?;
    let path = paths::instance_minecraft_dir(&id).join("logs").join("latest.log");
    let limit = tail.unwrap_or(1200).clamp(50, 5000);
    let out = match tokio::task::spawn_blocking(move || log_tail(&path, limit)).await? {
        Ok(lines) => lines,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    crate::plugins::hook(
        "game.log.read",
        serde_json::json!({ "id": id, "lines": out.len() }),
    );
    Ok(out)
}

fn log_tail(path: &std::path::Path, limit: usize) -> std::io::Result<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    const MAX_BYTES: u64 = 512 * 1024;
    let size = file.metadata()?.len();
    let offset = size.saturating_sub(MAX_BYTES);
    // Include a preceding byte to distinguish a full first line from a fragment.
    if offset > 1 { file.seek(SeekFrom::Start(offset - 1))?; }
    let mut bytes = Vec::with_capacity(size.min(MAX_BYTES + 1) as usize);
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    let start = if offset == 0 { 0 } else {
        bytes.iter().position(|&b| b == b'\n').map_or(bytes.len(), |i| i + 1)
    };
    let text = String::from_utf8_lossy(&bytes[start..]);
    let mut out: Vec<String> = text.lines().rev().take(limit)
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect();
    out.reverse();
    Ok(out)
}

/// Открывает папку `logs` профиля.
#[tauri::command]
pub async fn open_logs_folder(app: AppHandle, id: String) -> Res<()> {
    paths::validate_instance_id(&id)?;
    let dir = paths::instance_minecraft_dir(&id).join("logs");
    tokio::fs::create_dir_all(&dir).await?;
    crate::plugins::hook(
        "game.logs.open",
        serde_json::json!({ "id": id, "path": dir.to_string_lossy() }),
    );
    open_path(&app, &dir)?;
    Ok(())
}

#[tauri::command]
pub fn get_system_ram_mb() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.total_memory() / 1024 / 1024
}

#[cfg(test)]
mod profile_patch_tests {
    use super::*;
    #[test]
    fn profile_list_sorts_valid_ids_and_keeps_pack_receipts_out_of_the_ui_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(load_instances_at(&root.join("missing")).unwrap().is_empty());
        let a = "a".repeat(32);
        let b = "b".repeat(32);
        let c = "c".repeat(32);
        for (folder, id, created) in [(&a, &a, 2), (&b, &b, 1), (&c, &a, 3)] {
            let path = root.join(folder);
            std::fs::create_dir(&path).unwrap();
            let item = serde_json::json!({
                "id": id, "name":"Test", "mcVersion":"1.21.1", "loader":"vanilla",
                "biome":"plains", "ramMinMb":512, "ramMaxMb":2048, "javaMajor":21,
                "jvmArgs":"", "width":960, "height":600, "fullscreen":false, "playtimeSec":0,
                "playtimeDays":{}, "created":created,
                "pack":{"source":"modrinth","projectId":"project","versionId":"v1","versionName":"One",
                    "files":["mods/fixture.jar"],"ownershipRecorded":true,"hashes":{"mods/fixture.jar":"abc"}}
            });
            std::fs::write(path.join("instance.json"), item.to_string()).unwrap();
        }
        let broken = root.join("d".repeat(32));
        std::fs::create_dir(&broken).unwrap();
        std::fs::write(broken.join("instance.json"), "{").unwrap();
        let list = load_instances_at(root).unwrap();
        let ui = serde_json::to_value(InstanceList::for_ui(list)).unwrap();
        assert_eq!(ui.as_array().unwrap().len(), 2);
        assert_eq!(ui[0]["id"], b);
        assert_eq!(ui[1]["id"], a);
        assert_eq!(ui[1]["pack"]["versionName"], "One");
        assert!(!ui.to_string().contains("fixture.jar"));
        let reloaded = load_instances_at(root).unwrap();
        let original = reloaded[0].pack.as_ref().unwrap();
        assert!(original.ownership_recorded);
        assert_eq!(original.files, ["mods/fixture.jar"]);
        assert_eq!(original.hashes["mods/fixture.jar"], "abc");
    }

    #[tokio::test]
    async fn replacing_a_profile_icon_preserves_its_source_and_previous_bytes_on_failure() {
        let id = Uuid::new_v4().simple().to_string();
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let current: Instance = serde_json::from_value(serde_json::json!({
            "id": id, "name":"Test", "mcVersion":"1.21.1", "loader":"vanilla",
            "loaderVersion":null, "biome":"plains", "icon":"icon.png", "ramMinMb":512,
            "ramMaxMb":2048, "javaMajor":21, "javaPath":null, "jvmArgs":"",
            "width":960, "height":600, "fullscreen":false, "playtimeSec":0, "playtimeDays":{}, "created":1
        })).unwrap();
        store::write_json_atomic(&dir.join("instance.json"), &current).await.unwrap();
        let old = dir.join("icon.png");
        tokio::fs::write(&old,b"original icon").await.unwrap();
        let input = |p| Some((IconSource::File(p), "png"));
        let same = replace_profile_icon_at(dir, current.clone(), input(old.clone())).await.unwrap();
        assert_eq!(same.icon, current.icon);
        assert!(replace_profile_icon_at(dir, current.clone(), input(dir.join("missing.png"))).await.is_err());
        assert_eq!(tokio::fs::read(&old).await.unwrap(), b"original icon");

        let path = dir.join("instance.json");
        let saved = tokio::fs::read(&path).await.unwrap();
        tokio::fs::remove_file(&path).await.unwrap();
        tokio::fs::create_dir(&path).await.unwrap(); // inject a genuine metadata-commit failure
        assert!(replace_profile_icon_at(dir, current.clone(), Some((IconSource::Download(b"unused".to_vec()), "png"))).await.is_err());
        assert!(replace_profile_icon_at(dir, current.clone(), None).await.is_err());
        assert_eq!(tokio::fs::read(&old).await.unwrap(), b"original icon");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(),2); // no failed stage left behind
        tokio::fs::remove_dir(&path).await.unwrap();
        tokio::fs::write(&path,saved).await.unwrap();
        let src = dir.join("user.png");
        tokio::fs::write(&src,b"new icon").await.unwrap();
        let next = replace_profile_icon_at(dir, current, input(src.clone())).await.unwrap();
        let file = next.icon.as_ref().unwrap();
        let saved: Instance = serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
        assert_eq!(saved.icon.as_ref(), Some(file));
        assert_eq!(tokio::fs::read(dir.join(file)).await.unwrap(), b"new icon");
        assert_eq!(tokio::fs::read(&src).await.unwrap(), b"new icon");
        assert!(!old.exists());
        let next = replace_profile_icon_at(dir, next, None).await.unwrap();
        assert_eq!(next.icon,None);
        assert!(src.exists());
    }

    #[test]
    fn normal_edit_keeps_runtime_metadata_and_refuses_managed_keys() {
        let saved: Instance = serde_json::from_value(serde_json::json!({
            "id": "p", "name": "Original", "mcVersion": "1.21.1", "loader": "vanilla",
            "loaderVersion": null, "biome": "plains", "icon": null, "ramMinMb": 512,
            "ramMaxMb": 2048, "javaMajor": 21, "javaPath": null, "jvmArgs": "",
            "width": 960, "height": 600, "fullscreen": false, "playtimeSec": 222,
            "playtimeDays": {}, "lastPlayed": 27, "created": 3, "gameDir": "/latest",
            "pack": {"source": "modrinth", "projectId": "p", "versionId": "v2", "versionName": "2"}
        })).unwrap();
        let rename = serde_json::json!({"name": "Edited"});
        let next = merge_instance_patch(&saved, rename.as_object().unwrap()).unwrap();
        assert_eq!(next.name, "Edited");
        assert_eq!(next.playtime_sec, 222);
        assert_eq!(next.last_played, Some(27));
        assert_eq!(next.game_dir.as_deref(), Some("/latest"));
        assert_eq!(next.pack.unwrap().version_id, "v2");
        for key in ["id", "gameDir", "pack", "playtimeSec", "lastPlayed"] {
            let mut denied = serde_json::Map::new();
            denied.insert(key.into(), serde_json::Value::Null);
            assert!(merge_instance_patch(&saved, &denied).is_err());
        }
    }
}

#[cfg(test)]
mod profile_log_tests {
    use super::*;
    #[test]
    fn bounded_tail_keeps_blank_lines_and_final_unterminated_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latest.log");
        std::fs::write(&path, b"").unwrap();
        assert!(log_tail(&path, 3).unwrap().is_empty());
        std::fs::write(&path, b"skip\r\nfirst\r\n\r\nlast\xff").unwrap();
        assert_eq!(log_tail(&path, 3).unwrap(), ["first", "", "last�"]);
        std::fs::write(&path, b"skip\nfirst\n\nlast\n").unwrap();
        assert_eq!(log_tail(&path, 3).unwrap(), ["first", "", "last"]);
    }

    #[tokio::test]
    async fn command_reads_last_line_after_split_unicode() {
        let id=uuid::Uuid::new_v4().simple().to_string();
        let dir=paths::instance_minecraft_dir(&id).join("logs");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        // 9-byte suffix makes the cutoff land in the middle of Ж.
        let mut bytes="Ж".repeat(262_144).into_bytes();
        bytes.extend_from_slice("\nfinish!\n".as_bytes());
        tokio::fs::write(dir.join("latest.log"),bytes).await.unwrap();
        assert_eq!(read_game_log(id.clone(),None).await.unwrap(),vec!["finish!"]);
        tokio::fs::remove_dir_all(paths::instance_dir(&id)).await.unwrap();
    }
}
