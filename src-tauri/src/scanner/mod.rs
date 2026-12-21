//! Сканер модов: статический анализ jar-файлов профиля.
//!
//! Конвейер: чтение jar → улики (`evidence`) → правила (`rules`) → скоринг
//! с учётом режима → отчёт. Результаты кэшируются по SHA-256 (изменившийся
//! jar автоматически сканируется заново), хеш, найденный в каталогах, снижает
//! score, но hard-находки правил 1–5 не гасятся. Перед запуском игры стоит
//! «гейт»: в обычном режиме блокирует только danger, в усиленном — ещё и
//! моментальные красные флаги, в параноидальном — непроверенное происхождение и значимые признаки; карантин только для известных
//! вредоносных хешей.

pub(crate) mod ai_note;
pub(crate) mod cache;
pub(crate) mod classfile;
pub(crate) mod classindex;
pub(crate) mod config;
pub(crate) mod decode;
pub(crate) mod evidence;
pub(crate) mod fractureiser;
pub(crate) mod lookup;
pub(crate) mod malware_db;
pub(crate) mod quarantine;
pub(crate) mod rules;

/// Генератор безобидных синтетических jar/class для юнит-тестов сканера.
#[cfg(test)]
pub(crate) mod synthetic;

use crate::error::{err, AppError, Res};
use crate::{paths, store};
use cache::{CacheEntry, FindingDto};
use config::{ScanMode, ScannerConfig};
use malware_db::MalwareDb;
use rules::{Finding, Neighbors, ScanContext};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Strong correlated behavior is not discounted because a file is in a catalog.
const CORRELATED_THREAT_CODES: &[&str] = &["r2_credential_export", "r4_dynamic", "r5_download", "r13_infect"];

/// These capabilities are common in ordinary mods and libraries. Keep them in
/// the expandable evidence report, but never add them up as independent threats.
fn context_only(code: &str) -> bool {
    matches!(code,
        "r1_ip_url" | "r2_token" | "r2_capture" | "r3_exec" | "r4_local" | "r4_unsafe" |
        "r5_url" | "r5_download" | "r6_partial" | "r6_native" | "r6_outside" | "r6_jij" | "r7_obfuscation" |
        "r8_encoded" | "r9_domain" | "r13_infect" | "r14_system_load" | "r14_native_methods" |
        "r15_script" | "r16_fingerprint" | "r17_delayed" | "r18_hook" | "r19_setaccessible" |
        "r20_session_mixin" | "r21_duplicate" | "r21_override" | "r22_no_meta" | "r22_bare")
}

/// Префиксы классов, которые мод не должен «перекрывать» (правило 21).
const OVERRIDE_PREFIXES: &[&str] = &["net/minecraft/", "com/mojang/"];

/// Максимум имён классов, уходящих в кэш (для правил 21).
const MAX_CACHED_CLASSES: usize = 20_000;

/// Одновременных запросов к каталогам при проверке хешей.
const LOOKUP_CONCURRENCY: usize = 8;

// ---------------------------------------------------------------------------
// Отчёт
// ---------------------------------------------------------------------------

/// Уровень отчёта по одному файлу.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Suspicious,
    Danger,
}

impl Level {
    pub fn label(&self) -> &'static str {
        match self {
            Level::Ok => "чисто",
            Level::Suspicious => "подозрительно",
            Level::Danger => "опасно",
        }
    }
}

/// Отчёт сканирования одного файла контента.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModReport {
    /// Относительный путь от `minecraft/`: `mods/foo.jar`.
    pub file: String,
    /// Имя файла без расширения (имя мода из метаданных недоступно после
    /// кэширования — интерфейс подставит своё из списка контента).
    pub name: String,
    pub sha256: String,
    /// 0..100 после бонусов/штрафов режима.
    pub score: u32,
    pub level: Level,
    pub findings: Vec<FindingDto>,
    /// Хеш найден в Modrinth/CurseForge.
    pub known_hash: bool,
    pub modrinth_project: Option<String>,
    /// Каталоги были недоступны — «хеш не найден» может быть неточным.
    pub offline_lookup: bool,
    /// Локальная проверка не завершена. Политика блокировки хранится в level.
    pub incomplete: bool,
    /// Для пользователя: блокировка из-за неполной проверки, а не найденной угрозы.
    pub unverified: bool,
    /// Требуется подтверждение происхождения, а не найдены опасные признаки.
    pub origin_review_only: bool,
    /// Файл в ручных исключениях профиля: гейт его не блокирует.
    pub allowed: bool,
}

// ---------------------------------------------------------------------------
// Скоринг
// ---------------------------------------------------------------------------

/// Считает score и уровень по находкам с учётом режима.
pub(crate) fn score(
    findings: &[FindingDto],
    known_hash: bool,
    mode: ScanMode,
    cfg: &ScannerConfig,
) -> (u32, Level) {
    let t = mode.thresholds(cfg);
    // Multiple occurrences of one capability are evidence, not independent risks.
    let mut weights: HashMap<&str, (i32, bool)> = HashMap::new();
    for f in findings {
        let entry = weights.entry(f.code.as_str()).or_default();
        if f.hard && !entry.1 {
            *entry = (f.weight, true);
        } else if f.hard == entry.1 {
            entry.0 = entry.0.max(f.weight);
        }
    }
    let hard_sum: i32 = weights.values().filter(|v| v.1).map(|v| v.0).sum();
    let meaningful_soft: i32 = weights.iter()
        .filter(|(code, v)| !v.1 && !context_only(code)).map(|(_, v)| v.0).sum();
    // Soft supporting context is bounded as a family: JNI, Unsafe, process
    // creation and other common capabilities cannot jointly manufacture a threat.
    let context: i32 = weights.iter()
        .filter(|(code, v)| !v.1 && context_only(code)).map(|(_, v)| v.0).sum::<i32>().min(14);
    let critical = findings.iter().any(|f| matches!(f.code.as_str(), "r11_hash" | "r6_unreadable" | "r6_limits" | "r6_traversal"));
    let correlated = findings.iter().any(|f| f.hard && CORRELATED_THREAT_CODES.contains(&f.code.as_str()));
    let has_hard = weights.values().any(|v| v.1);

    let mut total = hard_sum + meaningful_soft + context;
    if known_hash {
        total = (total - t.modrinth_known_bonus).max(hard_sum);
    } else {
        total += t.modrinth_unknown_penalty;
    }
    let total = if critical || correlated { total.max(t.danger) } else { total };
    let total = total.clamp(0, 100) as u32;

    let level = if critical || correlated { Level::Danger } else { match mode {
        ScanMode::Paranoid => {
            // Origin policy is separate from malware evidence: unknown files
            // require review, but are NOT labelled dangerous solely for that.
            if has_hard && hard_sum >= cfg.thresholds.strict.danger {
                Level::Danger
            } else if !known_hash || has_hard || meaningful_soft > 0 {
                Level::Suspicious
            } else {
                Level::Ok
            }
        }
        ScanMode::Strict | ScanMode::Normal => {
            if total >= t.danger as u32 && has_hard {
                Level::Danger
            } else if total >= t.suspicious as u32 {
                Level::Suspicious
            } else {
                Level::Ok
            }
        }
    }};

    (total, level)
}

