pub mod elyby;
pub mod littleskin;
pub mod microsoft;
pub mod offline;

use crate::error::{err, AppError, Res};
use crate::models::{Account, Config};
use crate::{paths, store};

// Keep account list mutations atomic across concurrent logins/removals.
static ACCOUNTS_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const SERVICE: &str = "arbuz-launcher";

/// Диспетчер учётных данных Windows принимает blob не длиннее
/// `CRED_MAX_CREDENTIAL_BLOB_SIZE` = 2560 байт, а `keyring` хранит пароль в
/// UTF-16 (см. `keyring::windows`), т.е. на одну запись приходится не более
/// 1280 UTF-16-юнитов. Токены Microsoft (refresh + minecraft) в это не влезают,
/// поэтому длинный секрет режется на части: в записи с самим `id` лежит только
/// заголовок `parts:<n>`, а куски — в записях `<id>#0`, `<id>#1`, …
///
/// Делим по UTF-16-юнитам, а не по `char`: символ вне BMP занимает два юнита,
/// и «1200 символов» могли бы не влезть в лимит.
const MAX_UNITS: usize = 1200;
const MAX_PARTS: usize = 16;
const PARTS_PREFIX: &str = "parts:";

fn part_key(id: &str, n: usize) -> String {
    format!("{id}#{n}")
}

