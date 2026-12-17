use crate::error::*;
use futures_util::{stream, StreamExt};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

/// Верхний предел одной загрузки: защита от бесконечного/гигантского ответа.
const MAX_DOWNLOAD_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const DOWNLOAD_CONCURRENCY: usize = 16;
static PART_SEQ: AtomicU64 = AtomicU64::new(0);

/// Each attempt owns its temporary file, even when two profiles share a cache.
struct PartialFile(PathBuf);

impl PartialFile {
    fn new(path: &Path) -> Self {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        Self(path.with_file_name(format!(".{name}.{}.{seq}.part", std::process::id())))
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        // The file handle is dropped before this guard, including on cancellation.
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Clone)]
pub struct Dl {
    pub url: String,
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    pub size: u64,
}

#[derive(Clone, serde::Serialize)]
pub struct Progress {
    pub id: String,
    pub pct: f32,
}

/// Проверяет ссылку загрузки: только https и без локальных/приватных адресов.
/// Ссылки приходят из удалённых JSON (манифесты, каталоги, ответы прокси),
/// поэтому их нельзя передавать в `reqwest` как есть.
pub fn validate_url(url: &str) -> Res<()> {
    // Parse with the same URL implementation as reqwest, which normalizes
    // host names, numeric IPv4 forms and IPv6 before making a request.
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| AppError::Msg("Некорректная ссылка загрузки".into()))?;
    if parsed.scheme() != "https" {
        return err("Ссылка загрузки должна быть https");
    }
    let host = parsed.host_str()
        .ok_or_else(|| AppError::Msg("Некорректная ссылка загрузки".into()))?;
    if crate::state::is_local_host(host) {
        return err("Недопустимый адрес загрузки");
    }
    Ok(())
}

/// Preserve the download URL policy across redirects. Explicitly local or
/// plain HTTP requests from the main client still use normal redirects.
pub(crate) fn redirect_policy(strict: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("Too many redirects");
        }
        let guarded = strict || attempt.previous().first()
            .is_some_and(|url| validate_url(url.as_str()).is_ok());
        if guarded && validate_url(attempt.url().as_str()).is_err() {
            return attempt.error("Unsafe redirect target");
        }
        attempt.follow()
    })
}

pub async fn sha1_file(p: &Path) -> Res<String> {
    let p = p.to_path_buf();
    tokio::task::spawn_blocking(move || -> Res<String> {
        use std::io::Read;
        let mut f = std::fs::File::open(p)?;
        let mut h = Sha1::new();
        let mut b = vec![0u8; 65536];
        loop {
            let n = f.read(&mut b)?;
            if n == 0 {
                break;
            }
            h.update(&b[..n]);
        }
        Ok(hex::encode(h.finalize()))
    })
    .await?
}

async fn sha256_file(p: &Path) -> Res<String> {
    let p = p.to_path_buf();
    tokio::task::spawn_blocking(move || -> Res<String> {
        use std::io::Read;
        let mut f = std::fs::File::open(p)?;
        let mut h = Sha256::new();
        let mut b = vec![0u8; 65536];
        loop {
            let n = f.read(&mut b)?;
            if n == 0 {
                break;
            }
            h.update(&b[..n]);
        }
        Ok(hex::encode(h.finalize()))
    })
    .await?
}

/// SHA-1, опубликованный рядом с файлом (Maven `.sha1`). `None`, если источника
/// нет или ответ не похож на sha1 — тогда вызывающий решает, что делать.
pub async fn fetch_sha1(c: &reqwest::Client, url: &str) -> Option<String> {
    validate_url(url).ok()?;
    let r = c
        .get(format!("{url}.sha1"))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let text = r.text().await.ok()?;
    let hex = text.split_whitespace().next()?.trim();
    if hex.len() == 40 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

async fn fetch(c: &reqwest::Client, d: &Dl, on: &(dyn Fn(u64) + Send + Sync)) -> Res<()> {
    validate_url(&d.url)?;
    let r = c.get(&d.url).send().await?.error_for_status()?;
    let part = PartialFile::new(&d.path);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part.0)?;
    let mut f = tokio::fs::File::from_std(file);
    let mut h1 = d.sha1.is_some().then(Sha1::new);
    let mut h2 = d.sha256.is_some().then(Sha256::new);
    let mut got: u64 = 0;
    let mut s = r.bytes_stream();
    while let Some(ch) = s.next().await {
        let ch = ch?;
        got = got.saturating_add(ch.len() as u64);
        if got > MAX_DOWNLOAD_BYTES {
            drop(f);
            return err("Файл слишком большой");
        }
        if let Some(h) = h1.as_mut() {
            h.update(&ch);
        }
        if let Some(h) = h2.as_mut() {
            h.update(&ch);
        }
        f.write_all(&ch).await?;
        on(got);
    }
    f.flush().await?;
    drop(f);
    if let Some(want) = &d.sha1 {
        let got = h1.map(|h| hex::encode(h.finalize())).unwrap_or_default();
        if !got.eq_ignore_ascii_case(want) {
            return err("Контрольная сумма файла не совпала");
        }
    }
    if let Some(want) = &d.sha256 {
        let got = h2.map(|h| hex::encode(h.finalize())).unwrap_or_default();
        if !got.eq_ignore_ascii_case(want) {
            return err("Контрольная сумма файла не совпала");
        }
    }
    if d.sha1.is_none() && d.sha256.is_none() && d.size > 0 && got != d.size {
        return err("Размер скачанного файла не совпал");
    }
    tokio::fs::rename(&part.0, &d.path).await?;
    Ok(())
}

