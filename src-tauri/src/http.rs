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
use tokio::io::{AsyncWriteExt, BufWriter};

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

const INACTIVE_PART_AGE: Duration = Duration::from_secs(60 * 60);
const JRE_STAGE_OWNER: &str = ".arbuz-jre-owner-v1";

fn jre_stage_id(path: &Path) -> Option<&str> {
    let id = path.file_name()?.to_str()?.strip_prefix(".arbuz-jre-")?;
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

fn jre_owner_body(path: &Path, pid: u32) -> Option<String> {
    Some(format!("ArbuzLauncher/JRE/1 {pid} {}\n", jre_stage_id(path)?))
}

/// Record ownership before writing a JRE archive or any extracted file.
pub(crate) fn mark_jre_stage(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let body = jre_owner_body(path, std::process::id())
        .ok_or_else(|| std::io::Error::other("Некорректная временная папка Java"))?;
    let mut file = std::fs::OpenOptions::new().create_new(true).write(true)
        .open(path.join(JRE_STAGE_OWNER))?;
    file.write_all(body.as_bytes())?;
    file.sync_all()
}

fn jre_stage_owner(path: &Path, now: std::time::SystemTime) -> Option<u32> {
    fn is_old_plain(metadata: &std::fs::Metadata, now: std::time::SystemTime) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 { return false; }
        }
        !metadata.file_type().is_symlink()
            && metadata.modified().ok().and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age >= INACTIVE_PART_AGE)
    }

    let root = std::fs::symlink_metadata(path).ok()?;
    if !root.is_dir() || !is_old_plain(&root, now) || !jre_stage_has_no_backup(path) {
        return None;
    }
    let owner = path.join(JRE_STAGE_OWNER);
    let meta = std::fs::symlink_metadata(&owner).ok()?;
    if !meta.is_file() || meta.len() > 128 || !is_old_plain(&meta, now) {
        return None;
    }
    let body = std::fs::read_to_string(owner).ok()?;
    let pid = body.split_ascii_whitespace().nth(1)?.parse::<u32>().ok()?;
    (pid != 0 && body == jre_owner_body(path, pid)?).then_some(pid)
}

fn jre_stage_has_no_backup(path: &Path) -> bool {
    // Installation may have died between moving its previous runtime and
    // publishing the replacement. That backup must never be treated as trash.
    std::fs::symlink_metadata(path.join("previous"))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn prune_abandoned_jre_stage(path: &Path, now: std::time::SystemTime, active: &impl Fn(u32) -> bool) -> bool {
    let Some(pid) = jre_stage_owner(path, now) else { return false; };
    if pid == std::process::id() || active(pid) || jre_stage_owner(path, now) != Some(pid) {
        return false;
    }
    // remove_dir_all does not descend into symlinks/junctions under the stage.
    std::fs::remove_dir_all(path).is_ok()
}

fn partial_owner(name: &str) -> Option<u32> {
    let (base, seq) = name.strip_prefix('.')?.strip_suffix(".part")?.rsplit_once('.')?;
    let (file, pid) = base.rsplit_once('.')?;
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) ||
       seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seq.parse::<u64>().ok()?;
    let asset_object = file.len() == 40 && file.bytes().all(|b| b.is_ascii_hexdigit());
    let known_artifact = [".jar", ".json", ".xml", ".zip", ".tar.gz"]
        .iter().any(|suffix| file.len() > suffix.len() && file.ends_with(suffix));
    if !(asset_object || known_artifact) {
        return None;
    }
    pid.parse().ok().filter(|pid| *pid != 0)
}