// ---------------------------------------------------------------------------
// Конфиги и списки
// ---------------------------------------------------------------------------

/// Читает `scanner.json` из корня данных (веса/пороги). Нет файла — дефолт.
async fn load_config() -> ScannerConfig {
    let mut cfg: ScannerConfig = store::read_json(&paths::scanner_config_file())
        .await
        .unwrap_or_default();
    if cfg.whitelist_domains.is_empty() {
        cfg.whitelist_domains = ScannerConfig::with_default_whitelist().whitelist_domains;
    }
    cfg.sanitize();
    cfg
}

/// Режим сканера: переопределение инстанса важнее глобальной настройки.
pub(crate) fn effective_mode(global: &str, instance: Option<&str>) -> ScanMode {
    let raw = instance.filter(|s| !s.is_empty()).unwrap_or(global);
    match raw {
        "strict" => ScanMode::Strict,
        "paranoid" => ScanMode::Paranoid,
        _ => ScanMode::Normal,
    }
}

/// Список ручных исключений инстанса: `scanner.json` в папке профиля.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct InstanceScanner {
    /// Разрешённые файлы: `mods/foo.jar`.
    allowed_hashes: BTreeMap<String, String>,
}

async fn load_allowed(id: &str) -> BTreeMap<String, String> {
    let sc: InstanceScanner = store::read_json(&paths::instance_scanner_json(id))
        .await
        .unwrap_or_default();
    sc.allowed_hashes
}

/// Добавляет или убирает файл из ручных исключений инстанса.
pub async fn allow_mod(id: &str, file: &str, allow: bool, sha256: Option<&str>) -> Res<()> {
    paths::validate_instance_id(id)?;
    let file = file.replace('\\', "/");
    let rel = crate::content::safe_rel(&file).filter(|rel| crate::content::rel_slash(rel) == file);
    if rel.is_none() {
        return err("Некорректный путь файла");
    }
    let mut sc: InstanceScanner = store::read_json(&paths::instance_scanner_json(id))
        .await
        .unwrap_or_default();
    if allow {
        let expected = sha256.filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| AppError::Msg("Обновите отчёт сканера".into()))?;
        let game = paths::instance_minecraft_dir(id);
        let src = game.join(rel.unwrap());
        if !src.canonicalize()?.starts_with(game.canonicalize()?) || !quarantine::matches_hash(&src, expected) {
            return err("Файл изменился, повторите сканирование");
        }
        sc.allowed_hashes.insert(file, expected.to_ascii_lowercase());
    } else {
        sc.allowed_hashes.remove(&file);
    }
    store::write_json_atomic(&paths::instance_scanner_json(id), &sc).await
}

// ---------------------------------------------------------------------------
// Сканирование
// ---------------------------------------------------------------------------

/// Один просканированный файл до скоринга.
struct Scanned {
    entry: CacheEntry,
    /// Пришёл из кэша (хеши в каталогах уже проверены).
    from_cache: bool,
    /// Каталоги были недоступны при проверке хеша.
    offline: bool,
    /// Находки правил 21 — считаются по всем jar, не кэшируются.
    neighbor_findings: Vec<Finding>,
}

/// Расширения, которые сканируем как архивы.
fn is_archive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".jar") || lower.ends_with(".zip")) && !lower.ends_with(".disabled")
}

/// Собирает архивы из папки: относительный путь от `game` -> абсолютный.
fn scan_directory(dir: &Path) -> Res<Option<std::fs::ReadDir>> {
    match std::fs::read_dir(dir) {
        Ok(entries) => Ok(Some(entries)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AppError::Msg(format!("Не удалось прочитать папку {}: {e}", dir.display()))),
    }
}

fn collect_archives(dir: &Path, game: &Path, out: &mut Vec<(String, PathBuf)>) -> Res<()> {
    let Some(rd) = scan_directory(dir)? else { return Ok(()) };
    for entry in rd {
        let path = entry.map_err(|e| AppError::Msg(format!(
            "Не удалось прочитать запись в папке {}: {e}", dir.display()
        )))?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if !is_archive(name) { continue; }
        // If a file disappeared or became unreadable since enumeration, still
        // report it as incomplete rather than quietly declaring an empty scan.
        if std::fs::metadata(&path).is_ok_and(|m| !m.is_file()) { continue; }
        if let Ok(rel) = path.strip_prefix(game) {
            out.push((crate::content::rel_slash(rel), path));
        }
    }
    Ok(())
}

fn incomplete_finding(f: &FindingDto) -> bool {
    matches!(f.code.as_str(), "r6_unreadable" | "r6_limits")
}

fn archive_coverage(findings: &[FindingDto], known: bool, mode: ScanMode, cfg: &ScannerConfig) -> (bool, bool) {
    if !findings.iter().any(incomplete_finding) {
        let partial = findings.iter().any(|f| matches!(f.code.as_str(), "r6_broken" | "r6_partial"));
        return (partial, false);
    }
    let scored: Vec<_> = findings.iter().filter(|f| !incomplete_finding(f)).cloned().collect();
    (true, score(&scored, known, mode, cfg).1 != Level::Danger)
}

fn origin_review_only(
    findings: &[FindingDto], known: bool, incomplete: bool, mode: ScanMode, cfg: &ScannerConfig,
) -> bool {
    mode == ScanMode::Paranoid
        && !known
        && !incomplete
        && score(findings, true, mode, cfg).1 == Level::Ok
}

