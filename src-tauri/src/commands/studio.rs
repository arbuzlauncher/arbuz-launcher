use super::*;

// ---------------------------------------------------------------------------
// Редактор сборки: манифест, конфиги, проверка, экспорт
// ---------------------------------------------------------------------------

/// Манифест и статистика сборки.
#[tauri::command]
pub async fn pack_info(id: String) -> Res<crate::studio::PackInfo> {
    crate::plugins::hook("pack.info.before", serde_json::json!({ "id": id }));
    let info = crate::studio::info(&id).await?;
    crate::plugins::hook(
        "pack.info.after",
        serde_json::json!({ "id": id, "info": &info }),
    );
    Ok(info)
}

/// Сохраняет имя, версию, автора и описание сборки.
#[tauri::command]
pub async fn save_pack_info(
    id: String,
    manifest: crate::studio::PackManifest,
) -> Res<crate::studio::PackInfo> {
    if let Some(msg) = crate::plugins::hook_cancel(
        "pack.info.save.before",
        serde_json::json!({ "id": id, "manifest": &manifest }),
    ) {
        return err(&msg);
    }
    let info = crate::studio::save(&id, manifest).await?;
    crate::plugins::hook(
        "pack.info.save.after",
        serde_json::json!({ "id": id, "info": &info }),
    );
    Ok(info)
}

/// Все файлы конфигурации профиля, с привязкой к модам.
#[tauri::command]
pub async fn pack_configs(id: String) -> Res<Vec<crate::studio::ConfigEntry>> {
    let list = crate::studio::configs(&id).await?;
    crate::plugins::hook(
        "pack.configs.list",
        serde_json::json!({ "id": id, "count": list.len() }),
    );
    Ok(list)
}

/// Читает конфиг для редактора.
#[tauri::command]
pub async fn read_pack_config(state: State<'_, AppState>, id: String, path: String) -> Res<crate::studio::ConfigDoc> {
    crate::plugins::hook(
        "pack.config.read.before",
        serde_json::json!({ "id": id, "path": path }),
    );
    let operation = state.lock_profile_operation(&id).await;
    let doc = crate::studio::read_config(&id, &path).await?;
    drop(operation);
    crate::plugins::hook(
        "pack.config.read.after",
        serde_json::json!({ "id": id, "path": path, "doc": &doc }),
    );
    Ok(doc)
}

/// История сохранений конфига (до 50 версий на файл).
#[tauri::command]
pub async fn pack_config_history(
    id: String,
    path: String,
) -> Res<Vec<crate::studio::ConfigVersion>> {
    crate::plugins::hook(
        "pack.config.history.before",
        serde_json::json!({ "id": id, "path": path }),
    );
    let list = crate::studio::config_history(&id, &path).await?;
    crate::plugins::hook(
        "pack.config.history.after",
        serde_json::json!({ "id": id, "path": path, "count": list.len() }),
    );
    Ok(list)
}

/// Содержимое сохранённой версии конфига.
#[tauri::command]
pub async fn pack_config_version(
    id: String,
    path: String,
    stamp: u64,
) -> Res<String> {
    crate::studio::config_version(&id, &path, stamp).await
}

/// Diff между сохранённой версией и текущим файлом.
#[tauri::command]
pub async fn pack_config_diff(id: String, path: String, stamp: u64) -> Res<String> {
    crate::studio::config_diff(&id, &path, stamp).await
}

/// Проверка синтаксиса конфига до сохранения.
#[tauri::command]
pub fn validate_pack_config(path: String, content: String) -> crate::studio::ConfigCheck {
    crate::studio::validate_config(&path, &content)
}

/// Сохраняет конфиг (старая версия уходит в `.bak`).
#[tauri::command]
pub async fn save_pack_config(
    state: State<'_, AppState>,
    id: String,
    path: String,
    content: String,
    expected_content: String,
    expected_binding: crate::studio::ConfigBinding,
) -> Res<crate::studio::ConfigDoc> {
    if let Some(msg) = crate::plugins::hook_cancel(
        "pack.config.save.before",
        serde_json::json!({ "id": id, "path": path, "content": content }),
    ) {
        return err(&msg);
    }
    let operation = state.lock_profile_operation(&id).await;
    let doc = crate::studio::save_config(&id, &path, &content, Some(expected_content.as_str()), &expected_binding).await?;
    drop(operation);
    crate::plugins::hook(
        "pack.config.save.after",
        serde_json::json!({ "id": id, "path": path, "doc": &doc }),
    );
    Ok(doc)
}