/// Recover abandoned game downloads without touching other user content or
/// a partial that may still belong to an active process.
pub(crate) fn prune_stale_game_downloads() {
    use crate::paths;
    let runtimes = paths::runtimes_dir();
    let mut roots = vec![
        paths::versions_dir(),
        paths::shared_dir().join("mojang-versions"),
        paths::libraries_dir(),
        paths::assets_dir(),
        paths::installers_dir(),
    ];
    let processes = std::cell::OnceCell::new();
    let active = |pid| {
        let processes = processes.get_or_init(|| {
            let mut sys = sysinfo::System::new();
            sys.refresh_processes();
            sys
        });
        // If process enumeration is unavailable, skip rather than guessing.
        processes.process(sysinfo::Pid::from_u32(std::process::id())).is_none()
            || processes.process(sysinfo::Pid::from_u32(pid)).is_some()
    };
    let now = std::time::SystemTime::now();
    // Don't walk third-party Java installs or an old runtime recovery copy.
    // Existing unmarked stages get only the previous .part cleanup.
    if let Ok(entries) = std::fs::read_dir(runtimes) {
        for path in entries.flatten().map(|entry| entry.path()) {
            if jre_stage_id(&path).is_some()
                && !prune_abandoned_jre_stage(&path, now, &active)
                && jre_stage_has_no_backup(&path) {
                roots.push(path);
            }
        }
    }
    prune_inactive_partials(&roots, now, active);
}

fn prune_inactive_partials(roots: &[PathBuf], now: std::time::SystemTime, active: impl Fn(u32) -> bool) {
    for root in roots {
        for entry in walkdir::WalkDir::new(root).min_depth(1).follow_root_links(false)
            .follow_links(false).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() { continue; }
            let Some(pid) = entry.file_name().to_str().and_then(partial_owner) else { continue; };
            if pid == std::process::id() { continue; }
            let path = entry.path();
            let stale = |m: std::fs::Metadata| {
                m.is_file() && m.modified().ok().and_then(|at| now.duration_since(at).ok())
                    .is_some_and(|age| age >= INACTIVE_PART_AGE)
            };
            if std::fs::symlink_metadata(path).is_ok_and(stale) && !active(pid)
                && std::fs::symlink_metadata(path).is_ok_and(stale) {
                let _ = std::fs::remove_file(path);
            }
        }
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

fn file_digests(p: &Path, want_sha1: bool, want_sha256: bool) -> Res<(Option<String>, Option<String>)> {
    use std::io::Read;
    let mut file = std::fs::File::open(p)?;
    let mut sha1 = want_sha1.then(Sha1::new);
    let mut sha256 = want_sha256.then(Sha256::new);
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let bytes = &buffer[..n];
        if let Some(hash) = sha1.as_mut() {
            hash.update(bytes);
        }
        if let Some(hash) = sha256.as_mut() {
            hash.update(bytes);
        }
    }
    Ok((
        sha1.map(|hash| hex::encode(hash.finalize())),
        sha256.map(|hash| hex::encode(hash.finalize())),
    ))
}

pub async fn sha1_file(p: &Path) -> Res<String> {
    let path = p.to_path_buf();
    tokio::task::spawn_blocking(move || {
        file_digests(&path, true, false).map(|(sha1, _)| sha1.unwrap_or_default())
    }).await?
}

pub(crate) async fn sha256_file(p: &Path) -> Res<String> {
    let path = p.to_path_buf();
    tokio::task::spawn_blocking(move || {
        file_digests(&path, false, true).map(|(_, sha256)| sha256.unwrap_or_default())
    }).await?
}

fn cached_download(path: &Path, sha1: Option<&str>, sha256: Option<&str>, size: u64) -> Res<bool> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(false);
    };
    if sha1.is_none() && sha256.is_none() {
        return Ok(size > 0 && meta.len() == size);
    }
    let (actual_sha1, actual_sha256) = file_digests(path, sha1.is_some(), sha256.is_some())?;
    let matches = |expected: Option<&str>, actual: Option<String>| match expected {
        Some(expected) => actual.is_some_and(|actual| actual.eq_ignore_ascii_case(expected)),
        None => true,
    };
    Ok(matches(sha1, actual_sha1) && matches(sha256, actual_sha256))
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
    let mut f = BufWriter::with_capacity(64 * 1024, tokio::fs::File::from_std(file));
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
    one_with_mirrors(c, d, &[], on).await
}