/// Сканирует архивы перечисленных папок и возвращает отчёты под режим.
/// `do_lookup = false` пропускает проверку хешей в каталогах (тесты).
async fn scan_dirs(
    http: &reqwest::Client,
    game: &Path,
    dirs: &[PathBuf],
    cfg: &ScannerConfig,
    db: &MalwareDb,
    cf_key: Option<&str>,
    cache_dir: &Path,
    mode: ScanMode,
    do_lookup: bool,
) -> Res<Vec<ModReport>> {
    // 1. Список файлов: сами папки + датапаки внутри saves/<мир>/datapacks.
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for d in dirs {
        collect_archives(d, game, &mut files)?;
    }
    if dirs.iter().any(|d| d.ends_with("datapacks")) {
        let saves = game.join("saves");
        if let Some(rd) = scan_directory(&saves)? {
            for world in rd {
                let w = world?;
                if w.path().is_dir() {
                    collect_archives(&w.path().join("datapacks"), game, &mut files)?;
                }
            }
        }
    }
    files.sort();
    files.dedup();

    // 2. Чтение + хеши + улики + правила (без 21); кэш — без повторного
    //    разбора. Тяжёлое — в blocking-потоке, по одному файлу за раз.
    let mut scanned: Vec<Scanned> = Vec::new();
    let analysis_key = cache::analysis_key(cfg, db);
    let denied_hashes = std::sync::Arc::new(db.hashes.iter().filter_map(|value| {
        let mut bytes = [0; 32];
        hex::decode_to_slice(value, &mut bytes).ok().map(|_| bytes)
    }).collect::<std::collections::HashSet<_>>());
    for (rel, path) in &files {
        let lim = cfg.limits;
        let p = path.clone();
        let rel2 = rel.clone();
        let db2 = db.clone();
        let cfg2 = cfg.clone();
        let denied_hashes = denied_hashes.clone();
        let cache_dir2 = cache_dir.to_path_buf();
        let analysis_key = analysis_key.clone();
        let done = tokio::task::spawn_blocking(move || -> Scanned {
            use std::io::Read;
            let incomplete = |code: &str, what: &str| Scanned {
                    entry: CacheEntry::from_findings(&rel2, "", "", vec![FindingDto {
                        rule: "R6".into(), code: code.into(), weight: 100, hard: true,
                        place: rel2.clone(), what: what.into(),
                    }], Vec::new()),
                    from_cache: false,
                    offline: false,
                    neighbor_findings: Vec::new(),
                };
            let Ok(file) = std::fs::File::open(&p) else {
                return incomplete("r6_unreadable", "Не удалось открыть файл");
            };
            let Ok(meta) = file.metadata() else {
                return incomplete("r6_unreadable", "Не удалось прочитать метаданные файла");
            };
            if meta.len() > lim.max_jar_bytes {
                return incomplete("r6_limits", "Размер файла превышает лимит сканера");
            }
            let mut bytes = Vec::new();
            if file.take(lim.max_jar_bytes + 1).read_to_end(&mut bytes).is_err() {
                return incomplete("r6_unreadable", "Не удалось прочитать файл");
            }
            if bytes.len() as u64 > lim.max_jar_bytes {
                return incomplete("r6_limits", "Размер файла превышает лимит сканера");
            }
            let (sha256, sha1) = cache::hashes(&bytes);
            if let Some(mut entry) = cache::load(&cache_dir2, &sha256).filter(|e| e.analysis_key == analysis_key) {
                entry.file = rel2.clone();
                return Scanned {
                    entry,
                    from_cache: true,
                    offline: false,
                    neighbor_findings: Vec::new(),
                };
            }
            let ev = evidence::evidence_with_denylist(&bytes, &lim, &denied_hashes);
            let ctx = ScanContext {
                malware_indicators: db2.indicators.clone(),
                known_malware: db2.hashes.iter().any(|h| h.eq_ignore_ascii_case(&sha256)),
                neighbors: None,
            };
            let findings = rules::analyze(&ev, &ctx, &cfg2);
            let mut classes: Vec<String> = ev.classes.iter().map(|c| c.name.clone()).collect();
            classes.truncate(MAX_CACHED_CLASSES);
            let mut entry = CacheEntry::from_findings(
                &rel2,
                &sha256,
                &sha1,
                findings.iter().map(|f| f.to_dto()).collect(),
                classes,
            );
            entry.analysis_key = analysis_key;
            entry.fingerprint = cache::curseforge_fingerprint(&bytes);
            cache::save(&cache_dir2, &entry);
            Scanned {
                entry,
                from_cache: false,
                offline: false,
                neighbor_findings: Vec::new(),
            }
        })
        .await;
        match done {
            Ok(s) => scanned.push(s),
            Err(_) => scanned.push(Scanned {
                entry: CacheEntry::from_findings(rel, "", "", vec![FindingDto {
                    rule: "R6".into(), code: "r6_unreadable".into(), weight: 100, hard: true,
                    place: rel.clone(), what: "Сканирование файла завершилось ошибкой".into(),
                }], Vec::new()),
                from_cache: false, offline: false, neighbor_findings: Vec::new(),
            }),
        }
    }

    // 3. Проверка хешей в каталогах — только для свежепросканированных.
    if do_lookup {
        let idx: Vec<usize> = scanned
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.entry.sha256.is_empty() && !s.entry.lookup_fresh(cf_key.is_some()))
            .map(|(i, _)| i)
            .collect();
        use futures_util::stream::{self, StreamExt};
        let results: Vec<(usize, lookup::LookupResult)> = stream::iter(idx)
            .map(|i| {
                let e = &scanned[i].entry;
                let sha1 = e.sha1.clone();
                let key = cf_key.map(str::to_string);
                let fingerprint = e.fingerprint;
                async move {
                    let r = lookup::by_hash(http, &sha1, fingerprint, key.as_deref()).await;
                    (i, r)
                }
            })
            .buffer_unordered(LOOKUP_CONCURRENCY)
            .collect()
            .await;
        for (i, r) in results {
            {
                let e = &mut scanned[i].entry;
                e.modrinth_found = r.modrinth_found;
                e.modrinth_project = r.modrinth_project.clone();
                e.curseforge_found = r.curseforge_found;
                e.lookup_offline = r.offline;
                e.lookup_cf = cf_key.is_some();
                e.lookup_at = cache::now_secs();
            }
            scanned[i].offline = r.offline;
            cache::save(cache_dir, &scanned[i].entry.clone());
        }
    }

    // 4. Правила 21: дубли классов между модами и перекрытие классов игры.
    let mut owner: HashMap<&str, usize> = HashMap::new();
    let mut neighbors: Vec<Neighbors> = (0..scanned.len()).map(|_| Neighbors::default()).collect();
    for (i, s) in scanned.iter().enumerate() {
        for class in &s.entry.classes {
            if OVERRIDE_PREFIXES.iter().any(|p| class.starts_with(p)) && neighbors[i].overrides.len() < 3
                && !neighbors[i].overrides.contains(class) {
                neighbors[i].overrides.push(class.clone());
            }
            if let Some(&j) = owner.get(class.as_str()) {
                if j != i {
                    for (from, other) in [(i, j), (j, i)] {
                        let dup = &mut neighbors[from].duplicated;
                        if dup.len() < 3 && !dup.iter().any(|(x, _)| x == class) {
                            dup.push((class.clone(), scanned[other].entry.file.clone()));
                        }
                    }
                }
            } else {
                owner.insert(class.as_str(), i);
            }
        }
    }
    let mut neighbor_findings: Vec<Vec<Finding>> = vec![Vec::new(); scanned.len()];
    for (i, nb) in neighbors.into_iter().enumerate() {
        if !nb.duplicated.is_empty() || !nb.overrides.is_empty() {
            let ctx = ScanContext {
                malware_indicators: Vec::new(),
                known_malware: false,
                neighbors: Some(nb),
            };
            // Пустые улики: сработают только правила 21 по соседям.
            let ev = evidence::JarEvidence::default();
            neighbor_findings[i] = rules::analyze(&ev, &ctx, cfg);
        }
    }
    for (i, s) in scanned.iter_mut().enumerate() {
        s.neighbor_findings = std::mem::take(&mut neighbor_findings[i]);
    }

    // 5. Скоринг и отчёты.
    Ok(scanned
        .into_iter()
        .map(|s| {
            let known = s.entry.modrinth_found || s.entry.curseforge_found;
            let mut findings = s.entry.findings.clone();
            findings.extend(s.neighbor_findings.iter().map(|f| f.to_dto()));
            let (total, level) = score(&findings, known, mode, cfg);
            let (incomplete, unverified) = archive_coverage(&findings, known, mode, cfg);
            let name = s
                .entry
                .file
                .rsplit('/')
                .next()
                .unwrap_or(&s.entry.file)
                .trim_end_matches(".jar")
                .trim_end_matches(".zip")
                .to_string();
            let origin_review_only = origin_review_only(&findings, known, incomplete, mode, cfg);
            ModReport {
                file: s.entry.file.clone(),
                name,
                sha256: s.entry.sha256.clone(),
                score: total,
                level,
                findings,
                known_hash: known,
                modrinth_project: s.entry.modrinth_project.clone(),
                offline_lookup: s.offline || s.entry.lookup_offline,
                incomplete,
                unverified,
                origin_review_only,
                allowed: false,
            }
        })
        .collect())
}

