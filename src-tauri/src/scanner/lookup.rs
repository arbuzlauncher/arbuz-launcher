//! Проверка хеша мода в каталогах (Modrinth и CurseForge, обе по SHA-1:
//! Modrinth принимает только sha1/sha512, CurseForge — sha1/sha512/md5).
//!
//! Ошибки сети не роняют сканирование: хеш считается «не найденным»,
//! а признак недоступности сети возвращается наружу для честного сообщения
//! в параноидальном режиме.

const MODRINTH: &str = "https://api.modrinth.com/v2";
const CURSEFORGE: &str = "https://api.curseforge.com/v1";

#[derive(Clone, Debug, Default)]
pub(crate) struct LookupResult {
    pub modrinth_found: bool,
    pub modrinth_project: Option<String>,
    pub curseforge_found: bool,
    /// Сеть была недоступна (для сообщения в параноидальном режиме).
    pub offline: bool,
}

/// Ищет хеш в Modrinth (`version_file`) и, если задан ключ CurseForge,
/// в CurseForge (`files`). Обе проверки идут по sha1. Не паникует и не
/// возвращает Err.
pub(crate) async fn by_hash(
    http: &reqwest::Client,
    sha1: &str,
    fingerprint: u32,
    cf_key: Option<&str>,
) -> LookupResult {
    let mut out = LookupResult::default();

    let modrinth = async {
        // Modrinth знает только sha1/sha512 — sha256 он честно отвечает 404.
        let url = format!("{MODRINTH}/version_file/{sha1}?algorithm=sha1");
        match http.get(&url).timeout(std::time::Duration::from_secs(12)).send().await {
            Ok(r) if r.status().is_success() => {
                let v: serde_json::Value = r.json().await.ok()?;
                let project = v.get("project_id").and_then(|p| p.as_str())?;
                let matched = v.get("files")?.as_array()?.iter().any(|f| {
                    f.get("hashes").and_then(|h| h.get("sha1")).and_then(|h| h.as_str())
                        .is_some_and(|h| h.eq_ignore_ascii_case(sha1))
                });
                Some((matched, matched.then(|| project.to_owned())))
            }
            // 404 — хеша нет в каталоге: это нормальный ответ, не ошибка сети.
            Ok(r) if r.status().as_u16() == 404 => Some((false, None)),
            Ok(_) => None,
            Err(_) => None,
        }
    };

    let curseforge = async {
        let key = cf_key?;
        if sha1.is_empty() {
            return Some((false, false));
        }
        let body = serde_json::json!({ "fingerprints": [fingerprint] });
        match http
            .post(format!("{CURSEFORGE}/fingerprints/432"))
            .timeout(std::time::Duration::from_secs(12))
            .header("x-api-key", key)
            .header("accept", "application/json")
            .json(&body)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let v: serde_json::Value = r.json().await.ok()?;
                Some((curseforge_match(&v, sha1)?, true))
            }
            Ok(r) if r.status().as_u16() == 404 => Some((false, true)),
            Ok(_) => None,
            Err(_) => None,
        }
    };

    let (mr, cf) = tokio::join!(modrinth, curseforge);
    match mr {
        Some((found, project)) => {
            out.modrinth_found = found;
            out.modrinth_project = project;
        }
        None => out.offline = true,
    }
    match cf {
        Some((found, _)) => out.curseforge_found = found,
        None => {
            if cf_key.is_some() {
                out.offline = true;
            }
        }
    }
    out
}

/// A 32-bit fingerprint alone is not a reliable content identity. Verify SHA-1.
fn curseforge_match(v: &serde_json::Value, sha1: &str) -> Option<bool> {
    let matches = v.get("data")?.get("exactMatches")?.as_array()?;
    Some(matches.iter().any(|m| {
        m.get("file").and_then(|f| f.get("hashes")).and_then(|h| h.as_array())
            .is_some_and(|hashes| hashes.iter().any(|h| {
                h.get("algo").and_then(|a| a.as_u64()) == Some(1)
                    && h.get("value").and_then(|v| v.as_str()).is_some_and(|v| v.eq_ignore_ascii_case(sha1))
            }))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curseforge_fingerprint_requires_exact_sha1() {
        let v = serde_json::json!({"data":{"exactMatches":[{"file":{"hashes":[{"algo":1,"value":"abc"},{"algo":2,"value":"def"}]}}]}});
        assert_eq!(curseforge_match(&v, "ABC"), Some(true));
        assert_eq!(curseforge_match(&v, "def"), Some(false));
        assert_eq!(curseforge_match(&serde_json::json!({}), "abc"), None);
    }

    /// Живая проверка против Modrinth: несуществующий sha1 не находится.
    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn modrinth_rejects_unknown_hash() {
        let http = reqwest::Client::new();
        let sha1 = "0000000000000000000000000000000000000000";
        let r = by_hash(&http, sha1, 0, None).await;
        assert!(!r.modrinth_found, "пустой хеш не должен находиться");
    }
}
