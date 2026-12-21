//! Анализатор логов и крашей: правила, журнал запусков и отчёт для поддержки.
//!
//! Правила лежат в `log-rules.json` рядом с данными лаунчера. Если файла нет,
//! используется встроенный набор. Это позволяет обновлять правила без выпуска
//! новой версии лаунчера.

use crate::error::{err, Res};
use crate::paths;
use crate::store;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use tauri::Manager;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LogFix {
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    /// error | warn | info
    pub severity: String,
    /// Подстроки, хотя бы одна из которых включает правило (регистр не важен).
    pub patterns: Vec<String>,
    /// When present, all these terms and a matching pattern must occur on
    /// the same line. Older rules without the field keep their OR semantics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub line_requires: Vec<String>,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub fixes: Vec<LogFix>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LogFinding {
    pub id: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    pub fixes: Vec<LogFix>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub instance_id: String,
    pub started: u64,
    pub ended: u64,
    pub exit_code: Option<i32>,
    pub log: Option<String>,
    pub crash: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LogAnalysis {
    pub found: bool,
    pub file: Option<String>,
    pub findings: Vec<LogFinding>,
    pub journal: Vec<RunRecord>,
    pub journal_warnings: Vec<String>,
}

static STARTS: Lazy<Mutex<HashMap<String, u64>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn rules_file() -> PathBuf {
    paths::root().join("log-rules.json")
}

fn journal_dir(id: &str) -> PathBuf {
    paths::root().join("logs").join("journal").join(id)
}

fn fix(kind: &str, label: &str) -> LogFix {
    LogFix {
        kind: kind.into(),
        label: label.into(),
        value: None,
    }
}

/// Встроенные правила. Их можно заменить файлом `log-rules.json`.
fn default_rules() -> Vec<Rule> {
    fn r(
        id: &str,
        severity: &str,
        patterns: &[&str],
        title: &str,
        detail: &str,
        fixes: &[(&str, &str)],
    ) -> Rule {
        Rule {
            id: id.into(),
            severity: severity.into(),
            patterns: patterns.iter().map(|s| s.to_string()).collect(),
            line_requires: Vec::new(),
            title: title.into(),
            detail: detail.into(),
            fixes: fixes.iter().map(|(k, l)| fix(k, l)).collect(),
        }
    }
    vec![
        r("oom", "error", &["outofmemoryerror", "java heap space", "gc overhead limit exceeded"], "Не хватает памяти", "Игра упёрлась в лимит ОЗУ. Увеличьте максимальную память профиля или уменьшите количество модов.", &[("increase_ram", "Увеличить память на 2 ГБ")]),
        r("direct-buffer", "warn", &["direct buffer memory", "unable to allocate"], "Не хватает прямой памяти", "Много модов с буферами. Увеличьте память и проверьте аргументы JVM.", &[("increase_ram", "Увеличить память")]),
        r("java-version", "error", &["unsupportedclassversionerror", "class file version", "requires java"], "Неподходящая версия Java", "Мод или загрузчик собран под другую версию Java. Сбросьте Java на рекомендованную для этой версии игры.", &[("reset_java", "Сбросить Java")]),
        r("java-missing", "error", &["could not find java", "java is not recognized", "no such file or directory: java"], "Java не найдена", "Лаунчер не смог запустить Java. Установите JRE или укажите путь вручную.", &[("reset_java", "Сбросить Java")]),
        r("mixin-apply", "error", &["mixin apply failed", "mixinapplyerror", "mixin transformer error"], "Ошибка Mixin", "Один из модов не смог применить Mixin. Отключите мод из стека или проверьте его версию.", &[("open_conflicts", "Проверить конфликты")]),
        r("mixin-invalid", "error", &["invalidmixin", "mixin config", "mixin.invalid"], "Некорректный Mixin-конфиг", "Мод содержит битый Mixin-конфиг. Переустановите мод или отключите его.", &[("open_conflicts", "Проверить конфликты")]),
        r("mod-resolution", "error", &["incompatible mod set", "mod resolution failed", "mod resolution encountered an incompatible"], "Несовместимый набор модов", "Загрузчик не смог собрать набор модов: конфликт версий или зависимостей.", &[("open_conflicts", "Открыть анализатор конфликтов")]),
        r("missing-dependency", "error", &["missing dependency", "requires any version of", "requires version", "depends on"], "Не хватает зависимости", "Одному из модов нужна библиотека или другой мод, которых нет в сборке.", &[("open_conflicts", "Найти зависимость")]),
        r("duplicate-mod", "warn", &["duplicate mod", "found duplicate", "multiple versions"], "Дубликаты модов", "В папке mods лежит несколько версий одного мода. Оставьте одну.", &[("open_conflicts", "Открыть конфликты")]),
        r("glfw", "error", &["glfw error", "failed to create window", "failed to initialize glfw"], "Ошибка создания окна", "Проблема с GLFW/OpenGL. Обновите драйвер видеокарты и проверьте, что игра не запущена в несовместимом режиме.", &[("update_driver", "Как обновить драйвер")]),
        r("opengl-context", "error", &["opengl context", "could not create opengl", "failed to create opengl", "wglcreatecontext"], "Не создаётся OpenGL-контекст", "Драйвер видеокарты не даёт игре создать OpenGL-контекст. Обновите драйвер или переключитесь на дискретную видеокарту.", &[("update_driver", "Обновить драйвер")]),
        r("pixel-format", "error", &["pixel format not accelerated", "does not support opengl", "unsupported opengl"], "Нет аппаратного OpenGL", "Система не поддерживает нужный OpenGL. Установите драйвер видеокарты, а не универсальный.", &[("update_driver", "Обновить драйвер")]),
        r("access-violation", "error", &["exception_access_violation", "sigsegv", "fatal error has been detected by the java runtime"], "Сбой нативной части", "JVM или драйвер упал на нативном уровне. Часто это драйвер видеокарты или несовместимый мод с нативными библиотеками.", &[("open_crash_reports", "Открыть crash-reports")]),
        r("hs-err", "error", &["hs_err_pid", "problematic frame"], "Аварийный отчёт JVM", "JVM сохранила hs_err-файл. В нём указан problematic frame — драйвер или нативный мод.", &[("open_crash_reports", "Открыть отчёт")]),
        r("corrupt-jar", "error", &["invalid loc header", "zipException", "corrupt", "unexpected end of zip"], "Битый файл мода", "Один из jar-файлов повреждён. Удалите его и скачайте заново.", &[("open_conflicts", "Найти битый мод")]),
        r("file-not-found", "warn", &["java.io.filenotfoundexception", "no such file or directory"], "Файл не найден", "Мод или конфиг ссылается на отсутствующий файл. Проверьте папку config и переустановите мод.", &[("open_configs", "Открыть конфиги")]),
        r("access-denied", "error", &["accessdeniedexception", "permission denied", "access is denied"], "Нет доступа к файлу", "Антивирус или права Windows мешают чтению файла. Добавьте папку игры в исключения.", &[("open_instance", "Открыть папку игры")]),
        r("disk-full", "error", &["no space left on device", "not enough space", "disk full"], "Мало места на диске", "Освободите место или перенесите папку игры на другой диск.", &[("open_instance", "Открыть папку игры")]),
        r("reserve-memory", "error", &["could not reserve enough space", "unable to create new native thread"], "Не удалось выделить память", "Слишком большой -Xmx или мало свободной памяти. Уменьшите максимальную память профиля.", &[("open_memory_settings", "Настроить память")]),
        r("metaspace", "warn", &["metaspace", "permgen space"], "Переполнение Metaspace", "Увеличьте память и проверьте аргументы JVM: слишком много классов от модов.", &[("increase_ram", "Увеличить память")]),
        r("watchdog", "warn", &["watchdog", "server thread stuck", "timed out"], "Зависание потока", "Игра или сервер завис. Проверьте моды на утечки и уменьшите количество сущностей/чанков.", &[("open_conflicts", "Проверить моды")]),
        r("network", "warn", &["connection timed out", "connect timed out", "failed to download", "sockettimeoutexception"], "Проблема с сетью", "Не удалось скачать файл или подключиться. Проверьте интернет и прокси в настройках.", &[("check_network", "Проверить сеть")]),
        r("ssl", "warn", &["sslhandshakeexception", "certificate", "pkix"], "Ошибка TLS", "Проблема с сертификатом или системным временем. Проверьте дату и прокси.", &[("check_network", "Проверить сеть")]),
        r("unknown-host", "warn", &["unknownhostexception", "no such host", "name or service not known"], "Неизвестный хост", "DNS не смог разрешить адрес. Проверьте интернет или смените DNS.", &[("check_network", "Проверить сеть")]),
        r("auth-down", "warn", AUTH_DOWN_PATTERNS, "Серверы входа недоступны", "Mojang/Microsoft временно недоступны. Попробуйте позже или войдите заново.", &[("relogin", "Войти заново")]),
        r("invalid-session", "warn", &["invalid session", "invalid token", "401 unauthorized"], "Сессия истекла", "Токен входа больше не действует. Войдите в аккаунт заново.", &[("relogin", "Войти заново")]),
        r("world-corrupt", "error", WORLD_CORRUPTION_PATTERNS, "Повреждённый мир", "Мир или чанк повреждён. Сделайте резервную копию и попробуйте восстановить из backup.", &[("backup_world", "Открыть папку миров")]),
        r("registry", "error", &["registry remapping", "missing registry", "unknown registry"], "Ошибка реестра", "Мод удалил или переименовал registry-элемент. Не удаляйте моды из существующего мира без необходимости.", &[("open_conflicts", "Проверить моды")]),
        { let mut rule = r("optifine-sodium", "warn", OPTIMIZER_CONFLICT_PATTERNS, "OptiFine и Sodium вместе", "Эти моды конфликтуют. Оставьте один оптимизатор.", &[("open_conflicts", "Открыть конфликты")]);
          rule.line_requires = vec!["optifine".into(), "sodium".into()]; rule },
        r("stack-overflow", "error", &["stackoverflowerror"], "Переполнение стека", "Рекурсия в моде или несовместимая версия. Отключите подозрительный мод.", &[("open_conflicts", "Проверить моды")]),
        r("loader-version", "error", LOADER_MISMATCH_PATTERNS, "Неподходящий загрузчик", "Версия загрузчика не подходит к версии игры или модам. Сверьте настройки профиля и требования модов.", &[("open_loader_settings", "Проверить версию загрузчика")]),
        r("mod-loading", "error", &["mod loading error", "failed to load mod", "error loading mod"], "Ошибка загрузки мода", "Один из модов не загрузился. Смотрите строку Caused by и отключите виновника.", &[("open_conflicts", "Найти мод")]),
        r("exception-thread", "warn", &["exception in thread"], "Исключение в потоке", "В логе есть исключение. Откройте полный отчёт и проверьте стек.", &[("open_crash_reports", "Открыть отчёт")]),
        r("fatal", "error", &["a fatal error", "fatal error"], "Критическая ошибка", "Игра завершилась с критической ошибкой. Проверьте crash-report.", &[("open_crash_reports", "Открыть отчёт")]),
    ]
}

const WORLD_CORRUPTION_PATTERNS: &[&str] = &["corrupted chunk", "failed to load chunk",
    "error loading chunk", "failed to load world", "corrupt chunk data"];

const AUTH_DOWN_PATTERNS: &[&str] = &["authentication servers down", "authentication servers are down",
    "authentication servers are currently not reachable", "authentication servers are unavailable",
    "authenticationunavailableexception"];
const OPTIMIZER_CONFLICT_PATTERNS: &[&str] = &["incompatible", "conflicts with", "not compatible",
    "cannot be loaded together", "cannot be used together"];

const LOADER_MISMATCH_PATTERNS: &[&str] = &[
    "incompatible loader",
    "incompatible fabric loader",
    "incompatible forge version",
    "incompatible neoforge version",
    "requires a newer version of fabric loader",
    "requires a newer version of forge",
    "requires a newer version of neoforge",
    "not compatible with fabric loader",
];

fn normalize_legacy_rules(list: &mut [Rule]) {
    for rule in &mut *list {
        if rule.id == "auth-down" {
            let n = rule.patterns.len();
            rule.patterns.retain(|p| !matches!(p.trim().to_ascii_lowercase().as_str(), "authserver" | "sessionserver"));
            if n != rule.patterns.len() {
                for &p in AUTH_DOWN_PATTERNS {
                    if !rule.patterns.iter().any(|old| old.eq_ignore_ascii_case(p)) { rule.patterns.push(p.into()); }
                }
            }
        } else if rule.id == "world-corrupt" {
            let count = rule.patterns.len();
            rule.patterns.retain(|p| !matches!(p.trim().to_ascii_lowercase().as_str(), "datafixerupper" | "chunk load"));
            if count != rule.patterns.len() {
                for &p in WORLD_CORRUPTION_PATTERNS {
                    if !rule.patterns.iter().any(|old| old.eq_ignore_ascii_case(p)) { rule.patterns.push(p.into()); }
                }
            }
        } else if rule.id == "optifine-sodium" {
            rule.patterns.retain(|p| !matches!(p.trim().to_ascii_lowercase().as_str(), "sodium" | "optifine"));
            if rule.patterns.is_empty() {
                rule.patterns = OPTIMIZER_CONFLICT_PATTERNS.iter().map(|p| (*p).to_owned()).collect();
                rule.line_requires = vec!["optifine".into(), "sodium".into()];
            }
        }
    }
    for rule in list.iter_mut().filter(|r| r.id == "reserve-memory") {
        for action in &mut rule.fixes {
            if action.kind == "increase_ram" {
                *action = fix("open_memory_settings","Настроить память");
            }
        }
    }
    for rule in list.iter_mut().filter(|r| r.id == "loader-version") {
        rule.patterns.retain(|p| !matches!(
            p.trim().to_ascii_lowercase().as_str(),
            "fabric loader" | "forge version" | "neoforge version"
        ));
        if rule.patterns.is_empty() {
            rule.patterns = LOADER_MISMATCH_PATTERNS.iter().map(|s| s.to_string()).collect();
        }
        let mut changed_fix = false;
        for fix in rule.fixes.iter_mut().filter(|f| f.kind == "reinstall_loader") {
            fix.kind = "open_loader_settings".to_owned();
            fix.label = "Проверить версию загрузчика".to_owned();
            changed_fix = true;
        }
        if changed_fix {
            rule.detail = "Сверьте версию загрузчика в профиле с требованиями Minecraft и модов.".to_owned();
        }
    }
}

fn load_rules() -> Vec<Rule> {
    if let Ok(raw) = std::fs::read_to_string(rules_file()) {
        if let Ok(mut list) = serde_json::from_str::<Vec<Rule>>(&raw) {
            list.retain(|r| !r.id.is_empty() && !r.patterns.is_empty());
            if !list.is_empty() {
                normalize_legacy_rules(&mut list);
                return list;
            }
        }
    }
    default_rules()
}

type LogSource = Option<(PathBuf, &'static str)>;

fn newest_log(id: &str) -> std::io::Result<LogSource> {
    newest_log_in(&paths::instance_minecraft_dir(id))
}

pub(crate) fn newest_log_in(game: &Path) -> std::io::Result<LogSource> {
    let mut best = None;
    let mut recent_crash_report = None;
    let mut add = |path: PathBuf, source: &'static str, rank: u8| -> std::io::Result<()> {
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() => {
                let key = (m.modified()?, rank, path, source);
                if source == "crash-report" && recent_crash_report.as_ref().is_none_or(|old| &key > old) {
                    recent_crash_report = Some(key.clone());
                }
                if best.as_ref().is_none_or(|old| &key > old) { best = Some(key); }
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        Ok(())
    };
    add(game.join("logs/latest.log"), "latest-log", 2)?;
    add(game.join("logs/debug.log"), "debug-log", 0)?;
    match std::fs::read_dir(game.join("crash-reports")) {
        Ok(rd) => for entry in rd {
            let path = entry?.path();
            if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("txt")) {
                add(path, "crash-report", 1)?;
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    match std::fs::read_dir(game) {
        Ok(rd) => for entry in rd {
            let path = entry?.path();
            if crate::crash::is_hs_err(&path) { add(path, "hs-err", 3)?; }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let (Some((log_time, _, log, "latest-log" | "debug-log")),
            Some((report_time, _, report, source))) = (&best, recent_crash_report) {
        // Vanilla can append the path after writing the detail report. Keep
        // a genuinely later launch, but follow a matching same-run epilogue.
        if log_time.duration_since(report_time).is_ok_and(|age| age.as_secs() <= 30)
            && log_refers_to_report(log, &report) {
            return Ok(Some((report, source)));
        }
    }
    Ok(best.map(|(_, _, path, source)| (path, source)))
}

fn log_refers_to_report(log: &Path, report: &Path) -> bool {
    let Some(filename) = report.file_name().and_then(|n| n.to_str()) else { return false; };
    let Ok(mut file) = std::fs::File::open(log) else { return false; };
    let Ok(len) = file.metadata().map(|m| m.len()) else { return false; };
    const TAIL: u64 = 16_384;
    if file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).is_err() { return false; }
    let mut bytes = Vec::new();
    if file.take(TAIL).read_to_end(&mut bytes).is_err() { return false; }
    let name = filename.to_ascii_lowercase();
    String::from_utf8_lossy(&bytes).lines().any(|line| {
        let line = line.to_ascii_lowercase();
        let Some((_, rest)) = line.split_once("crash report saved to") else { return false; };
        let path = rest.trim().trim_end_matches(['"', '\'']);
        path.strip_suffix(&name).is_some_and(|p| p.is_empty() || p.ends_with(['/', '\\', ' ', ':', '"', '\'']))
    })
}

fn read_capped(path: &Path, max: usize) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut bytes = Vec::new();
    if len <= max as u64 {
        file.take(max as u64).read_to_end(&mut bytes)?;
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    let head = max / 4;
    let tail = max - head;
    (&mut file).take(head as u64).read_to_end(&mut bytes)?;
    let head = String::from_utf8_lossy(&bytes).into_owned();
    bytes.clear();
    file.seek(SeekFrom::Start(len - tail as u64))?;
    file.take(tail as u64).read_to_end(&mut bytes)?;
    Ok(format!("{head}\n[... часть лога опущена ...]\n{}", String::from_utf8_lossy(&bytes)))
}

/// Применяет правила к тексту лога.
pub fn analyze_text(text: &str) -> Vec<LogFinding> {
    analyze_with_rules(text, load_rules())
}

fn analyze_with_rules(text: &str, rules: Vec<Rule>) -> Vec<LogFinding> {
    let low = text.to_lowercase();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for rule in rules {
        if !seen.insert(rule.id.clone()) {
            continue;
        }
        let pats: Vec<_> = rule.patterns.iter().filter(|p| !p.is_empty()).map(|p| p.to_lowercase()).collect();
        let matches = |s: &str| pats.iter().any(|p| s.contains(p));
        let found = if rule.line_requires.is_empty() { matches(&low) } else {
            let required: Vec<_> = rule.line_requires.iter().map(|p| p.to_lowercase()).collect();
            low.lines().any(|line| required.iter().all(|p| line.contains(p)) && matches(line))
        };
        if found {
            out.push(LogFinding {
                id: rule.id,
                severity: rule.severity,
                title: rule.title,
                detail: rule.detail,
                fixes: rule.fixes,
            });
        }
    }
    out.sort_by_key(|f| match f.severity.as_str() {
        "error" => 0,
        "warn" => 1,
        _ => 2,
    });
    out
}

pub async fn analyze(id: &str) -> Res<LogAnalysis> {
    paths::validate_instance_id(id)?;
    let source = newest_log(id)?;
    analyze_source(id, source.as_ref().map(|(p, _)| p.as_path())).await
}

async fn analyze_source(id: &str, path: Option<&Path>) -> Res<LogAnalysis> {
    let history = read_journal(&journal_dir(id)).await;
    let (file, findings) = if let Some(path) = path {
        let text = read_capped(path, 2_000_000)?;
        (path.file_name().map(|s| s.to_string_lossy().to_string()), analyze_text(&text))
    } else {
        (None, Vec::new())
    };
    Ok(LogAnalysis { found: path.is_some(), file, findings, journal: history.records, journal_warnings: history.warnings })
}

#[derive(Default)]
struct JournalRead {
    records: Vec<RunRecord>,
    warnings: Vec<String>,
}

impl JournalRead {
    fn warn(&mut self, warning: String) {
        // Keep the report bounded even for a directory full of broken entries.
        const LIMIT: usize = 10;
        if self.warnings.len() < LIMIT {
            self.warnings.push(warning);
        } else if self.warnings.len() == LIMIT {
            self.warnings.push("Другие записи журнала тоже недоступны.".into());
        }
    }
}

async fn read_journal(dir: &Path) -> JournalRead {
    let mut out = JournalRead::default();
    let mut rd = match tokio::fs::read_dir(dir).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
            && tokio::fs::symlink_metadata(dir).await.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => return out,
        Err(e) => {
            out.warn(format!("Не удалось открыть журнал запусков: {e}"));
            return out;
        }
    };
    loop {
        let entry = match rd.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(e) => {
                out.warn(format!("Не удалось прочитать все записи журнала: {e}"));
                break;
            }
        };
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "json") { continue; }
        let name = entry.file_name();
        let data = match tokio::fs::read_to_string(&path).await {
            Ok(data) => data,
            Err(e) => {
                out.warn(format!("{}: {e}", name.to_string_lossy()));
                continue;
            }
        };
        match serde_json::from_str::<RunRecord>(&data) {
            Ok(r) => out.records.push(r),
            Err(e) => out.warn(format!("{}: {e}", name.to_string_lossy())),
        }
    }
    out.records.sort_by(|a, b| b.started.cmp(&a.started));
    out.records.truncate(50);
    out
}

/// The legacy array-only IPC can't represent partial results. Don't turn
/// damage into success here; the analyzer exposes usable rows and warnings.
pub async fn journal(id: &str) -> Res<Vec<RunRecord>> {
    let history = read_journal(&journal_dir(id)).await;
    if history.warnings.is_empty() { Ok(history.records) }
    else { err(history.warnings.join("\n")) }
}

pub fn journal_start(id: &str) {
    if let Ok(mut g) = STARTS.lock() {
        g.insert(id.to_string(), now());
    }
}

pub async fn journal_finish(id: &str, exit_code: Option<i32>) -> Res<()> {
    let Some(started) = STARTS.lock().ok().and_then(|mut g| g.remove(id)) else {
        return Ok(()); // A cancelled or failed preparation is not a play session.
    };
    let dir = journal_dir(id);
    tokio::fs::create_dir_all(&dir).await?;
    let file = dir.join(format!("{started}-{}-{}.json", now(), uuid::Uuid::new_v4().simple()));
    let record = RunRecord {
        instance_id: id.to_string(),
        started,
        ended: now(),
        exit_code,
        log: newest_log(id).ok().flatten().map(|(p, _)| p.to_string_lossy().to_string()),
        crash: if exit_code.unwrap_or(0) != 0 {
            Some("Игра завершилась с ненулевым кодом".into())
        } else {
            None
        },
    };
    crate::sync::write_bytes_atomic(&file, &serde_json::to_vec_pretty(&record)?).await?;
    Ok(())
}

fn redact(text: &str) -> String {
    let mut s = text.to_string();
    let patterns = [
        r"(?i)(token|access[_-]?token|authorization|bearer)\s*[:=]\s*\S+",
        r"(?i)(password|passwd|pwd)\s*[:=]\s*\S+",
        r"[A-Za-z]:\\[^\s\]\)]+",
        r"/home/[^\s\]\)]+",
        r"/Users/[^\s\]\)]+",
        r"\b\d{1,3}(?:\.\d{1,3}){3}\b",
        r"\b[0-9a-fA-F]{32}\b",
    ];
    for p in patterns {
        if let Ok(re) = Regex::new(p) {
            s = re.replace_all(&s, "<скрыто>").to_string();
        }
    }
    s
}

pub async fn support_report(id: &str) -> Res<String> {
    let inst = store::read_instance(id).await?;
    let source = newest_log(id)?;
    let analysis = analyze_source(id, source.as_ref().map(|(path, _)| path.as_path())).await?;
    let mut out = String::new();
    out.push_str("Arbuz Launcher — отчёт для поддержки\n");
    out.push_str(&format!(
        "Профиль: {} · {} {} · {}\n",
        inst.name,
        inst.loader.label(),
        inst.mc_version,
        inst.loader_version.as_deref().unwrap_or("—")
    ));
    out.push_str(&format!("Лог: {}\n\n", analysis.file.as_deref().unwrap_or("не найден")));
    if !analysis.found {
        out.push_str("Нет лога для анализа.\n");
    } else if analysis.findings.is_empty() {
        out.push_str("Правила не нашли явных проблем.\n");
    } else {
        out.push_str("Найденные проблемы:\n");
        for f in &analysis.findings {
            out.push_str(&format!("- [{}] {}: {}\n", f.severity, f.title, f.detail));
        }
    }
    out.push_str("\nПоследние запуски:\n");
    for r in analysis.journal.iter().take(10) {
        out.push_str(&format!(
            "- {} → {}, код {:?}\n",
            r.started, r.ended, r.exit_code
        ));
    }
    if !analysis.journal_warnings.is_empty() {
        out.push_str("Часть журнала запусков недоступна:\n");
        for warning in &analysis.journal_warnings {
            out.push_str(&format!("- {}\n", redact(warning)));
        }
    }
    if let Some((path, _)) = source {
        let text = read_capped(&path, 120_000)?;
        let tail: Vec<&str> = text.lines().rev().take(300).collect();
        out.push_str("\nХвост лога:\n");
        for line in tail.into_iter().rev() {
            out.push_str(&redact(line));
            out.push('\n');
        }
    }
    Ok(out)
}

/// Скачивает обновлённый набор правил и сохраняет его в `log-rules.json`.
pub async fn update_rules(state: &crate::state::AppState, url: &str) -> Res<usize> {
    if !url.starts_with("https://") {
        return err("Правила можно скачивать только по https://");
    }
    let text = state
        .http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let list: Vec<Rule> = serde_json::from_str(&text)
        .map_err(|e| crate::error::AppError::Msg(format!("Некорректный файл правил: {e}")))?;
    if list.is_empty() {
        return err("В файле нет правил");
    }
    tokio::fs::write(rules_file(), serde_json::to_string_pretty(&list)?).await?;
    Ok(list.len())
}

/// Применяет исправление из результата анализа.
pub async fn apply_fix(
    app: &tauri::AppHandle,
    id: &str,
    kind: &str,
    value: Option<&str>,
) -> Res<Option<crate::models::Instance>> {
    paths::validate_instance_id(id)?;
    let state = app.state::<crate::state::AppState>();
    let _operation = if matches!(kind, "increase_ram" | "reset_java") {
        Some(state.lock_profile_operation(id).await)
    } else {
        None
    };
    match kind {
        "increase_ram" => {
            let mut inst = store::read_instance(id).await?;
            if inst.ram_max_mb >= 16384 {
                return err("Автоматический предел уже достигнут. Откройте настройки памяти профиля.");
            }
            inst.ram_max_mb = inst.ram_max_mb.saturating_add(2048).clamp(2048, 16384);
            store::write_instance(&inst).await?;
            Ok(Some(inst))
        }
        "reset_java" => {
            let mut inst = store::read_instance(id).await?;
            inst.java_major = crate::models::default_java(&inst.mc_version);
            inst.java_path = None;
            store::write_instance(&inst).await?;
            Ok(Some(inst))
        }
        "reinstall_loader" | "open_loader_settings" => {
            err("Откройте настройки загрузчика профиля. Его версия не менялась автоматически.")
        }
        "open_instance" => {
            let dir = paths::instance_minecraft_dir(id);
            std::fs::create_dir_all(&dir)?;
            crate::commands::open_path(app, &dir)?;
            Ok(None)
        }
        "backup_world" => {
            let dir = paths::instance_minecraft_dir(id).join("saves");
            std::fs::create_dir_all(&dir)?;
            crate::commands::open_path(app, &dir)?;
            Ok(None)
        }
        "open_crash_reports" => {
            let dir = paths::instance_minecraft_dir(id).join("crash-reports");
            std::fs::create_dir_all(&dir)?;
            crate::commands::open_path(app, &dir)?;
            Ok(None)
        }
        "open_configs" => {
            let dir = paths::instance_minecraft_dir(id).join("config");
            std::fs::create_dir_all(&dir)?;
            crate::commands::open_path(app, &dir)?;
            Ok(None)
        }
        "open_memory_settings" => err("Откройте настройки памяти профиля. Память не менялась."),
        _ => { let _ = value; err("Это действие нельзя выполнить автоматически. Изменения не вносились.") },
    }
}

pub fn rules_json() -> Value {
    json!(load_rules())
}

#[cfg(test)]
#[tokio::test]
async fn analysis_and_support_report_mark_the_same_partial_journal() {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let inst: crate::models::Instance = serde_json::from_value(serde_json::json!({
        "id": id, "name": "Journal fixture", "mcVersion": "1.21.1", "loader": "vanilla",
        "biome": "plains", "ramMinMb": 512, "ramMaxMb": 2048, "javaMajor": 21,
        "jvmArgs": "", "width": 854, "height": 480, "fullscreen": false,
        "playtimeSec": 0, "playtimeDays": {}, "created": 1
    })).unwrap();
    store::write_instance(&inst).await.unwrap();
    let dir = journal_dir(&id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("damaged-run.json"), "{truncated").unwrap();
    let record = RunRecord {
        instance_id: id.clone(), started: 12, ended: 34, exit_code: Some(0), log: None, crash: None,
    };
    std::fs::write(dir.join("good-run.json"), serde_json::to_vec(&record).unwrap()).unwrap();
    let analysis = analyze(&id).await.unwrap();
    assert_eq!(analysis.journal[0].started, 12);
    assert_eq!(analysis.journal_warnings.len(), 1);
    let text = support_report(&id).await.unwrap();
    assert!(text.contains("12 → 34"));
    assert!(text.contains(&analysis.journal_warnings[0]));
    assert!(journal(&id).await.is_err(), "array-only readers must not report successful complete history");
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(paths::instance_dir(&id)).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn journal_preserves_good_entries_and_reports_corrupt_or_unreadable_storage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let missing = read_journal(&path).await;
    assert!(missing.records.is_empty() && missing.warnings.is_empty());
    std::fs::write(&path, b"not a journal directory").unwrap();
    let occupied = read_journal(&path).await;
    assert!(occupied.records.is_empty() && !occupied.warnings.is_empty());
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    let damaged = path.join("broken.json");
    std::fs::write(&damaged, b"{truncated").unwrap();
    let record = RunRecord { instance_id: "fixture".into(), started: 1, ended: 2, exit_code: Some(0), log: None, crash: None };
    std::fs::write(path.join("good.json"), serde_json::to_vec(&record).unwrap()).unwrap();
    std::fs::write(path.join("ignored.tmp"), b"unpublished temp").unwrap();
    let mixed = read_journal(&path).await;
    assert_eq!(mixed.records.len(), 1);
    assert_eq!(mixed.records[0].exit_code, Some(0));
    assert_eq!(mixed.warnings.len(), 1);
    assert!(mixed.warnings[0].contains("broken.json"));
    assert_eq!(std::fs::read(damaged).unwrap(), b"{truncated");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};
    use std::time::Duration;

    #[tokio::test]
    async fn ending_a_preflight_does_not_create_a_run_record() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        journal_finish(&id,None).await.unwrap();
        assert!(journal(&id).await.unwrap().is_empty());
    }
    #[test]
    fn healthy_datafixer_bootstrap_does_not_indicate_world_corruption() {
        let boot = "[Datafixer Bootstrap/INFO] [com.mojang.datafixers.DataFixerUpper/]: 243 Datafixer optimizations took 300 milliseconds";
        let damaged = "[Server thread/ERROR]: Failed to load world";
        let asserts = |rules: Vec<Rule>| {
            assert!(!analyze_with_rules(boot, rules.clone()).iter().any(|f| f.id == "world-corrupt"));
            assert!(analyze_with_rules(damaged, rules).iter().any(|f| f.id == "world-corrupt"));
        };
        asserts(default_rules());
        let mut old = default_rules();
        old.iter_mut().find(|r| r.id == "world-corrupt").unwrap().patterns = vec!["datafixerupper".into(), "chunk load".into()];
        normalize_legacy_rules(&mut old);
        asserts(old);
    }

    #[test]
    fn loader_health_info_does_not_match_error_rule() {
        let normal = "[main/INFO] Loading Minecraft 1.21.1 with Fabric Loader 0.16.14";
        assert!(!analyze_with_rules(normal, default_rules()).iter().any(|f| f.id == "loader-version"));
        let error = "[main/ERROR] Incompatible Fabric Loader for Minecraft 1.21.1";
        assert!(analyze_with_rules(error, default_rules()).iter().any(|f| f.id == "loader-version"));
        let mut rules = default_rules();
        let old = rules.iter_mut().find(|r| r.id == "loader-version").unwrap();
        old.patterns = vec!["fabric loader".to_owned()];
        normalize_legacy_rules(&mut rules);
        assert!(!analyze_with_rules(normal, rules).iter().any(|f| f.id == "loader-version"));
    }

    #[test]
    fn optimizer_and_auth_findings_require_real_errors_including_saved_legacy_rules() {
        for legacy in [false, true] {
            let findings = |text| {
                let mut rules = default_rules();
                if legacy {
                    let r = rules.iter_mut().find(|r| r.id == "optifine-sodium").unwrap();
                    r.line_requires.clear();
                    r.patterns = vec!["optifine".into(), "sodium".into()];
                    rules.iter_mut().find(|r| r.id == "auth-down").unwrap().patterns =
                        vec!["authentication servers down".into(), "authserver".into(), "sessionserver".into()];
                    normalize_legacy_rules(&mut rules);
                }
                analyze_with_rules(text, rules).into_iter().map(|f| f.id).collect::<Vec<_>>()
            };
            for info in ["[INFO] Sodium initialized", "[INFO] OptiFine version found",
                "OptiFine documentation discusses Sodium", "[ERROR] Incompatible configuration\n[INFO] Sodium, OptiFine options",
                "[INFO] Environment: sessionserver.mojang.com authserver.mojang.com"] {
                let f = findings(info);
                assert!(!f.iter().any(|id| id == "auth-down" || id == "optifine-sodium"));
            }
            assert!(findings("Mod 'Sodium' 0.6 is incompatible with 'OptiFine'!").contains(&"optifine-sodium".into()));
            assert!(findings("Authentication servers are down. Please try again later.").contains(&"auth-down".into()));
        }
    }

    #[tokio::test]
    async fn newer_debug_log_is_used_but_latest_wins_timestamp_ties_and_errors_are_not_healthy() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let latest = logs.join("latest.log");
        let debug = logs.join("debug.log");
        std::fs::write(&latest, "").unwrap();
        std::fs::write(&debug, "java.lang.OutOfMemoryError").unwrap();
        let now = SystemTime::now();
        let touch = |path, when| File::options().write(true).open(path).unwrap().set_times(FileTimes::new().set_modified(when)).unwrap();
        touch(&latest, now); touch(&debug, now + Duration::from_secs(60));
        let id = uuid::Uuid::new_v4().simple().to_string();
        let source = newest_log_in(temp.path()).unwrap().unwrap().0;
        assert_eq!(source, debug);
        assert!(analyze_source(&id, Some(&source)).await.unwrap().findings.iter().any(|f| f.id == "oom"));
        touch(&debug, now);
        let source = newest_log_in(temp.path()).unwrap().unwrap().0;
        assert_eq!(source, latest);
        let empty = analyze_source(&id, Some(&source)).await.unwrap();
        assert!(empty.found && empty.findings.is_empty());
        // Deterministic I/O failure, also works when CI has elevated permissions.
        std::fs::remove_file(&source).unwrap();
        assert!(analyze_source(&id, Some(&source)).await.is_err());
        assert!(read_capped(&source, 120_000).is_err());
    }

    #[test]
    fn newer_live_log_outranks_old_crash_and_tail_is_kept() {
        let dir = std::env::temp_dir().join(format!("arbuz-log-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        let latest = dir.join("logs/latest.log");
        let crash = dir.join("crash-reports/old.txt");
        std::fs::write(&latest, format!("START{}END", "x".repeat(8192))).unwrap();
        std::fs::write(&crash, "old").unwrap();
        let now = SystemTime::now();
        File::options().write(true).open(&latest).unwrap().set_times(FileTimes::new().set_modified(now)).unwrap();
        File::options().write(true).open(&crash).unwrap().set_times(FileTimes::new().set_modified(now - Duration::from_secs(60))).unwrap();
        assert_eq!(newest_log_in(&dir).unwrap().unwrap().0, latest);
        let sample = read_capped(&latest, 32).unwrap();
        assert!(sample.starts_with("START") && sample.ends_with("END") && sample.len() < 150);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
