mod accounts;
mod accelerator;
mod ai;
mod archive;
mod benchmark;
mod builder;
mod catalog;
mod commands;
mod content;
mod crash;
mod error;
mod ftb;
mod gamedir;
mod http;
mod java;
mod loaders;
mod logs;
mod modrinth_app;
mod mojang;
mod models;
mod modlists;
mod net;
mod tunnel;
mod news;
mod packs;
mod paths;
mod plugins;
mod plugins_api;
mod prism;
mod sandbox;
mod servers;
mod scanner;
mod serverpack;
mod mc_visual;
mod themes;
mod sync;
mod skins;
mod state;
mod store;
mod studio;
mod update_gate;
mod updates;
mod winproc;

use state::AppState;

/// Трей действительно создан. Если на Linux нет appindicator, прятать окно
/// нельзя: иконки не будет и лаунчер не вернуть — закрываемся по-настоящему.
static TRAY_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Renderer settings are debounced; native close and tray quit use the same
// acknowledgement as the on-screen Close action before ending the process.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
static EXIT_FLUSH_READY: AtomicBool = AtomicBool::new(false);
static EXIT_FLUSH_SEQ: AtomicU64 = AtomicU64::new(1);
static EXIT_FLUSH_PENDING: AtomicU64 = AtomicU64::new(0);

fn request_launcher_exit(app: &tauri::AppHandle) {
    use tauri::Emitter;
    if !EXIT_FLUSH_READY.load(Ordering::Acquire) {
        // The renderer has not enabled the settings UI yet.
        app.exit(0);
        return;
    }
    let ticket = EXIT_FLUSH_SEQ.fetch_add(1, Ordering::Relaxed);
    if EXIT_FLUSH_PENDING.compare_exchange(0, ticket, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    if app.emit("launcher-before-exit", ticket).is_err() {
        EXIT_FLUSH_PENDING.store(0, Ordering::Release);
        show_main(app);
        return;
    }
    // A renderer interruption does not discard unsaved data or prevent future attempts.
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        let _ = EXIT_FLUSH_PENDING.compare_exchange(ticket, 0, Ordering::AcqRel, Ordering::Acquire);
    });
}

#[tauri::command]
fn launcher_exit_flush_ready() {
    EXIT_FLUSH_READY.store(true, Ordering::Release);
}

#[tauri::command]
fn launcher_exit_flush_result(app: tauri::AppHandle, ticket: u64, saved: bool) {
    if ticket == 0 || EXIT_FLUSH_PENDING.compare_exchange(ticket, 0, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    if saved {
        app.exit(0);
    } else {
        show_main(&app);
    }
}

// An explicit relocated data path may be temporarily offline. No startup
// service is allowed to create a fresh tree there. A successful config retry
// can start services against the reconnected data without relaunching.
fn start_storage_services(app: &tauri::AppHandle) {
    use tauri::Manager;
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.load(Ordering::Acquire) || paths::prepare_data_root().is_err()
        || STARTED.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err()
    {
        return;
    }
    let root = paths::root();
    let _ = app.asset_protocol_scope().allow_directory(&root, true);
    tauri::async_runtime::spawn_blocking(|| {
        updates::prune_stale_downloads(&paths::updates_dir());
        #[cfg(target_os = "linux")]
        updates::prune_stale_appimage_attempts(&paths::updates_dir());
        http::prune_stale_game_downloads();
    });
    let plugin_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = plugin_app.state::<AppState>();
        let enabled = state.config.lock().await.plugins_enabled;
        crate::plugins::manager::start(enabled);
    });
    crate::scanner::fractureiser::startup_scan(app.clone());
}

/// Показывает главное окно (из трея или по клику по иконке).
fn show_main(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Configure the shipped interpreter before any plugin calls into PyO3.
fn setup_python_home(allow_external: bool) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("python-runtime"));
            #[cfg(target_os = "linux")]
            candidates.push(dir.join("../lib/Arbuz Launcher/python-runtime"));
            #[cfg(target_os = "macos")]
            if let Some(version) = option_env!("ARBUZ_BUNDLE_PYTHON_VER") {
                candidates.push(dir.join("../Frameworks/Python.framework/Versions").join(version));
            }
            candidates.push(dir.to_path_buf());
        }
    }
    if allow_external { candidates.push(paths::python_dir()); }
    for dir in candidates {
        let zip = dir.join("python312.zip");
        let unpacked = option_env!("ARBUZ_BUNDLE_PYTHON_VER").is_some_and(|version| {
            dir.join("lib").join(format!("python{version}")).join("encodings/__init__.py").is_file()
        });
        if zip.is_file() || dir.join("Lib/encodings/__init__.py").is_file() || unpacked {
            let dir = dir.canonicalize().unwrap_or(dir);
            std::env::set_var("PYTHONHOME", &dir);
            std::env::set_var("PYTHONNOUSERSITE", "1");
            std::env::remove_var("PYTHONPATH");
            #[cfg(windows)]
            if zip.is_file() {
                let plain_zip = dir.join("python312.zip");
                if let Ok(paths) = std::env::join_paths([&plain_zip, &dir]) {
                    std::env::set_var("PYTHONPATH", paths);
                }
            }
            return Some(dir);
        }
    }
    None
}

