//! Кэш результатов сканирования по SHA-256: `<data>/cache/scanner/<sha>.json`.
//!
//! Ключ — хеш содержимого файла, поэтому изменившийся jar автоматически
//! сканируется заново. В кэше лежат находки правил, список классов
//! (для cross-jar правил 21), результат проверки хеша в каталогах и sha1
//! (нужен CurseForge). Уровень и score каждый раз считаются заново по
//! текущему режиму.

use serde::{Deserialize, Serialize};
// sha1 и sha2 переэкспортируют один и тот же трейт digest::Digest.
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::path::{Path, PathBuf};

/// Сериализуемая находка (для кэша и IPC).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FindingDto {
    pub rule: String,
    /// Машиночитаемый код: «r6_native», «r12_agent»… — для блок-списков режимов.
    pub code: String,
    pub weight: i32,
    pub hard: bool,
    pub place: String,
    pub what: String,
}

/// Запись кэша сканера.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct CacheEntry {
    /// Имя файла на момент сканирования (для сообщений).
    pub file: String,
    pub sha256: String,
    pub sha1: String,
    pub findings: Vec<FindingDto>,
    /// Список классов для правил 21 (дубли/перекрытия между модами).
    pub classes: Vec<String>,
    /// Хеш найден на Modrinth.
    pub modrinth_found: bool,
    /// id проекта Modrinth, если найден.
    pub modrinth_project: Option<String>,
    /// Хеш найден на CurseForge (через sha1).
    pub curseforge_found: bool,
    pub analysis_key: String,
    pub fingerprint: u32,
    pub lookup_at: u64,
    pub lookup_cf: bool,
    pub lookup_offline: bool,
}

impl CacheEntry {
    pub(crate) fn from_findings(
        file: &str,
        sha256: &str,
        sha1: &str,
        findings: Vec<FindingDto>,
        classes: Vec<String>,
    ) -> Self {
        Self {
            file: file.to_string(),
            sha256: sha256.to_string(),
            sha1: sha1.to_string(),
            findings,
            classes,
            modrinth_found: false,
            modrinth_project: None,
            curseforge_found: false,
            ..Self::default()
        }
    }

    pub(crate) fn lookup_fresh(&self, cf_configured: bool) -> bool {
        if self.lookup_at == 0 || self.lookup_cf != cf_configured {
            return false;
        }
        let ttl = if self.lookup_offline { 60 } else { 24 * 60 * 60 };
        now_secs().saturating_sub(self.lookup_at) < ttl
    }
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_secs()).unwrap_or(0)
}

pub(crate) fn analysis_key(cfg: &super::config::ScannerConfig, db: &super::malware_db::MalwareDb) -> String {
    let mut h = Sha256::new();
    h.update(b"arbuz-scanner-v10");
    h.update(serde_json::to_vec(cfg).unwrap_or_default());
    h.update(serde_json::to_vec(db).unwrap_or_default());
    hex::encode(h.finalize())
}

/// CurseForge's normalized MurmurHash2 fingerprint, seed 1. Whitespace is ignored.
pub(crate) fn curseforge_fingerprint(bytes: &[u8]) -> u32 {
    const M: u32 = 0x5bd1e995;
    let relevant = |b: &u8| !matches!(*b, 9 | 10 | 13 | 32);
    let len = bytes.iter().filter(|b| relevant(b)).count();
    let mut h = 1 ^ len as u32;
    let mut chunk = [0u8; 4];
    let mut n = 0;
    for b in bytes.iter().filter(|b| relevant(b)) {
        chunk[n] = *b;
        n += 1;
        if n == 4 {
            let mut k = u32::from_le_bytes(chunk).wrapping_mul(M);
            k ^= k >> 24;
            k = k.wrapping_mul(M);
            h = h.wrapping_mul(M) ^ k;
            chunk = [0; 4];
            n = 0;
        }
    }
    if n > 0 {
        h ^= u32::from_le_bytes(chunk);
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^ (h >> 15)
}

/// Хеши содержимого файла: (sha256 hex, sha1 hex).
pub(crate) fn hashes(bytes: &[u8]) -> (String, String) {
    let sha256 = hex::encode(Sha256::digest(bytes));
    let sha1 = hex::encode(Sha1::digest(bytes));
    (sha256, sha1)
}

fn entry_path(cache_dir: &Path, sha256: &str) -> PathBuf {
    cache_dir.join(format!("{sha256}.json"))
}

/// Читает запись кэша. `None` — нет записи или она битая.
pub(crate) fn load(cache_dir: &Path, sha256: &str) -> Option<CacheEntry> {
    let raw = std::fs::read(entry_path(cache_dir, sha256)).ok()?;
    let entry: CacheEntry = serde_json::from_slice(&raw).ok()?;
    (entry.sha256 == sha256).then_some(entry)
}

/// Сохраняет запись кэша (ошибки тихо игнорируются: кэш не критичен).
pub(crate) fn save(cache_dir: &Path, entry: &CacheEntry) {
    if std::fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let path = entry_path(cache_dir, &entry.sha256);
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    if serde_json::to_vec(entry)
        .and_then(|data| std::fs::write(&tmp, &data).map_err(serde_json::Error::io))
        .is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
    let _ = std::fs::remove_file(&tmp);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> CacheEntry {
        CacheEntry::from_findings(
            "mod.jar",
            "aa",
            "bb",
            vec![FindingDto {
                rule: "R1".into(),
                code: "r1_exfil".into(),
                weight: 45,
                hard: true,
                place: "com/x/Y".into(),
                what: "тест".into(),
            }],
            vec!["com/x/Y".into()],
        )
    }

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("arbuz-scan-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let e = entry();
        save(&dir, &e);
        let back = load(&dir, "aa").expect("cache entry");
        assert_eq!(back.file, "mod.jar");
        assert_eq!(back.findings, e.findings);
        assert_eq!(back.classes, vec!["com/x/Y".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_broken_is_none() {
        let dir = std::env::temp_dir().join(format!("arbuz-scan-cache2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load(&dir, "nope").is_none());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.json"), "not json").unwrap();
        assert!(load(&dir, "bad").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256_starts_with_hex() {
        let (s256, s1) = hashes(b"data");
        assert_eq!(s256.len(), 64);
        assert_eq!(s1.len(), 40);
        assert!(s256.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