async fn one(c: &reqwest::Client, d: &Dl, on: &(dyn Fn(u64) + Send + Sync)) -> Res<()> {
    if let Ok(m) = tokio::fs::metadata(&d.path).await {
        let fresh = if let Some(s) = &d.sha1 {
            sha1_file(&d.path).await?.eq_ignore_ascii_case(s)
                && match &d.sha256 {
                    Some(s) => sha256_file(&d.path).await?.eq_ignore_ascii_case(s),
                    None => true,
                }
        } else if let Some(s) = &d.sha256 {
            sha256_file(&d.path).await?.eq_ignore_ascii_case(s)
        } else {
            // Без хеша доверяем только совпадению непустого размера.
            d.size > 0 && m.len() == d.size
        };
        if fresh {
            on(d.size.max(1));
            return Ok(());
        }
    }
    if let Some(p) = d.path.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
    let mut last = AppError::Msg("Ошибка загрузки".into());
    // Progress is absolute per attempt; retries must not count bytes twice.
    let reported = AtomicU64::new(0);
    let weight = d.size.max(1);
    let report = |bytes: u64| {
        let bytes = bytes.min(weight);
        let previous = reported.fetch_max(bytes, Ordering::Relaxed);
        if bytes > previous {
            on(bytes - previous);
        }
    };
    for a in 0..3u64 {
        match fetch(c, d, &report).await {
            Ok(()) => {
                report(weight);
                return Ok(());
            }
            Err(e) => {
                last = e;
                if a < 2 {
                    tokio::time::sleep(Duration::from_millis(400 * (a + 1))).await;
                }
            }
        }
    }
    Err(last)
}

/// Скачивание одиночного файла без AppHandle и без отчёта о прогрессе.
pub async fn download_file(c: &reqwest::Client, d: &Dl) -> Res<()> {
    one(c, d, &|_| {}).await
}

/// pct прогресса отображается в диапазоне lo..hi
pub async fn download_all(
    app: &AppHandle,
    c: &reqwest::Client,
    id: &str,
    items: Vec<Dl>,
    lo: f32,
    hi: f32,
) -> Res<()> {
    let total: u64 = items.iter().map(|d| d.size.max(1)).sum::<u64>().max(1);
    let done = Arc::new(AtomicU64::new(0));
    let last_emit = Arc::new(AtomicU64::new(0));
    // Only keep 16 futures active instead of spawning a task per asset.
    // Dropping the stream also cancels pending downloads.
    let mut downloads = stream::iter(items).map(|d| {
        let done = done.clone();
        let last_emit = last_emit.clone();
        async move {
            let cb = |n: u64| {
                let v = done.fetch_add(n, Ordering::Relaxed) + n;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|x| x.as_millis() as u64)
                    .unwrap_or(0);
                if now.saturating_sub(last_emit.load(Ordering::Relaxed)) > 100 {
                    last_emit.fetch_max(now, Ordering::Relaxed);
                    let _ = app.emit(
                        "progress",
                        Progress {
                            id: id.to_string(),
                            pct: lo + (hi - lo) * (v as f32 / total as f32).min(1.0),
                        },
                    );
                }
            };
            one(c, &d, &cb).await
        }
    }).buffer_unordered(DOWNLOAD_CONCURRENCY);
    while let Some(result) = downloads.next().await {
        result?;
    }
    let _ = app.emit(
        "progress",
        Progress {
            id: id.to_string(),
            pct: hi,
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_files_do_not_collide_and_are_cleaned_up() {
        let dir = std::env::temp_dir().join(format!("arbuz-download-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("same.jar");
        let first = PartialFile::new(&dest);
        let second = PartialFile::new(&dest);
        assert_ne!(first.0, second.0);
        std::fs::write(&first.0, b"one").unwrap();
        std::fs::write(&second.0, b"two").unwrap();
        drop(first);
        assert!(second.0.exists());
        drop(second);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn validate_url_allows_https_hosts() {
        assert!(validate_url("https://cdn.modrinth.com/data/x.jar").is_ok());
        assert!(validate_url("https://edge.forgecdn.net/files/1/2/x.jar").is_ok());
        assert!(validate_url("https://example.com:8443/x").is_ok());
    }

    #[test]
    fn validate_url_rejects_plain_http_and_other_schemes() {
        assert!(validate_url("http://example.com/x.jar").is_err());
        assert!(validate_url("ftp://example.com/x").is_err());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("/etc/passwd").is_err());
    }

    #[test]
    fn validate_url_rejects_local_addresses() {
        assert!(validate_url("https://127.0.0.1/x").is_err());
        assert!(validate_url("https://localhost/x").is_err());
        assert!(validate_url("https://10.0.0.5/x").is_err());
        assert!(validate_url("https://192.168.1.10/x").is_err());
        assert!(validate_url("https://169.254.169.254/latest/meta-data").is_err());
        for url in [
            "https://127.1/x",
            "https://2130706433/x",
            "https://0x7f000001/x",
            "https://LOCALHOST./x",
            "https://sub.localhost/x",
            "https://[::1]/x",
            "https://[::ffff:127.0.0.1]/x",
            "https://[fd00::1]/x",
            "https://[fe80::1]/x",
        ] {
            assert!(validate_url(url).is_err(), "{url}");
        }
        assert!(validate_url("https://[2606:4700:4700::1111]/x").is_ok());
    }
}