/// Откатывает конфиг из `.bak`.
#[tauri::command]
pub async fn restore_pack_config(
    state: State<'_, AppState>,
    id: String,
    path: String,
    expected_content: String,
    expected_binding: crate::studio::ConfigBinding,
) -> Res<crate::studio::ConfigDoc> {
    if let Some(msg) = crate::plugins::hook_cancel(
        "pack.config.restore.before",
        serde_json::json!({ "id": id, "path": path }),
    ) {
        return err(&msg);
    }
    let operation = state.lock_profile_operation(&id).await;
    let doc = crate::studio::restore_config(&id, &path, Some(expected_content.as_str()), &expected_binding).await?;
    drop(operation);
    crate::plugins::hook(
        "pack.config.restore.after",
        serde_json::json!({ "id": id, "path": path, "doc": &doc }),
    );
    Ok(doc)
}

/// Анализатор конфликтов: дубликаты, чужой загрузчик, зависимости и известные
/// несовместимые пары. Для каждой проблемы возвращаются готовые действия.
#[tauri::command]
pub async fn analyze_conflicts(id: String) -> Res<Vec<crate::studio::ModConflict>> {
    paths::validate_instance_id(&id)?;
    crate::plugins::hook("mods.conflicts.before", serde_json::json!({ "id": id }));
    let list = crate::studio::conflicts(&id).await?;
    crate::plugins::hook(
        "mods.conflicts.after",
        serde_json::json!({ "id": id, "conflicts": &list }),
    );
    Ok(list)
}

/// Анализ свежего лога/краш-репорта по обновляемым правилам.
#[tauri::command]
pub async fn analyze_logs(id: String) -> Res<crate::logs::LogAnalysis> {
    paths::validate_instance_id(&id)?;
    crate::plugins::hook("logs.analyze.before", serde_json::json!({ "id": id }));
    let res = crate::logs::analyze(&id).await?;
    crate::plugins::hook(
        "logs.analyze.after",
        serde_json::json!({ "id": id, "analysis": &res }),
    );
    Ok(res)
}

/// Журнал запусков профиля (время, код выхода, лог и краш).
#[tauri::command]
pub async fn log_journal(id: String) -> Res<Vec<crate::logs::RunRecord>> {
    paths::validate_instance_id(&id)?;
    let list = crate::logs::journal(&id).await?;
    crate::plugins::hook(
        "logs.journal",
        serde_json::json!({ "id": id, "count": list.len() }),
    );
    Ok(list)
}

/// Отчёт для поддержки: версия, найденные проблемы и обезличенный хвост лога.
#[tauri::command]
pub async fn log_support_report(id: String) -> Res<String> {
    paths::validate_instance_id(&id)?;
    crate::plugins::hook("logs.report.before", serde_json::json!({ "id": id }));
    let text = crate::logs::support_report(&id).await?;
    crate::plugins::hook(
        "logs.report.after",
        serde_json::json!({ "id": id, "bytes": text.len() }),
    );
    Ok(text)
}

#[derive(serde::Serialize)]
pub struct SupportSnapshot {
    token: String,
    text: String,
}

type SupportCache = std::collections::VecDeque<(String, String, String)>;
static SUPPORT_SNAPSHOTS: once_cell::sync::Lazy<std::sync::Mutex<SupportCache>> =
    once_cell::sync::Lazy::new(Default::default);

fn cache_snapshot(id: &str, text: String) -> SupportSnapshot {
    let token = uuid::Uuid::new_v4().simple().to_string();
    let mut cache = SUPPORT_SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
    cache.push_back((id.to_owned(), token.clone(), text.clone()));
    while cache.len() > 8 {
        cache.pop_front();
    }
    SupportSnapshot { token, text }
}

fn report_for_token(id: &str, token: &str) -> Res<String> {
    SUPPORT_SNAPSHOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(owner, t, _)| owner == id && t == token)
        .map(|(_, _, text)| text.clone())
        .ok_or_else(|| AppError::Msg("Этот снимок отчёта устарел. Соберите его ещё раз.".into()))
}

/// The UI saves only a previously generated report, not arbitrary supplied text.
#[tauri::command]
pub async fn log_support_snapshot(id: String) -> Res<SupportSnapshot> {
    Ok(cache_snapshot(&id, log_support_report(id.clone()).await?))
}