/// Полный скан контента профиля под режим (глобальный + переопределение
/// инстанса). Используется командой для интерфейса и гейтом запуска.
pub async fn scan_instance(
    state: &crate::state::AppState,
    id: &str,
) -> Res<Vec<ModReport>> {
    paths::validate_instance_id(id)?;
    let inst = store::read_instance(id).await?;
    let (global_mode, cf_key) = {
        let g = state.config.lock().await;
        (
            g.scanner_mode.clone(),
            if g.curseforge_api_key.is_empty() {
                None
            } else {
                Some(g.curseforge_api_key.clone())
            },
        )
    };
    let mode = effective_mode(&global_mode, inst.scanner_mode.as_deref());

    let cfg = load_config().await;
    let db_path = paths::malware_db_file();
    let db = tokio::task::spawn_blocking(move || malware_db::load(&db_path)).await?;
    let game = paths::instance_minecraft_dir(id);
    if scan_directory(&game)?.is_none() {
        return err("Не найдена папка игры для проверки");
    }

    let mut dirs = vec![game.join("mods")];
    if mode != ScanMode::Normal {
        dirs.push(game.join("config"));
        dirs.push(game.join("resourcepacks"));
        dirs.push(game.join("shaderpacks"));
        dirs.push(game.join("datapacks"));
    }

    let mut reports = scan_dirs(
        &state.http,
        &game,
        &dirs,
        &cfg,
        &db,
        cf_key.as_deref(),
        &paths::scanner_cache_dir(),
        mode,
        true,
    )
    .await?;
    let allowed = load_allowed(id).await;
    for r in &mut reports {
        r.allowed = allowed.get(&r.file).is_some_and(|h| h == &r.sha256)
            && !r.findings.iter().any(|f| matches!(f.code.as_str(), "r11_hash" | "r6_unreadable" | "r6_limits" | "r6_traversal"));
    }
    reports.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.file.cmp(&b.file)));
    Ok(reports)
}

/// Гейт перед запуском: сканирует контент и решает, пускать ли игру.
/// `Err` — запуск остановлен с перечнем файлов; в параноидальном режиме
/// заблокированные файлы переносятся в карантин.
pub async fn launch_gate(state: &crate::state::AppState, id: &str, scan_override: bool) -> Res<()> {
    let enabled = state.config.lock().await.scanner_enabled;
    if !enabled {
        return Ok(());
    }
    let reports = scan_instance(state, id).await?;
    let mode = {
        let g = state.config.lock().await;
        let inst_mode = store::read_instance(id).await.ok().and_then(|i| i.scanner_mode);
        effective_mode(&g.scanner_mode, inst_mode.as_deref())
    };

    let blocked: Vec<&ModReport> = reports
        .iter()
        .filter(|r| {
            !r.allowed
                && (!scan_override || mode == ScanMode::Paranoid || r.findings.iter().any(|f| matches!(f.code.as_str(), "r11_hash" | "r6_unreadable" | "r6_limits" | "r6_traversal")))
                && r.level != Level::Ok
                && (mode == ScanMode::Paranoid || r.level == Level::Danger)
        })
        .collect();
    if blocked.is_empty() {
        return Ok(());
    }

    // Параноидальный режим: переносим заблокированное в карантин.
    let mut quarantined = 0;
    if mode == ScanMode::Paranoid {
        let game = paths::instance_minecraft_dir(id);
        let qdir = paths::instance_quarantine_dir(id);
        for b in &blocked {
            if !b.findings.iter().any(|f| f.code == "r11_hash") {
                continue;
            }
            let src = game.join(&b.file);
            if b.file.starts_with("mods/") && quarantine::matches_hash(&src, &b.sha256) {
                let name = src.file_name().and_then(|n| n.to_str()).unwrap_or("mod.jar");
                if quarantine::move_file(&src, &qdir, name).is_ok() {
                    quarantined += 1;
                }
            }
        }
    }

    let critical = blocked.iter().any(|r| r.findings.iter().any(|f| matches!(f.code.as_str(), "r11_hash" | "r6_unreadable" | "r6_limits" | "r6_traversal")));
    let list: Vec<String> = blocked
        .iter()
        .map(|b| if b.unverified {
            format!("{} — архив не удалось проверить", b.name)
        } else if b.origin_review_only {
            format!("{} — происхождение файла требует подтверждения", b.name)
        } else {
            format!("{} — {}, score {}", b.name, b.level.label(), b.score)
        })
        .collect();
    let note = if quarantined > 0 {
        format!(" В карантин перенесено файлов: {quarantined}. Остальные не перемещались.")
    } else {
        String::new()
    };
    let prefix = if critical { "Запуск заблокирован: опасный или непроверенный архив" } else { "Запуск остановлен сканером модов" };
    Err(AppError::Msg(format!(
        "{prefix}: {}.{} Подробности — во вкладке «Сканер».",
        list.join(", "),
        note
    )))
}

