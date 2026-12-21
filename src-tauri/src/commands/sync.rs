use super::*;

// ---------------------------------------------------------------------------
// Синхронизация настроек между профилями (Б1)
// ---------------------------------------------------------------------------

/// Ключи и значения options.txt главного профиля (для списка в UI).
/// Настройки синхронизации кладутся в config.json через set_config.
#[tauri::command]
pub async fn sync_master_options(master: String) -> Res<std::collections::BTreeMap<String, String>> {
    crate::sync::master_keys(&master).await
}