/// Сохраняет отчёт для поддержки в выбранный файл.
#[tauri::command]
pub async fn log_save_report(id: String, dest: String, snapshot: Option<String>) -> Res<()> {
    paths::validate_instance_id(&id)?;
    let p = std::path::PathBuf::from(dest.trim());
    if p.as_os_str().is_empty() {
        return err("Не указан файл отчёта");
    }
    crate::plugins::hook(
        "logs.report.save.before",
        serde_json::json!({ "id": id, "path": p.to_string_lossy() }),
    );
    let text = match snapshot {
        Some(token) => report_for_token(&id, &token)?,
        None => crate::logs::support_report(&id).await?,
    };
    crate::sync::write_bytes_atomic(&p, text.as_bytes()).await?;
    crate::plugins::hook(
        "logs.report.save.after",
        serde_json::json!({ "id": id, "path": p.to_string_lossy() }),
    );
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn saving_a_shown_snapshot_keeps_its_text_and_checks_profile_ownership() {
    let dest_dir = tempfile::tempdir().unwrap();
    let dest = dest_dir.path().join("report.txt");
    let filename = dest.to_str().unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let other = uuid::Uuid::new_v4().simple().to_string();
    let shown = cache_snapshot(&id, "reviewed report A\n".into());
    let _later = cache_snapshot(&id, "unreviewed report B".into());
    assert!(log_save_report(other, filename.into(), Some(shown.token.clone())).await.is_err());
    assert!(!dest.exists());
    log_save_report(id, filename.into(), Some(shown.token)).await.unwrap();
    assert_eq!(tokio::fs::read(dest).await.unwrap(), shown.text.as_bytes());
}

/// Текущий набор правил анализа логов.
#[tauri::command]
pub fn log_rules() -> serde_json::Value {
    crate::logs::rules_json()
}

/// Обновляет правила анализа логов по https-ссылке.
#[tauri::command]
pub async fn log_update_rules(state: State<'_, AppState>, url: String) -> Res<usize> {
    crate::plugins::hook(
        "logs.rules.update.before",
        serde_json::json!({ "url": url }),
    );
    let n = crate::logs::update_rules(&state, &url).await?;
    crate::plugins::hook(
        "logs.rules.update.after",
        serde_json::json!({ "url": url, "count": n }),
    );
    Ok(n)
}

/// Применяет исправление из анализа лога (память, Java, загрузчик, папки).
#[tauri::command]
pub async fn log_apply_fix(
    app: AppHandle,
    id: String,
    kind: String,
    value: Option<String>,
) -> Res<Option<Instance>> {
    paths::validate_instance_id(&id)?;
    if let Some(msg) = crate::plugins::hook_cancel(
        "logs.fix.before",
        serde_json::json!({ "id": id, "kind": kind, "value": value }),
    ) {
        return err(&msg);
    }
    let updated = crate::logs::apply_fix(&app, &id, &kind, value.as_deref()).await?;
    crate::plugins::hook(
        "logs.fix.after",
        serde_json::json!({ "id": id, "kind": kind }),
    );
    Ok(updated)
}

/// Проверка сборки: дубликаты, зависимости, Java.
#[tauri::command]
pub async fn validate_pack(id: String) -> Res<Vec<crate::studio::PackIssue>> {
    crate::plugins::hook("pack.validate.before", serde_json::json!({ "id": id }));
    let issues = crate::studio::validate(&id).await?;
    crate::plugins::hook(
        "pack.validate.after",
        serde_json::json!({ "id": id, "issues": &issues }),
    );
    Ok(issues)
}

/// Экспорт сборки в `.mrpack` или `.zip`.
#[tauri::command]
pub async fn export_pack(
    state: tauri::State<'_,crate::state::AppState>,
    id: String,
    dest: String,
    format: String,
    manifest: Option<crate::studio::PackManifest>,
) -> Res<crate::studio::ExportResult> {
    if let Some(msg) = crate::plugins::hook_cancel(
        "pack.export.before",
        serde_json::json!({ "id": id, "dest": dest, "format": format }),
    ) {
        return err(&msg);
    }
    let res = crate::studio::export(&state, &id, &dest, &format, manifest).await?;
    crate::plugins::hook(
        "pack.export.after",
        serde_json::json!({ "id": id, "dest": dest, "format": format, "result": &res }),
    );
    Ok(res)
}