// ---------------------------------------------------------------------------
// Карантин: обёртки для команд
// ---------------------------------------------------------------------------

pub async fn quarantine_list(id: &str) -> Res<Vec<String>> {
    paths::validate_instance_id(id)?;
    quarantine::list(&paths::instance_quarantine_dir(id))
}

pub async fn quarantine_restore(id: &str, name: &str) -> Res<()> {
    paths::validate_instance_id(id)?;
    quarantine::restore(
        &paths::instance_quarantine_dir(id),
        &paths::instance_minecraft_dir(id).join("mods"),
        name,
    )
}

pub async fn quarantine_delete(id: &str, name: &str) -> Res<()> {
    paths::validate_instance_id(id)?;
    quarantine::remove(&paths::instance_quarantine_dir(id), name)
}

impl Finding {
    /// DTO для кэша и IPC.
    pub(crate) fn to_dto(&self) -> FindingDto {
        FindingDto {
            rule: self.rule.to_string(),
            code: self.code.to_string(),
            weight: self.weight,
            hard: self.hard,
            place: self.place.clone(),
            what: self.what.clone(),
        }
    }
}

/// ИИ-заметка по одному моду: только для suspicious/danger и только при
/// включённом переключателе. Статический вердикт не меняется.
pub async fn ai_note_for(
    state: &crate::state::AppState,
    id: &str,
    file: &str,
    lang: &str,
) -> Res<ai_note::AiNote> {
    let ai_on = state.config.lock().await.ai_scanner;
    if !ai_on {
        return err("ИИ-этап сканера выключен в настройках");
    }
    let reports = scan_instance(state, id).await?;
    let r = reports
        .iter()
        .find(|r| r.file == file)
        .ok_or_else(|| AppError::Msg("Файл не найден в отчёте сканера".into()))?;
    if r.level == Level::Ok || r.unverified || r.origin_review_only {
        return err("ИИ-заметка доступна только для подозрительных файлов");
    }
    let findings: Vec<(String, String, i32, String)> = r
        .findings
        .iter()
        .map(|f| (f.rule.clone(), f.what.clone(), f.weight, f.place.clone()))
        .collect();
    ai_note::note(
        &r.file,
        &r.sha256,
        r.known_hash,
        r.score,
        r.level.label(),
        &findings,
        lang,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::config::ScannerConfig;
    use super::synthetic::{jar, ClassBuilder};
    use super::*;

    fn dto(rule: &str, code: &str, weight: i32, hard: bool) -> FindingDto {
        FindingDto {
            rule: rule.into(),
            code: code.into(),
            weight,
            hard,
            place: "x".into(),
            what: "тест".into(),
        }
    }

    /// Harmless class-file fixtures: constant pool only, no executable payload,
    /// no access to accounts, network, filesystem or process execution.
    #[test]
    fn synthetic_threat_and_control_matrix() {
        let cfg = ScannerConfig::with_default_whitelist();
        let meta = ("fabric.mod.json".into(), br#"{"id":"fixture","version":"1.0","description":"inert scanner fixture"}"#.to_vec());
        let sample = |name: &str, c: ClassBuilder| (name.to_owned(), jar(&[meta.clone(), ("fixture/Main.class".into(), c.build())]));
        let credential = || ClassBuilder::new("fixture/Main").method_ref("net/minecraft/client/session/Session", "getAccessToken", "()Ljava/lang/String;");
        let send = |c: ClassBuilder| c.method_ref("java/net/HttpURLConnection", "getOutputStream", "()Ljava/io/OutputStream;");
        let cases = vec![
            (sample("account-export", send(credential()).string("https://collector.invalid/test")), true),
            (sample("account-file-export", send(ClassBuilder::new("fixture/Main").string("launcher_accounts.json")
                .method_ref("java/nio/file/Files", "readAllBytes", "(Ljava/nio/file/Path;)[B")).string("https://collector.invalid/test")), true),
            (sample("download-execute", ClassBuilder::new("fixture/Main").string("https://payload.invalid/test.exe")
                .method_ref("java/net/URL", "openStream", "()Ljava/io/InputStream;")
                .method_ref("java/nio/file/Files", "copy", "(Ljava/io/InputStream;Ljava/nio/file/Path;)J")
                .method_ref("java/lang/ProcessBuilder", "start", "()Ljava/lang/Process;")), true),
            (sample("remote-code", ClassBuilder::new("fixture/Main").string("https://payload.invalid/lib.jar")
                .method_ref("java/net/URLClassLoader", "<init>", "([Ljava/net/URL;)V")), true),
            (sample("archive-rewrite", ClassBuilder::new("fixture/Main").string("mods/example.jar")
                .method_ref("java/util/zip/ZipFile", "getInputStream", "(Ljava/util/zip/ZipEntry;)Ljava/io/InputStream;")
                .method_ref("java/util/zip/ZipOutputStream", "putNextEntry", "(Ljava/util/zip/ZipEntry;)V")), true),
            (sample("browser-data-export", send(ClassBuilder::new("fixture/Main").string("Chrome/User Data/Login Data")
                .method_ref("java/nio/file/Files", "readAllBytes", "(Ljava/nio/file/Path;)[B")).string("https://collector.invalid/test")), true),
            (sample("encoded-endpoint", send(credential()).string("aHR0cHM6Ly9jb2xsZWN0b3IuaW52YWxpZC90ZXN0")), true),
            (sample("decode-and-load", ClassBuilder::new("fixture/Main").string("fixture.class")
                .method_ref("java/lang/Class", "getResourceAsStream", "(Ljava/lang/String;)Ljava/io/InputStream;")
                .method_ref("java/util/Base64", "decode", "([B)[B")
                .method_ref("java/lang/ClassLoader", "defineClass", "([BII)Ljava/lang/Class;")), true),
            (("nested-threat".into(), jar(&[meta.clone(), ("fixture/Main.class".into(), ClassBuilder::new("fixture/Main").build()),
                ("META-INF/jars/test.jar".into(), jar(&[("fixture/Nested.class".into(),
                    send(ClassBuilder::new("fixture/Nested").method_ref("net/minecraft/client/session/Session", "getAccessToken", "()Ljava/lang/String;"))
                    .string("https://collector.invalid/test").build())]))])), true),
            (("unrelated-classes".into(), jar(&[meta.clone(), ("fixture/Main.class".into(), credential().build()),
                ("fixture/Network.class".into(), send(ClassBuilder::new("fixture/Network")).string("https://collector.invalid/test").build())])), false),
            (sample("decode-resource-only", ClassBuilder::new("fixture/Main").string("fixture.class")
                .method_ref("java/lang/Class", "getResourceAsStream", "(Ljava/lang/String;)Ljava/io/InputStream;")
                .method_ref("java/util/Base64", "decode", "([B)[B")), false),
            (sample("account-local", credential()), false),
            (sample("official-login", send(credential()).string("https://api.minecraftservices.com/test")), false),
            (sample("network-only", send(ClassBuilder::new("fixture/Main")).string("https://collector.invalid/test")), false),
            (sample("mod-updater", ClassBuilder::new("fixture/Main").string("mods/example.jar")
                .method_ref("java/nio/file/Files", "copy", "(Ljava/io/InputStream;Ljava/nio/file/Path;)J")), false),
            (sample("ordinary-native", ClassBuilder::new("fixture/Main").native_method("nativeCall", "()V")
                .method_ref("java/lang/System", "loadLibrary", "(Ljava/lang/String;)V")
                .method_ref("java/lang/Runtime", "addShutdownHook", "(Ljava/lang/Thread;)V")), false),
            (sample("shell-compatibility-option", ClassBuilder::new("fixture/Main").string("-EncodedCommand")
                .method_ref("java/lang/ProcessBuilder", "start", "()Ljava/lang/Process;")), false),
            (sample("process-builder-only", ClassBuilder::new("fixture/Main")
                .method_ref("java/lang/ProcessBuilder", "<init>", "([Ljava/lang/String;)V")), false),
        ];
        let mut failures = Vec::new();
        for ((name, bytes), positive) in cases {
            if let Ok(dir) = std::env::var("ARBUZ_FIXTURE_DIR") {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(Path::new(&dir).join(format!("{name}.jar")), &bytes).unwrap();
            }
            let ev = evidence::evidence_from_bytes(&bytes, &cfg.limits);
            assert_eq!(ev.classes.len(), if matches!(name.as_str(), "nested-threat" | "unrelated-classes") { 2 } else { 1 }, "{name}: class parse");
            assert!(ev.classes[0].declared_methods.is_empty() || name == "ordinary-native");
            let findings: Vec<_> = rules::analyze(&ev, &ScanContext::default(), &cfg).iter().map(Finding::to_dto).collect();
            for known in [false, true] {
                for mode in [ScanMode::Normal, ScanMode::Strict] {
                    let (value, level) = score(&findings, known, mode, &cfg);
                    eprintln!("{name} known={known} {mode:?}: {level:?} {value}");
                    if positive && level != Level::Danger || !positive && level != Level::Ok {
                        failures.push(format!("{name} known={known} {mode:?}: {level:?} {value}"));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn unparsed_code_is_not_reported_clean() {
        let cfg = ScannerConfig::with_default_whitelist();
        let bytes = jar(&[("fixture/Main.class".into(), b"not a class".to_vec())]);
        let ev = evidence::evidence_from_bytes(&bytes, &cfg.limits);
        let findings: Vec<_> = rules::analyze(&ev, &ScanContext::default(), &cfg).iter().map(Finding::to_dto).collect();
        assert_eq!(score(&findings, true, ScanMode::Normal, &cfg).1, Level::Danger);
    }

    #[test]
    fn webhook_literal_is_not_a_verdict() {
        let cfg = ScannerConfig::with_default_whitelist();
        let cls = ClassBuilder::new("fixture/Main").string("https://discord.com/api/webhooks/0/fixture").build();
        let bytes = jar(&[("fixture/Main.class".into(), cls)]);
        let ev = evidence::evidence_from_bytes(&bytes, &cfg.limits);
        let findings: Vec<_> = rules::analyze(&ev, &ScanContext::default(), &cfg).iter().map(Finding::to_dto).collect();
        assert!(findings.iter().any(|f| f.code == "r1_exfil"));
        for known in [false, true] {
            for mode in [ScanMode::Normal, ScanMode::Strict] {
                assert_ne!(score(&findings, known, mode, &cfg).1, Level::Danger);
            }
        }
    }

    #[test]
    fn normal_mode_score_with_modrinth_bonus() {
        let cfg = ScannerConfig::with_default_whitelist();
        // Мягкая находка 30 + известный хеш: 30-50 -> 0, suspicious (35) не достигнут.
        let (sc, lv) = score(&[dto("R9", "r9_domain", 30, false)], true, ScanMode::Normal, &cfg);
        assert_eq!(sc, 0);
        assert_eq!(lv, Level::Ok);
    }

    #[test]
    fn repeated_capability_is_not_independent_evidence() {
        let cfg = ScannerConfig::with_default_whitelist();
        let items = vec![dto("R3", "r3_exec", 18, false); 100];
        assert_eq!(score(&items, true, ScanMode::Normal, &cfg), (0, Level::Ok));
    }

    #[test]
    fn incomplete_archive_cannot_be_trusted_by_catalog_hash() {
        let cfg = ScannerConfig::with_default_whitelist();
        for mode in [ScanMode::Normal, ScanMode::Strict, ScanMode::Paranoid] {
            assert_eq!(score(&[dto("R6", "r6_limits", 1, false)], true, mode, &cfg).1, Level::Danger);
        }
    }

    #[test]
    fn hard_findings_are_not_canceled_by_modrinth() {
        let cfg = ScannerConfig::with_default_whitelist();
        let (sc, lv) = score(&[dto("R1", "r1_exfil", 45, true)], true, ScanMode::Normal, &cfg);
        assert_eq!(sc, 45);
        assert_eq!(lv, Level::Suspicious);
        // Две hard-находки = 85 -> danger даже при известном хеше.
        let (sc2, lv2) = score(
            &[dto("R1", "r1_exfil", 45, true), dto("R2", "r2_theft", 40, true)],
            true,
            ScanMode::Normal,
            &cfg,
        );
        assert_eq!(sc2, 85);
        assert_eq!(lv2, Level::Danger);
    }

    #[test]
    fn strict_mode_instant_blocks_and_unknown_penalty() {
        let cfg = ScannerConfig::with_default_whitelist();
        // Нативная библиотека известного мода — не доказательство угрозы.
        let (_, lv) = score(&[dto("R6", "r6_native", 20, false)], true, ScanMode::Strict, &cfg);
        assert_eq!(lv, Level::Ok);
        // Неизвестный хеш: 6 + 20 = 26 — ниже порогов.
        let (sc, lv) = score(&[dto("R9", "r9_domain", 6, false)], false, ScanMode::Strict, &cfg);
        assert_eq!(sc, 26);
        assert_eq!(lv, Level::Ok);
    }

    #[test]
    fn paranoid_requires_known_clean_hash() {
        let cfg = ScannerConfig::with_default_whitelist();
        assert_eq!(score(&[], true, ScanMode::Paranoid, &cfg).1, Level::Ok);
        // Неизвестный даже чистый мод заблокирован.
        assert_eq!(score(&[], false, ScanMode::Paranoid, &cfg).1, Level::Suspicious);
        // Известный мод с обычной возможностью — ok.
        assert_eq!(
            score(&[dto("R16", "r16_fingerprint", 8, false)], true, ScanMode::Paranoid, &cfg).1,
            Level::Ok
        );
        // Известный с красным флагом — danger.
        assert_eq!(
            score(&[dto("R4", "r4_dynamic", 30, true)], true, ScanMode::Paranoid, &cfg).1,
            Level::Danger
        );
    }

    #[test]
    fn effective_mode_prefers_instance() {
        assert_eq!(effective_mode("normal", Some("strict")), ScanMode::Strict);
        assert_eq!(effective_mode("paranoid", None), ScanMode::Paranoid);
        assert_eq!(effective_mode("paranoid", Some("")), ScanMode::Paranoid);
        assert_eq!(effective_mode("мусор", None), ScanMode::Normal);
    }

    /// Полный конвейер на временной папке: чистый мод, опасный мод и кэш.
    /// Сеть выключена (`do_lookup = false`) — тест не ходит наружу.
    #[tokio::test]
    async fn scan_dirs_reports_and_caches() {
        let dir = std::env::temp_dir().join(format!("arbuz-scan-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = dir.join("minecraft");
        let mods = game.join("mods");
        std::fs::create_dir_all(&mods).unwrap();

        let clean = jar(&[
            (
                "fabric.mod.json".into(),
                r#"{"id":"good","version":"1.0","description":"хороший"}"#.as_bytes().to_vec(),
            ),
            ("com/good/Main.class".into(), ClassBuilder::new("com/good/Main").build()),
        ]);
        std::fs::write(mods.join("good-mod.jar"), clean).unwrap();

        let evil_cls = ClassBuilder::new("com/evil/E")
            .string("https://discord.com/api/webhooks/1/abc")
            .method_ref("java/lang/Runtime", "exec", "(Ljava/lang/String;)Ljava/lang/Process;")
            .build();
        let evil = jar(&[
            (
                "fabric.mod.json".into(),
                r#"{"id":"evil","version":"1.0","description":"плохой"}"#.as_bytes().to_vec(),
            ),
            ("com/evil/E.class".into(), evil_cls),
        ]);
        std::fs::write(mods.join("evil-mod.jar"), evil).unwrap();

        let http = reqwest::Client::new();
        let cfg = ScannerConfig::with_default_whitelist();
        let db = MalwareDb::default();
        let cache_dir = dir.join("cache");
        let reports = scan_dirs(&http, &game, &[mods.clone()], &cfg, &db, None, &cache_dir, ScanMode::Normal, false).await.unwrap();

        assert_eq!(reports.len(), 2, "оба мода в отчёте");
        let evil_r = reports.iter().find(|r| r.file.contains("evil")).expect("evil");
        let good_r = reports.iter().find(|r| r.file.contains("good")).expect("good");
        assert!(evil_r.findings.iter().any(|f| f.rule == "R1" && !f.hard));
        assert!(evil_r.findings.iter().any(|f| f.rule == "R3"));
        // Хешей в каталогах не проверяли -> обычный режим без штрафа.
        assert!(good_r.findings.is_empty(), "чистый мод без находок: {:?}", good_r.findings);
        assert_eq!(good_r.level, Level::Ok);

        // Повторный прогон берёт находки из кэша по sha256.
        let reports2 = scan_dirs(&http, &game, &[mods], &cfg, &db, None, &cache_dir, ScanMode::Normal, false).await.unwrap();
        let evil2 = reports2.iter().find(|r| r.file.contains("evil")).expect("evil2");
        assert!(evil2.findings.iter().any(|f| f.rule == "R1" && !f.hard));
        assert_eq!(evil2.sha256, evil_r.sha256);

        let _ = std::fs::remove_dir_all(&dir);
    }

    // Empty-method class fixtures. The denylist is seeded only inside this test;
    // no actual malware, code execution, network or credentials are involved.
    #[tokio::test]
    async fn local_denylist_covers_bundled_jars_and_cache() {
        let tmp = crate::content::transaction::ScratchDir::new(&std::env::temp_dir(), "scanner-denylist").unwrap();
        let mods = tmp.path().join("mods");
        std::fs::create_dir(&mods).unwrap();
        let sample = jar(&[("a/A.class".into(), ClassBuilder::new("a/A").string("ARBUZ_INERT_SAMPLE").build())]);
        let control = jar(&[("b/B.class".into(), ClassBuilder::new("b/B").string("ARBUZ_INERT_CONTROL").build())]);
        let bundle = |data: Vec<u8>| jar(&[
            ("fabric.mod.json".into(), br#"{"id":"fixture","version":"1","description":"Inert scanner fixture"}"#.to_vec()),
            ("META-INF/jars/library.jar".into(), data),
        ]);
        let db = MalwareDb { hashes: vec![cache::hashes(&sample).0.to_ascii_uppercase()], ..Default::default() };
        std::fs::write(mods.join("bundled.jar"), bundle(sample.clone())).unwrap();
        std::fs::write(mods.join("clean.jar"), bundle(control)).unwrap();
        std::fs::write(mods.join("renamed.jar"), sample).unwrap();

        let http = reqwest::Client::new();
        let cfg = ScannerConfig::with_default_whitelist();
        let cache_dir = tmp.path().join("cache");
        for mode in [ScanMode::Normal, ScanMode::Strict, ScanMode::Paranoid] {
            let reports = scan_dirs(&http, tmp.path(), &[mods.clone()], &cfg, &db, None,
                &cache_dir, mode, false).await.unwrap();
            assert_eq!(reports.len(), 3);
            for name in ["bundled", "renamed"] {
                let report = reports.iter().find(|r| r.name == name).unwrap();
                assert_eq!(report.level, Level::Danger, "{name} in {mode:?}");
                assert!(report.findings.iter().any(|f| f.code == "r11_hash"));
            }
            let control = reports.iter().find(|r| r.name == "clean").unwrap();
            assert_ne!(control.level, Level::Danger);
            assert!(!control.incomplete);
            assert!(!control.findings.iter().any(|f| f.code == "r11_hash"));
        }
    }

    /// Изменившийся jar меняет sha256 -> кэш не попадает.
    #[tokio::test]
    async fn changed_jar_is_rescanned() {
        let dir = std::env::temp_dir().join(format!("arbuz-scan-chg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = dir.join("minecraft");
        let mods = game.join("mods");
        std::fs::create_dir_all(&mods).unwrap();

        let v1 = jar(&[("fabric.mod.json".into(), br#"{"id":"x","description":"d"}"#.to_vec())]);
        std::fs::write(mods.join("x.jar"), v1).unwrap();
        let http = reqwest::Client::new();
        let cfg = ScannerConfig::with_default_whitelist();
        let cache_dir = dir.join("cache");
        let r1 = scan_dirs(&http, &game, &[mods.clone()], &cfg, &MalwareDb::default(), None, &cache_dir, ScanMode::Normal, false).await.unwrap();
        let first_sha = r1[0].sha256.clone();

        let v2 = jar(&[("fabric.mod.json".into(), br#"{"id":"x","description":"d2"}"#.to_vec())]);
        std::fs::write(mods.join("x.jar"), v2).unwrap();
        let r2 = scan_dirs(&http, &game, &[mods], &cfg, &MalwareDb::default(), None, &cache_dir, ScanMode::Normal, false).await.unwrap();
        assert_ne!(r2[0].sha256, first_sha);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_origin_is_not_described_as_malware() {
        let cfg = ScannerConfig::with_default_whitelist();
        let minor = [dto("R6", "r6_jij", 20, false)];
        assert!(origin_review_only(&minor, false, false, ScanMode::Paranoid, &cfg));
        assert_eq!(score(&minor, false, ScanMode::Paranoid, &cfg).1, Level::Suspicious);
        assert!(!origin_review_only(&minor, false, true, ScanMode::Paranoid, &cfg));
        assert!(!origin_review_only(&minor, true, false, ScanMode::Paranoid, &cfg));
        let confirmed = [dto("R11", "r11_hash", 100, true)];
        assert!(!origin_review_only(&confirmed, false, false, ScanMode::Paranoid, &cfg));
    }

    #[test]
    fn scan_write_block_remains_when_archive_cannot_be_read() {
        let cfg = ScannerConfig::with_default_whitelist();
        let finding = dto("R6", "r6_unreadable", 100, true);
        let findings = [finding];
        assert_eq!(score(&findings, false, ScanMode::Normal, &cfg).1, Level::Danger);
        assert_eq!(archive_coverage(&findings, false, ScanMode::Normal, &cfg), (true, true));
    }

    #[test]
    fn partial_archive_coverage_does_not_change_launch_severity() {
        let cfg = ScannerConfig::with_default_whitelist();
        for code in ["r6_broken", "r6_partial"] {
            let findings = vec![dto("R6", code, 12, false)];
            assert_eq!(archive_coverage(&findings, true, ScanMode::Normal, &cfg), (true, false));
            assert_eq!(score(&findings, true, ScanMode::Normal, &cfg).1, Level::Ok);
        }
    }

    #[tokio::test]
    async fn archive_coverage_rejects_non_directory_without_returning_a_clean_report() {
        let tmp = crate::content::transaction::ScratchDir::new(&std::env::temp_dir(), "scanner-test").unwrap();
        let live = tmp.path().join("mods");
        std::fs::write(&live, b"not a directory").unwrap();
        let cfg = ScannerConfig::with_default_whitelist();
        let db = MalwareDb::default();
        let http = reqwest::Client::new();
        let report = scan_dirs(&http, tmp.path(), &[live], &cfg, &db, None,
            &tmp.path().join("cache"), ScanMode::Normal, false).await;
        assert!(report.unwrap_err().to_string().contains("Не удалось прочитать папку"));
    }

    /// Отладка на реальном jar: ARBUZ_SCAN_JAR=/путь/к/mod.jar cargo test
    /// dump_real_jar -- --ignored --nocapture. Показывает все находки правил.
    #[tokio::test]
    #[ignore = "нужен путь к jar в ARBUZ_SCAN_JAR"]
    async fn dump_real_jar() {
        let path = std::env::var("ARBUZ_SCAN_JAR").expect("ARBUZ_SCAN_JAR");
        let bytes = std::fs::read(&path).expect("read jar");
        let cfg = ScannerConfig::with_default_whitelist();
        let ev = evidence::evidence_from_bytes(&bytes, &cfg.limits);
        let ctx = ScanContext::default();
        let findings = rules::analyze(&ev, &ctx, &cfg);
        println!("== {} : классов {}, записей {}", path, ev.classes.len(), ev.entries.len());
        let sum: i32 = findings.iter().map(|f| f.weight).sum();
        for f in &findings {
            println!("{:>3}  {}  [{}]  {}  @ {}", f.weight, f.rule, f.code, f.what, f.place);
        }
        println!("== сумма весов: {sum}");
    }
}