pub fn run() {
    let smoke = std::env::args_os().skip(1).any(|arg| arg == "--packaging-smoke-test");
    let appimage_probe = cfg!(target_os = "linux")
        && std::env::args_os().skip(1).any(|arg| arg == "--appimage-update-probe");
    let web_smoke = appimage_probe || (cfg!(windows)
        && std::env::args_os().skip(1).any(|arg| arg == "--webview-smoke-test"));
    let python_home = setup_python_home(!(smoke || web_smoke));
    // CI calls the freshly packaged entry point without opening a WebView,
    // creating user data, accessing a network or executing a launcher plugin.
    if smoke {
        let ok = python_home.is_some() && pyo3::Python::with_gil(|py| {
            ["encodings", "json", "zipfile", "socket", "ssl", "ctypes"]
                .iter()
                .all(|module| py.import(*module).is_ok())
        });
        std::process::exit(if ok { 0 } else { 1 });
    }
    let context = tauri::generate_context!();
    #[cfg(any(windows, target_os = "linux"))]
    if web_smoke {
        // A real local renderer, without game/provider plugins or user data.
        // On Linux the updater additionally checks the versioned sentinel:
        // an old binary ignoring the new flag must never count as ready.
        let mut context = context;
        context.config_mut().app.windows.clear();
        let result = tauri::Builder::default()
            .setup(move |app| {
                use tauri::Manager;
                tauri::WebviewWindowBuilder::new(app, "smoke", tauri::WebviewUrl::App("webview-smoke.html".into()))
                    .visible(false)
                    .on_document_title_changed(move |window, title| {
                        if title == "Arbuz runtime ready" {
                            if appimage_probe { println!("ARBUZ_APPIMAGE_PROBE_READY_1"); }
                            window.app_handle().exit(0);
                        }
                    })
                    .build()?;
                Ok(())
            })
            .run(context);
        if result.is_err() { std::process::exit(1); }
        return;
    }
    tauri::Builder::default()
        // Должен быть первым плагином: второй запуск не создаёт окно,
        // а поднимает уже работающий лаунчер.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::new())
        .setup(|app| {
            use tauri::Manager;

            // Закрытие окна прячет лаунчер в трей (если так включено в настройках).
            if let Some(win) = app.get_webview_window("main") {
                let handle = app.handle().clone();
                win.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let handle = handle.clone();
                        tauri::async_runtime::spawn(async move {
                            let to_tray = {
                                let state = handle.state::<AppState>();
                                let cfg = state.config.lock().await;
                                cfg.close_to_tray
                            };
                            if to_tray && TRAY_OK.load(std::sync::atomic::Ordering::Relaxed) {
                                if let Some(w) = handle.get_webview_window("main") {
                                    let _ = w.hide();
                                }
                            } else {
                                request_launcher_exit(&handle);
                            }
                        });
                    }
                });
            }

            // Иконка в трее: открыть, скрыть, выйти. Ошибка трея не должна
            // мешать запуску лаунчера — без иконки он просто работает как раньше.
            let tray_result = (|| -> tauri::Result<()> {
                use tauri::menu::{Menu, MenuItem};
                use tauri::tray::TrayIconBuilder;
                let show = MenuItem::with_id(app, "show", "Открыть", true, None::<&str>)?;
                let hide = MenuItem::with_id(app, "hide", "Скрыть", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "Выход", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&show, &hide, &quit])?;
                let mut tray = TrayIconBuilder::with_id("main")
                    .tooltip("Arbuz Launcher")
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, ev| match ev.id.as_ref() {
                        "show" => show_main(app),
                        "hide" => {
                            if let Some(w) = app.get_webview_window("main") {
                                let _ = w.hide();
                            }
                        }
                        "quit" => request_launcher_exit(app),
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            show_main(tray.app_handle());
                        }
                    });
                if let Some(icon) = app.default_window_icon() {
                    tray = tray.icon(icon.clone());
                }
                tray.build(app)?;
                Ok(())
            })();
            // Ошибка трея не должна мешать запуску: без иконки лаунчер
            // работает как раньше, но тогда закрытие окна завершает процесс,
            // а не прячет его в несуществующий трей.
            if tray_result.is_ok() {
                TRAY_OK.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::plugins::runtime::set_app(app.handle().clone());
            start_storage_services(app.handle());

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            launcher_exit_flush_ready,
            launcher_exit_flush_result,
            commands::get_config,
            commands::set_config,
            commands::export_settings,
            commands::import_settings,
            commands::list_instances,
            commands::create_instance,
            commands::update_instance,
            commands::delete_instance,
            commands::set_instance_game_dir,
            commands::set_instance_icon,
            commands::set_instance_icon_url,
            commands::clear_instance_icon,
            commands::open_instance_folder,
            commands::read_game_log,
            commands::open_logs_folder,
            commands::get_system_ram_mb,
            commands::list_mc_versions,
            commands::add_custom_version,
            commands::remove_custom_version,
            commands::list_loader_versions,
            commands::detect_javas,
            commands::account_status,
            commands::catalog_project,
            commands::install_java,
            commands::list_accounts,
            commands::offline_add,
            commands::set_active_account,
            commands::remove_account,
            commands::ely_login,
            commands::little_login,
            commands::ms_begin,
            commands::ms_poll,
            commands::ms_cancel,
            commands::launch_instance,
            commands::stop_instance,
            commands::empty_content_profiles,
            commands::enabled_mod_count,
            commands::installed_datapack_worlds,
            commands::list_content,
            commands::content_project_icons,
            commands::toggle_content,
            commands::toggle_isolation,
            commands::remove_content,
            commands::list_worlds,
            commands::list_screenshots,
            commands::open_screenshots_folder,
            commands::open_screenshot,
            commands::search_catalog,
            commands::install_catalog_item,
            commands::check_updates,
            commands::ai_dependency_plan,
            commands::apply_updates,
            commands::install_modpack,
            commands::list_modpack_versions,
            commands::pack_update,
            commands::apply_pack_update,
            commands::import_pack,
            commands::import_prism_instance,
            commands::list_modrinth_profiles,
            commands::import_modrinth_profile,
            commands::diagnose_crash,
            commands::open_crash_reports,
            commands::ai_diagnose_crash,
            commands::ai_pack_plan,
            commands::ai_models,
            commands::ai_test,
            commands::pack_info,
            commands::save_pack_info,
            commands::pack_configs,
            commands::read_pack_config,
            commands::save_pack_config,
            commands::restore_pack_config,
            commands::pack_config_history,
            commands::pack_config_version,
            commands::pack_config_diff,
            commands::validate_pack_config,
            commands::validate_pack,
            commands::analyze_conflicts,
            commands::analyze_logs,
            commands::log_journal,
            commands::log_support_report,
            commands::log_support_snapshot,
            commands::log_save_report,
            commands::log_rules,
            commands::log_update_rules,
            commands::log_apply_fix,
            commands::export_pack,
            commands::open_pack_configs,
            commands::modlists_list,
            commands::modlist_save,
            commands::modlist_delete,
            commands::modlist_install,
            commands::build_server_pack,
            commands::account_skin,
            commands::get_news,
            commands::open_data_folder,
            commands::data_dir,
            commands::set_home_wallpaper,
            commands::clear_home_wallpaper,
            commands::lan_port,
            commands::net_share,
            commands::net_unshare,
            commands::net_active,
            commands::p2p_host,
            commands::p2p_room,
            commands::p2p_join,
            commands::p2p_stop,
            commands::p2p_active,
            commands::p2p_room_state,
            commands::p2p_kick,
            commands::p2p_admin,
            commands::p2p_new_code,
            commands::p2p_notice,
            commands::check_launcher_update,
            commands::scan_mods,
            commands::scanner_allow_mod,
            commands::scanner_quarantine,
            commands::scanner_quarantine_restore,
            commands::scanner_quarantine_delete,
            commands::ai_scan_note,
            commands::sync_master_options,
            commands::find_class_owner,
            commands::servers_catalog,
            commands::server_ping,
            commands::servers_dat_list,
            commands::servers_dat_add,
            commands::pinned_servers,
            commands::pin_server,
            commands::game_monitor,
            commands::benchmark_start,
            commands::benchmark_cancel,
            commands::benchmark_list,
            plugins_api::plugins_list,
            plugins_api::plugin_inspect,
            plugins_api::plugin_install,
            plugins_api::plugin_uninstall,
            plugins_api::plugin_set_enabled,
            plugins_api::plugin_reload,
            plugins_api::plugin_open_folder,
            plugins_api::plugin_open_libs,
            plugins_api::plugin_panels,
            plugins_api::plugin_sidebar,
            plugins_api::plugin_logs,
            plugins_api::plugin_logs_clear,
            plugins_api::plugin_storage_get,
            plugins_api::plugin_storage_set,
            plugins_api::plugin_storage_all,
            plugins_api::plugin_config_get,
            plugins_api::plugin_config_set,
            plugins_api::plugin_ui_slot,
            plugins_api::plugin_ui_element,
            plugins_api::plugin_sources,
            plugins_api::plugin_commands,
            plugins_api::plugin_auth_providers,
            plugins_api::plugin_auth_login,
            plugins_api::plugin_panel_render,
            plugins_api::plugin_panel_event,
            plugins_api::plugin_run_command,
            plugins_api::plugin_catalog_search,
            plugins_api::plugin_visual,
            plugins_api::themes_list,
            plugins_api::theme_load,
            plugins_api::theme_install,
            plugins_api::theme_remove,
            plugins_api::theme_open_folder,
            plugins_api::theme_export,
            commands::launcher_update_download,
            commands::launcher_update_install,
            commands::launcher_update_ui_ready,
            commands::launcher_update_error,
            commands::launcher_update_dismiss_error,
        ])
        .build(context)
        .expect("error while building tauri application")
        .run(|_app, event| {
            if let tauri::RunEvent::Exit = event {
                let _ = crate::plugins::call_hook("launcher.exit", &serde_json::json!({}));
            }
        });
}