async fn one_with_mirrors(c: &reqwest::Client, d: &Dl, mirrors: &[String], on: &(dyn Fn(u64) + Send + Sync)) -> Res<()> {
    let path = d.path.clone();
    let sha1 = d.sha1.clone();
    let sha256 = d.sha256.clone();
    let size = d.size;
    if tokio::task::spawn_blocking(move || cached_download(&path, sha1.as_deref(), sha256.as_deref(), size)).await?? {
        on(size.max(1));
        return Ok(());
    }
    if let Some(p) = d.path.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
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
    let report_fn = &report;
    try_download_sources(d,mirrors,|candidate|async move { fetch(c, &candidate, report_fn).await }).await?;
    report(weight);
    Ok(())
}

async fn try_download_sources<F,Fut>(original:&Dl,mirrors:&[String],mut attempt:F)->Res<()>
where F: FnMut(Dl)->Fut, Fut: std::future::Future<Output=Res<()>>
{
    let mut last = AppError::Msg("Ошибка загрузки".into());
    let attempts = 3.max(mirrors.len() + 1);
    for a in 0..attempts {
        let mut candidate = original.clone();
        if let n @ 1.. = a % (mirrors.len()+1) { candidate.url=mirrors[n-1].clone(); }
        match attempt(candidate).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last=e;
                if a+1<attempts && a>=mirrors.len() {
                    tokio::time::sleep(Duration::from_millis(400 * (a.min(2) as u64 + 1))).await;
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
    download_all_with_mirrors(app, c, id, items, &std::collections::BTreeMap::new(), lo, hi).await
}

pub(crate) async fn download_all_with_mirrors(app: &AppHandle, c: &reqwest::Client, id:&str,
    items:Vec<Dl>, mirrors:&std::collections::BTreeMap<PathBuf,Vec<String>>, lo:f32, hi:f32) -> Res<()> {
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
            one_with_mirrors(c, &d, mirrors.get(&d.path).map(Vec::as_slice).unwrap_or_default(), &cb).await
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
    fn cached_download_checks_both_digests_without_trusting_the_file_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cached.jar");
        let bytes = b"launcher download cache fixture";
        let sha1 = hex::encode(Sha1::digest(bytes)).to_ascii_uppercase();
        let sha256 = hex::encode(Sha256::digest(bytes));
        assert!(!cached_download(&path, Some(&sha1), Some(&sha256), 1).unwrap());
        std::fs::write(&path, bytes).unwrap();
        assert!(cached_download(&path, Some(&sha1), Some(&sha256), 1).unwrap());
        assert!(!cached_download(&path, Some(&sha1), Some("invalid"), bytes.len() as u64).unwrap());
        assert!(cached_download(&path, None, None, bytes.len() as u64).unwrap());
        assert!(!cached_download(&path, None, None, 0).unwrap());
    }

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
    fn old_orphan_downloads_are_pruned_without_touching_live_or_unowned_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("libraries");
        std::fs::create_dir(&cache).unwrap();
        let now = std::time::SystemTime::now();
        let current = std::process::id();
        let live = if current == 1 { 2 } else { 1 };
        let gone = if current == 4 { 5 } else { 4 };
        let fixtures = [
            (format!(".demo.jar.{gone}.3.part"), true, false),
            (format!(".{}.{gone}.4.part", "a".repeat(40)), true, false),
            (format!(".demo.jar.{live}.2.part"), true, true),
            (format!(".demo.jar.{current}.4.part"), true, true),
            (format!(".demo.jar.{gone}.7.part"), false, true),
            (format!(".notes.txt.{gone}.4.part"), true, true),
            (format!("notes.jar.{gone}.4.part"), true, true),
            (format!(".notes.jar.{gone}.no.part"), true, true),
            ("demo.jar".into(), true, true),
        ];
        for (name, old, _) in &fixtures {
            let f = std::fs::File::create(cache.join(name)).unwrap();
            if *old { f.set_modified(now - INACTIVE_PART_AGE * 2).unwrap(); }
        }
        let external = dir.path().join("untargeted");
        std::fs::create_dir(&external).unwrap();
        let untouched = external.join(format!(".demo.jar.{gone}.5.part"));
        let external_file = std::fs::File::create(&untouched).unwrap();
        external_file.set_modified(now - INACTIVE_PART_AGE * 2).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&external, cache.join("external-link")).unwrap();

        // Simulate retry from another process. A successful target file already
        // exists next to the abandoned part; the current owner is not consulted.
        prune_inactive_partials(std::slice::from_ref(&cache), now, |pid| {
            assert_ne!(pid, current);
            pid == live
        });
        for (name, _, retained) in fixtures {
            assert_eq!(cache.join(&name).exists(), retained, "{name}");
        }
        assert!(untouched.is_file());
    }

    #[test]
    fn old_owned_jre_extraction_is_pruned_but_recovery_and_other_folders_survive() {
        let parent = tempfile::tempdir().unwrap();
        let current = std::process::id();
        let dead = if current == 2 { 3 } else { 2 };
        let live = if current == 4 { 5 } else { 4 };
        let stage = |owner: Option<u32>| {
            let stage = crate::paths::TempDir::new_in(parent.path(), "jre").unwrap();
            if let Some(pid) = owner {
                mark_jre_stage(stage.path()).unwrap();
                if pid != current {
                    std::fs::write(stage.path().join(JRE_STAGE_OWNER),
                        jre_owner_body(stage.path(), pid).unwrap()).unwrap();
                }
            }
            std::fs::write(stage.path().join("java17.tar.gz"), b"completed archive").unwrap();
            std::fs::create_dir(stage.path().join("unpacked")).unwrap();
            std::fs::write(stage.path().join("unpacked/fixture"), b"partial extraction").unwrap();
            stage
        };
        let abandoned = stage(Some(dead));
        let active = stage(Some(live));
        let own = stage(Some(current));
        let old_format = stage(None);
        let recovery = stage(Some(dead));
        std::fs::create_dir(recovery.path().join("previous")).unwrap();
        std::fs::write(recovery.path().join("previous/fixture"), b"original runtime").unwrap();
        let malformed = stage(Some(dead));
        std::fs::copy(abandoned.path().join(JRE_STAGE_OWNER), malformed.path().join(JRE_STAGE_OWNER)).unwrap();
        let unrelated = parent.path().join("java17");
        std::fs::create_dir(&unrelated).unwrap();
        std::fs::write(unrelated.join("keep"), b"not ours").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&unrelated, abandoned.path().join("unpacked/external")).unwrap();
        let now = std::time::SystemTime::now();
        let later = now + INACTIVE_PART_AGE * 2;
        let is_active = |pid| pid == live;
        assert!(!prune_abandoned_jre_stage(abandoned.path(), now, &is_active), "fresh stage");
        assert!(prune_abandoned_jre_stage(abandoned.path(), later, &is_active));
        assert!(!abandoned.path().exists());
        for retained in [active, own, old_format, recovery, malformed] {
            assert!(!prune_abandoned_jre_stage(retained.path(), later, &is_active));
            assert!(retained.path().join("java17.tar.gz").is_file());
        }
        assert_eq!(std::fs::read(unrelated.join("keep")).unwrap(), b"not ours");
    }

    #[tokio::test]
    async fn alternate_mirror_reuses_identical_hash_and_destination() {
        let source=Dl {url:"https://first.example/test".into(),path:PathBuf::from("mods/a.jar"),
            sha1:Some("a".repeat(40)),sha256:None,size:64};
        let second=String::from("https://second.example/test");
        let mut called=vec![];
        try_download_sources(&source,std::slice::from_ref(&second),|candidate| {
            assert_eq!(candidate.path,source.path);assert_eq!(candidate.sha1,source.sha1);assert_eq!(candidate.size,source.size);
            called.push(candidate.url.clone());
            std::future::ready(if candidate.url==source.url {err("first URL failed verification")} else {Ok(())})
        }).await.unwrap();
        assert_eq!(called,[source.url,second]);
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
