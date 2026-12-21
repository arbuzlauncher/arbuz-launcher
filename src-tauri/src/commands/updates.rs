use super::*;

// ---------------------------------------------------------------------------
// Обновление лаунчера
// ---------------------------------------------------------------------------

/// Есть ли на GitHub более новый релиз лаунчера.
#[tauri::command]
pub async fn check_launcher_update(
    state: State<'_, AppState>,
) -> Res<Option<crate::updates::LauncherUpdate>> {
    crate::plugins::hook("launcher.update.check.before", serde_json::json!({}));
    let upd = crate::updates::check(&state).await?;
    crate::plugins::hook(
        "launcher.update.check.after",
        serde_json::json!({ "update": &upd }),
    );
    Ok(upd)
}

/// Скачивает обновление лаунчера и возвращает путь к файлу.
#[tauri::command]
pub async fn launcher_update_download(
    app: AppHandle,
    state: State<'_, AppState>,
    expected_version: String,
    expected_download: String,
) -> Res<Option<String>> {
    crate::plugins::hook("launcher.update.download.before", serde_json::json!({}));
    if !state.running.lock().await.is_empty() {
        return crate::error::err("Закройте Minecraft и дождитесь завершения запуска перед обновлением");
    }
    // A changed/stale offer is an expected result, not a local download error.
    // The renderer rechecks and replaces the dialog rather than retrying it.
    let Some(upd) = crate::updates::check(&state).await?.filter(|upd| {
        upd.auto_install && expected_version == upd.version && expected_download == upd.download
    }) else {
        return Ok(None);
    };
    let path = crate::updates::download(&state, &app, &upd).await?;
    crate::plugins::hook(
        "launcher.update.download.after",
        serde_json::json!({ "path": path, "update": &upd }),
    );
    Ok(Some(path.to_string_lossy().to_string()))
}

/// Устанавливает скачанное обновление и перезапускает лаунчер.
#[tauri::command]
pub async fn launcher_update_install(app: AppHandle, state: State<'_, AppState>, path: String) -> Res<()> {
    // Registration of a game and transition to restart use the same lock.
    // Keep the reservation until exit, including if exit is asynchronous.
    let reservations = state.running.lock().await;
    let reservation = state.update_gate.reserve(reservations.is_empty())
        .ok_or_else(|| AppError::Msg("Дождитесь завершения игры или текущего обновления".into()))?;
    drop(reservations);
    crate::plugins::hook(
        "launcher.update.install.before",
        serde_json::json!({ "path": path }),
    );
    crate::updates::install_and_restart(&app, std::path::Path::new(&path)).await?;
    reservation.commit();
    crate::plugins::hook(
        "launcher.update.install.after",
        serde_json::json!({ "path": path }),
    );
    Ok(())
}

/// Local helper failure, shown on next UI mount even when update checks are off.
#[tauri::command]
pub fn launcher_update_error() -> Res<Option<String>> {
    crate::updates::last_error(&crate::paths::updates_dir())
}

#[tauri::command]
pub fn launcher_update_dismiss_error() -> Res<()> {
    match std::fs::remove_file(crate::paths::updates_dir().join("last-apply-error.txt")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

#[tauri::command]
pub fn launcher_update_ui_ready() -> Res<()> {
    #[cfg(target_os = "linux")]
    crate::updates::confirm_appimage_ready()?;
    #[cfg(windows)]
    crate::updates::confirm_windows_ready()?;
    Ok(())
}
