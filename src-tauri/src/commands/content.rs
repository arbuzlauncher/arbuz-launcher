use super::*;

// ---------------------------------------------------------------------------
// ЭТАП 6: контент и миры
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn empty_content_profiles(ids: Vec<String>) -> Res<Vec<String>> {
    for id in &ids {
        paths::validate_instance_id(id)?;
    }
    Ok(tokio::task::spawn_blocking(move || {
        ids.into_iter().filter(|id| {
            matches!(crate::content::is_empty_profile(&paths::instance_minecraft_dir(id)), Ok(true))
        }).collect()
    }).await?)
}

#[tauri::command]
pub async fn enabled_mod_count(id: String) -> Res<usize> {
    paths::validate_instance_id(&id)?;
    let game = paths::instance_minecraft_dir(&id);
    Ok(tokio::task::spawn_blocking(move || crate::content::enabled_mod_count(&game)).await??)
}

#[tauri::command]
pub async fn installed_datapack_worlds(
    id: String, source: String, project_id: String,
) -> Res<std::collections::BTreeSet<String>> {
    paths::validate_instance_id(&id)?;
    let game = paths::instance_minecraft_dir(&id);
    let meta = crate::content::read_content_meta(&id).await;
    Ok(tokio::task::spawn_blocking(move || {
        crate::content::installed_datapack_worlds(&game, &meta, &source, &project_id)
    }).await?)
}

#[tauri::command]
pub async fn list_content(
    state: State<'_, AppState>,
    id: String,
    defer_icons: Option<bool>,
) -> Res<Vec<crate::content::ContentItem>> {
    paths::validate_instance_id(&id)?;
    let mut items = crate::content::list(&id).await?;
    if !defer_icons.unwrap_or(false) {
        crate::catalog::fill_icons(&state.http, &mut items).await;
    }
    crate::plugins::hook(
        "content.list",
        serde_json::json!({ "id": id, "count": items.len() }),
    );
    Ok(items)
}

#[tauri::command]
pub async fn content_project_icons(
    state: State<'_, AppState>, ids: Vec<String>,
) -> Res<std::collections::HashMap<String, String>> {
    if ids.len() > crate::catalog::modrinth::ICON_BATCH {
        return err("Слишком много иконок в одном запросе");
    }
    Ok(crate::catalog::modrinth::project_icons(&state.http, &ids).await)
}

async fn lock_content(
    state: &AppState, id: &str,
) -> Res<tokio::sync::OwnedMutexGuard<()>> {
    paths::validate_instance_id(id)?;
    let guard = state.lock_profile_operation(id).await;
    if state.running.lock().await.contains_key(id) {
        return err("Завершите игру перед изменением контента");
    }
    store::read_instance(id).await?;
    crate::content::transaction::require_ready(&paths::instance_minecraft_dir(id))?;
    Ok(guard)
}

#[tauri::command]
pub async fn toggle_content(state: State<'_, AppState>, id: String, file: String, enabled: bool) -> Res<()> {
    let _operation = lock_content(&state, &id).await?;
    crate::plugins::hook(
        "content.toggle.before",
        serde_json::json!({ "id": id, "file": file, "enabled": enabled }),
    );
    crate::content::toggle(&id, &file, enabled).await?;
    crate::plugins::hook(
        "content.toggle.after",
        serde_json::json!({ "id": id, "file": file, "enabled": enabled }),
    );
    Ok(())
}

#[tauri::command]
pub async fn remove_content(state: State<'_, AppState>, id: String, file: String, enabled: Option<bool>) -> Res<()> {
    let _operation = lock_content(&state, &id).await?;
    if let Some(msg) = crate::plugins::hook_cancel(
        "content.remove.before",
        serde_json::json!({ "id": id, "file": file, "enabled": enabled }),
    ) {
        return err(&msg);
    }
    crate::content::remove(&id, &file, enabled).await?;
    crate::plugins::hook(
        "content.remove.after",
        serde_json::json!({ "id": id, "file": file, "enabled": enabled }),
    );
    Ok(())
}

/// Помечает файл контента как изолируемый (или снимает пометку).
#[tauri::command]
pub async fn toggle_isolation(state: State<'_, AppState>, id: String, file: String, isolated: bool) -> Res<()> {
    let _operation = lock_content(&state, &id).await?;
    crate::plugins::hook(
        "content.isolation.before",
        serde_json::json!({ "id": id, "file": file, "isolated": isolated }),
    );
    crate::content::set_isolated(&id, &file, isolated).await?;
    crate::plugins::hook(
        "content.isolation.after",
        serde_json::json!({ "id": id, "file": file, "isolated": isolated }),
    );
    Ok(())
}

#[tauri::command]
pub async fn list_worlds(id: String) -> Res<Vec<crate::content::World>> {
    paths::validate_instance_id(&id)?;
    let list = crate::content::worlds(&id).await?;
    crate::plugins::hook(
        "world.list",
        serde_json::json!({ "id": id, "count": list.len() }),
    );
    Ok(list)
}

#[tauri::command]
pub async fn list_screenshots(id: String) -> Res<Vec<crate::content::Shot>> {
    paths::validate_instance_id(&id)?;
    let list = crate::content::screenshots(&id).await?;
    crate::plugins::hook(
        "screenshot.list",
        serde_json::json!({ "id": id, "count": list.len() }),
    );
    Ok(list)
}

/// Открывает папку `screenshots` профиля (создаёт её при необходимости).
#[tauri::command]
pub async fn open_screenshots_folder(app: AppHandle, id: String) -> Res<()> {
    paths::validate_instance_id(&id)?;
    let dir = paths::instance_minecraft_dir(&id).join("screenshots");
    tokio::fs::create_dir_all(&dir).await?;
    crate::plugins::hook(
        "screenshot.folder.open",
        serde_json::json!({ "id": id, "path": dir.to_string_lossy() }),
    );
    open_path(&app, &dir)?;
    Ok(())
}

/// Открывает один скриншот системным просмотрщиком.
#[tauri::command]
pub async fn open_screenshot(app: AppHandle, id: String, file: String) -> Res<()> {
    paths::validate_instance_id(&id)?;
    if file.is_empty() || file.contains(['/', '\\', ':']) || file.contains("..") {
        return err("Некорректное имя файла");
    }
    let path = paths::instance_minecraft_dir(&id).join("screenshots").join(&file);
    if tokio::fs::metadata(&path).await.is_err() {
        return err("Скриншот не найден");
    }
    crate::plugins::hook(
        "screenshot.open",
        serde_json::json!({ "id": id, "file": file }),
    );
    open_path(&app, &path)?;
    Ok(())
}