/// Длина строки в UTF-16-юнитах — именно её проверяет `keyring` на Windows.
fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Режет строку на куски не длиннее `MAX_UNITS` UTF-16-юнитов. Границы всегда
/// проходят по границе `char`, поэтому суррогатная пара не разрывается.
/// Короткая строка даёт один кусок.
fn split_parts(text: &str) -> Vec<String> {
    if utf16_len(text) <= MAX_UNITS {
        return vec![text.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut used = 0usize;
    for c in text.chars() {
        let w = c.len_utf16();
        if used + w > MAX_UNITS {
            out.push(std::mem::take(&mut cur));
            used = 0;
        }
        cur.push(c);
        used += w;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Секреты аккаунта в системном хранилище (`keyring`), значение — JSON-строка.
pub(crate) fn secret_get(id: &str) -> Option<serde_json::Value> {
    secret_get_checked(id).ok().flatten()
}

/// Distinguish an unavailable keyring from a genuinely missing credential.
fn credential(id: &str) -> Res<Option<String>> {
    match keyring::Entry::new(SERVICE, id)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn delete_credential(id: &str) -> Res<()> {
    match keyring::Entry::new(SERVICE, id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn bank_key(id: &str, bank: &str, n: usize) -> String {
    if bank.is_empty() {
        part_key(id, n)
    } else {
        format!("{id}#{bank}#{n}")
    }
}
fn fragment_layout(head: &str) -> Res<Option<(&str, usize)>> {
    let (b, n) = if let Some(n) = head.strip_prefix(PARTS_PREFIX) {
        ("", n)
    } else if let Some(n) = head.strip_prefix("bank:a:") {
        ("a", n)
    } else if let Some(n) = head.strip_prefix("bank:b:") {
        ("b", n)
    } else {
        return Ok(None);
    };
    let count = n
        .parse::<usize>()
        .ok()
        .filter(|v| (1..=MAX_PARTS).contains(v))
        .ok_or_else(|| {
            AppError::AuthExpired("Хранилище аккаунта повреждено — войдите заново".into())
        })?;
    Ok(Some((b, count)))
}
static KEY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub(crate) fn secret_get_checked(id: &str) -> Res<Option<serde_json::Value>> {
    let _lock = KEY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(head) = credential(id)? else {
        return Ok(None);
    };
    let text = if let Some((bank, count)) = fragment_layout(&head)? {
        let mut joined = String::new();
        for n in 0..count {
            let Some(v) = credential(&bank_key(id, bank, n))? else {
                return err("Не найдена часть сохранённого аккаунта — войдите заново");
            };
            joined.push_str(&v);
        }
        joined
    } else {
        head
    };
    Ok(Some(serde_json::from_str(&text).map_err(|_| {
        AppError::AuthExpired("Хранилище аккаунта повреждено — войдите заново".into())
    })?))
}

/// Токен аккаунта, созданного плагином: `{"token": "...", "provider": "..."}`.
pub(crate) fn plugin_token(id: &str) -> Option<String> {
    secret_get(id)?
        .get("token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// The same owner that originally issued this account must handle its callbacks.
pub(crate) fn plugin_binding(id: &str) -> Res<(String, String)> {
    let v = secret_get_checked(id)?
        .ok_or_else(|| AppError::AuthExpired("Войдите в аккаунт плагина заново".into()))?;
    let owner = v["plugin"].as_str().filter(|s| !s.is_empty());
    let provider = v["provider"].as_str().filter(|s| !s.is_empty());
    match (owner, provider) {
        (Some(o), Some(p))
            if crate::plugins::manager::is_loaded(o)
                && crate::plugins::runtime::has_permission(o, "auth")
                && crate::plugins::runtime::auth_providers()
                    .iter()
                    .any(|v| v["id"].as_str() == Some(p) && v["plugin"].as_str() == Some(o)) =>
        {
            Ok((o.to_owned(), p.to_owned()))
        }
        (Some(_), Some(_)) => err("Исходный провайдер аккаунта не активен"),
        _ => err("Исходный провайдер не определён — войдите заново"),
    }
}

/// Записывает секреты аккаунта в системное хранилище.
pub(crate) fn secret_set(id: &str, value: &serde_json::Value) -> Res<()> {
    let _lock = KEY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let head = credential(id)?.unwrap_or_default();
    write_banked(
        id,
        value,
        &head,
        |slot, p| Ok(keyring::Entry::new(SERVICE, slot)?.set_password(p)?),
        delete_credential,
    )
}
fn write_banked(
    id: &str,
    value: &serde_json::Value,
    head: &str,
    mut put: impl FnMut(&str, &str) -> Res<()>,
    mut clear: impl FnMut(&str) -> Res<()>,
) -> Res<()> {
    let parts = split_parts(&value.to_string());
    if parts.len() > MAX_PARTS {
        return err("Секрет аккаунта слишком длинный");
    }
    let previous = fragment_layout(head)?;
    let next = if previous.is_some_and(|p| p.0 == "a") {
        "b"
    } else {
        "a"
    };
    let marker = if parts.len() == 1 {
        parts[0].clone()
    } else {
        for (i, part) in parts.iter().enumerate() {
            put(&bank_key(id, next, i), part)?;
        }
        format!("bank:{next}:{}", parts.len())
    };
    put(id, &marker)?;
    // Head is committed. A failure during housekeeping cannot invalidate the active bank.
    if let Some((bank, count)) = previous {
        for i in 0..count {
            let _ = clear(&bank_key(id, bank, i));
        }
    }
    Ok(())
}

pub(crate) fn secret_clear(id: &str) -> Res<()> {
    let _lock = KEY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for bank in ["", "a", "b"] {
        for i in 0..MAX_PARTS {
            delete_credential(&bank_key(id, bank, i))?;
        }
    }
    delete_credential(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_keyring_rotation_leaves_previous_head_and_chunks_intact() {
        use std::{cell::RefCell, collections::HashMap};
        let cells = RefCell::new(HashMap::<String, String>::new());
        let old = serde_json::json!({"sample":"a".repeat(3000)});
        let new = serde_json::json!({"sample":"b".repeat(3000)});
        write_banked(
            "player",
            &old,
            "",
            |k, v| {
                cells.borrow_mut().insert(k.into(), v.into());
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        let head = cells.borrow()["player"].clone();
        let failed = write_banked(
            "player",
            &new,
            &head,
            |k, v| {
                if k.ends_with("#1") {
                    return err("simulated storage error");
                }
                cells.borrow_mut().insert(k.into(), v.into());
                Ok(())
            },
            |_| Ok(()),
        );
        assert!(failed.is_err());
        assert_eq!(cells.borrow()["player"], head);
        let (bank, n) = fragment_layout(&head).unwrap().unwrap();
        let actual = (0..n)
            .map(|i| cells.borrow()[&bank_key("player", bank, i)].clone())
            .collect::<String>();
        assert_eq!(actual, old.to_string());
        assert_eq!(fragment_layout("parts:2").unwrap(), Some(("", 2)));
    }

    #[test]
    fn provider_kind_and_owner_are_part_of_record_identity() {
        use crate::models::AccountKind::*;
        let mk = |kind| Account {
            id: "local".into(),
            game_uuid: Some("same-game-uuid".into()),
            kind,
            name: "Renamed".into(),
            note: String::new(),
            plugin_provider: Some("service".into()),
            plugin_owner: Some("original".into()),
        };
        let mut other = mk(Plugin);
        other.plugin_owner = Some("other".into());
        assert!(!same_provider(&mk(Offline), &mk(Plugin)).unwrap());
        assert!(!same_provider(&other, &mk(Plugin)).unwrap());
        let mut renamed = mk(Microsoft);
        renamed.name = "OldName".into();
        assert!(same_provider(&renamed, &mk(Microsoft)).unwrap());
        let legacy: Account = serde_json::from_value(
            serde_json::json!({"id":"legacy_uuid","kind":"offline","name":"Demo","note":""}),
        )
        .unwrap();
        assert_eq!(legacy.game_uuid(), "legacy_uuid");
    }

    #[test]
    fn short_secret_is_one_part() {
        let parts = split_parts(r#"{"msRefresh":"abc","mcToken":"xyz"}"#);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0], r#"{"msRefresh":"abc","mcToken":"xyz"}"#);
    }

    #[test]
    fn long_secret_survives_round_trip() {
        // Реальный секрет Microsoft: refresh (~1200) + minecraft (~2200).
        let raw = serde_json::json!({ "msRefresh": "M.R3_BAY_".repeat(150), "mcToken": "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.".repeat(60) });
        let text = raw.to_string();
        let parts = split_parts(&text);
        assert!(parts.len() > 1, "длинный секрет должен резаться на части");
        assert!(parts.len() <= MAX_PARTS, "частей не больше {MAX_PARTS}");
        assert!(parts.iter().all(|p| utf16_len(p) <= MAX_UNITS));
        let joined: String = parts.concat();
        assert_eq!(joined, text);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&joined).unwrap(), raw);
    }

    #[test]
    fn every_part_fits_windows_credential_limit() {
        // keyring на Windows отвергает пароль длиннее 2560 байт в UTF-16.
        let parts = split_parts(&"a".repeat(50_000));
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(
                utf16_len(part) * 2 <= 2560,
                "часть длиннее лимита Windows Credential Manager"
            );
        }
    }

    #[test]
    fn multibyte_secret_survives_round_trip() {
        // Символы вне BMP занимают два UTF-16-юнита и не должны разрываться.
        let text = "🪨токен".repeat(900);
        let parts = split_parts(&text);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| utf16_len(p) <= MAX_UNITS));
        assert_eq!(parts.concat(), text);
        for p in &parts {
            let units: Vec<u16> = p.encode_utf16().collect();
            assert!(
                String::from_utf16(&units).is_ok(),
                "часть разрезала суррогатную пару"
            );
        }
    }

    #[test]
    fn part_keys_do_not_collide_with_account_id() {
        assert_ne!(part_key("abc", 0), "abc");
        assert_ne!(part_key("abc", 0), part_key("abc", 1));
    }
}

/// Список аккаунтов из `accounts.json`.
pub async fn list() -> Res<Vec<Account>> {
    store::read_accounts().await
}

/// Only an explicitly selected account may be used for launching.
pub async fn active() -> Res<Option<Account>> {
    let list = list().await?;
    if list.is_empty() {
        return Ok(None);
    }
    let cfg: Config = store::read_json(&paths::config_file()).await?;
    if let Some(id) = cfg.active_account {
        if let Some(found) = list.iter().find(|a| a.id == id) {
            return Ok(Some(found.clone()));
        }
    }
    Ok(None)
}

// A slow refresh blocks deletion/re-login for this identity only, not for other users.
static IDENTITY_LOCKS: once_cell::sync::Lazy<Vec<tokio::sync::Mutex<()>>> =
    once_cell::sync::Lazy::new(|| (0..64).map(|_| tokio::sync::Mutex::new(())).collect());
async fn identity_lock(uuid: &str) -> tokio::sync::MutexGuard<'static, ()> {
    let bucket = uuid.bytes().fold(0usize, |n, b| (n * 31 + b as usize) % 64);
    IDENTITY_LOCKS[bucket].lock().await
}

pub(crate) async fn lock_live(acc: &Account) -> Res<tokio::sync::MutexGuard<'static, ()>> {
    let lock = identity_lock(acc.game_uuid()).await;
    if !list()
        .await?
        .iter()
        .any(|a| a.id == acc.id && a.kind == acc.kind && a.game_uuid() == acc.game_uuid())
    {
        return err("Аккаунт удалён");
    }
    Ok(lock)
}

fn same_provider(a: &Account, b: &Account) -> Res<bool> {
    if a.kind != b.kind || a.game_uuid() != b.game_uuid() {
        return Ok(false);
    }
    if a.kind != crate::models::AccountKind::Plugin {
        return Ok(true);
    }
    let old = match (&a.plugin_owner, &a.plugin_provider) {
        (Some(owner), Some(provider)) => (owner.clone(), provider.clone()),
        _ => {
            let v = secret_get_checked(&a.id)?
                .ok_or_else(|| AppError::AuthExpired("У записи нет данных провайдера".into()))?;
            (
                v["plugin"].as_str().unwrap_or("").to_string(),
                v["provider"].as_str().unwrap_or("").to_string(),
            )
        }
    };
    Ok(Some(&old.0) == b.plugin_owner.as_ref() && Some(&old.1) == b.plugin_provider.as_ref())
}

pub(crate) async fn save_login(
    mut acc: Account,
    secret: Option<&serde_json::Value>,
) -> Res<Account> {
    // Relogin replaces metadata as well as credentials; same game UUID across providers
    // must not share a keychain slot, selection or account record.
    let uuid = acc.game_uuid().to_string();
    let _identity = identity_lock(&uuid).await;
    let _accounts = ACCOUNTS_WRITE_LOCK.lock().await;
    let mut list = list().await?;
    let mut found = None;
    for (i, old) in list.iter().enumerate() {
        if same_provider(old, &acc)? {
            found = Some(i);
            break;
        }
    }
    acc.game_uuid = Some(uuid);
    if let Some(i) = found {
        acc.id = list[i].id.clone();
        list[i] = acc.clone();
    } else {
        acc.id = uuid::Uuid::new_v4().simple().to_string();
        list.push(acc.clone());
    }
    if let Some(value) = secret {
        secret_set(&acc.id, value)?;
    }
    if let Err(e) = store::write_accounts(&list).await {
        if found.is_none() && secret.is_some() {
            secret_clear(&acc.id)?;
        }
        return Err(e);
    }
    // Selection belongs to the still-current UI request, not the network response.
    Ok(acc)
}

/// Записывает активный аккаунт в `config.json`.
pub async fn set_active(id: &str) -> Res<()> {
    let _accounts = ACCOUNTS_WRITE_LOCK.lock().await;
    if !list().await?.iter().any(|a| a.id == id) {
        return err("Аккаунт не найден");
    }
    let _config = store::CONFIG_WRITE_LOCK.lock().await;
    let mut cfg: Config = store::read_json(&paths::config_file()).await?;
    cfg.active_account = Some(id.to_string());
    store::write_json_atomic(&paths::config_file(), &cfg).await
}

/// Удаляет аккаунт из `accounts.json` и из системного хранилища.
/// Если удалённый был активным — активным становится первый оставшийся.
pub async fn remove(id: &str, memory: &tokio::sync::Mutex<Config>) -> Res<Option<String>> {
    remove_with_cleanup(id, memory, secret_clear).await
}

async fn remove_with_cleanup(
    id: &str, memory: &tokio::sync::Mutex<Config>, clear: impl FnOnce(&str) -> Res<()>,
) -> Res<Option<String>> {
    let original = list()
        .await?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| AppError::Msg("Аккаунт не найден".into()))?;
    let _identity = identity_lock(original.game_uuid()).await;
    let _accounts = ACCOUNTS_WRITE_LOCK.lock().await;
    let _config = store::CONFIG_WRITE_LOCK.lock().await;
    let mut list = list().await?;
    let pos = match list.iter().position(|a| a.id == id) {
        Some(p) => p,
        None => return err("Аккаунт не найден"),
    };
    let mut memory = memory.lock().await; // canonical config lock order
    let path = paths::config_file();
    // Reject corrupt/unreadable config *before* changing either file or vault.
    let mut cfg: Config = store::read_json(&path).await?;
    let old_active = cfg.active_account.clone();
    let online = list.remove(pos).kind != crate::models::AccountKind::Offline;
    let switching = old_active.as_deref() == Some(id);
    if switching {
        // If stopped between the two files, the fallback is already a real
        // account (or None); the old row is still available for an explicit retry.
        cfg.active_account = list.first().map(|a| a.id.clone());
        store::write_json_atomic(&path, &cfg).await?;
    }
    let result = store::write_after_staging(&paths::accounts_file(), &list, || {
        if online { clear(id) } else { Ok(()) }
    }).await;
    if let Err(e) = result {
        if switching {
            let mut rollback = cfg.clone();
            rollback.active_account = old_active;
            if let Err(restore) = store::write_json_atomic(&path, &rollback).await {
                *memory = cfg;
                return err(format!("Не удалось удалить аккаунт: {e}. Выбран запасной аккаунт; восстановить прежний выбор не удалось: {restore}"));
            }
            cfg = rollback;
        }
        *memory = cfg;
        return Err(e);
    }
    let active = cfg.active_account.clone();
    *memory = cfg;
    Ok(active)
}

#[cfg(test)]
mod cycle_selection {
    use super::*;
    #[tokio::test]
    async fn persisting_an_old_login_never_changes_explicit_selection() {
        const NAME: &str = "accounts::cycle_selection::persisting_an_old_login_never_changes_explicit_selection";
        if std::env::var("ARBUZ_TEST_SELECTION_CYCLE").is_err() {
            let tmp = std::env::temp_dir().join(format!("arb-cycle-login-{}", uuid::Uuid::new_v4()));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME]).env("ARBUZ_TEST_SELECTION_CYCLE", "1")
                .env("ARBUZ_DATA_DIR", &tmp).output().unwrap();
            let _ = std::fs::remove_dir_all(tmp);
            assert!(output.status.success(), "{} {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let new = offline::add("NewDemo").await.unwrap();
        assert!(active().await.unwrap().is_none());
        set_active(&new.id).await.unwrap();
        let other = offline::add("OldDemo").await.unwrap();
        assert_ne!(other.id, new.id);
        assert!(list().await.unwrap().iter().any(|a| a.id == other.id));
        assert_eq!(active().await.unwrap().unwrap().id, new.id);
    }
}

#[cfg(test)]
mod cycle_removal_recovery {
    use super::*;
    #[tokio::test]
    async fn failures_before_commit_preserve_row_and_selection_for_retry() {
        const NAME: &str = "accounts::cycle_removal_recovery::failures_before_commit_preserve_row_and_selection_for_retry";
        if std::env::var_os("ARBUZ_TEST_REMOVE_RECOVERY").is_none() {
            let tmp = tempfile::tempdir().unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME]).env("ARBUZ_TEST_REMOVE_RECOVERY", "1")
                .env("ARBUZ_DATA_DIR", tmp.path()).output().unwrap();
            assert!(out.status.success(), "{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let a = offline::add("DemoActive").await.unwrap();
        let b = offline::add("DemoSpare").await.unwrap();
        // Exercise the real metadata transaction with an injected, inert vault.
        let mut rows = list().await.unwrap();
        rows[0].kind = crate::models::AccountKind::Microsoft;
        store::write_accounts(&rows).await.unwrap();
        set_active(&a.id).await.unwrap();
        let path = paths::config_file();
        let cfg: Config = store::read_json(&path).await.unwrap();
        let memory = tokio::sync::Mutex::new(cfg.clone());
        let original = std::fs::read(&path).unwrap();
        let rows_before = std::fs::read(paths::accounts_file()).unwrap();
        std::fs::write(&path, "incomplete JSON").unwrap();
        assert!(remove_with_cleanup(&a.id, &memory, |_| panic!("no vault call")).await.is_err());
        assert_eq!(std::fs::read(paths::accounts_file()).unwrap(), rows_before);
        assert_eq!(std::fs::read(&path).unwrap(), b"incomplete JSON");

        std::fs::write(&path, original).unwrap();
        assert!(remove_with_cleanup(&a.id, &memory, |_| err("inert vault temporarily busy")).await.is_err());
        assert_eq!(std::fs::read(paths::accounts_file()).unwrap(), rows_before);
        assert_eq!(active().await.unwrap().unwrap().id, a.id);
        assert_eq!(memory.lock().await.active_account, Some(a.id.clone()));
        let mut calls = vec![];
        assert_eq!(remove_with_cleanup(&a.id, &memory, |id| { calls.push(id.to_owned()); Ok(()) }).await.unwrap(), Some(b.id.clone()));
        assert_eq!(calls, [a.id]);
        assert_eq!(list().await.unwrap().len(), 1);
        assert_eq!(active().await.unwrap().unwrap().id, b.id);
        assert_eq!(memory.lock().await.active_account, Some(b.id.clone()));
        assert_eq!(remove_with_cleanup(&b.id, &memory, |_| panic!("offline has no vault")).await.unwrap(), None);
        assert!(list().await.unwrap().is_empty() && active().await.unwrap().is_none());
    }
}
