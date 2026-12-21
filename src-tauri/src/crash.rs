//! Разбор отчётов о падении Minecraft.
//!
//! Ищем свежий crash-report (или hs_err / latest.log), вытаскиваем исключение,
//! список модов и — если получается — виновника. Результат показывается в окне
//! «Игра упала»: причина, виновный мод и что делать.

use crate::error::Res;
use crate::paths;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

static RE_DESC: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^\s*Description:\s*(.+?)\s*$").unwrap());
static RE_THROW: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Za-z_$][\w.$]*(?:Exception|Error|Throwable)\b").unwrap());
static RE_SUSPECT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^\s*\**Suspected Mods:?\**\s*(.+?)\s*$").unwrap());
static RE_PID: Lazy<Regex> = Lazy::new(|| Regex::new(r"^hs_err_pid\d+\.log$").unwrap());
/// Настоящие ошибки создания окна/контекста, а не любое упоминание OpenGL.
static RE_GPU: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(glfw error|failed to (create|initialize) (a )?(glfw )?window|pixel format not accelerated|no opengl context|failed to create (an )?opengl context|could not create (an )?opengl context|cannot create opengl context|wglcreatecontext|wglmakecurrent|unsupported opengl|does not support opengl|glxbad|egl_bad|glcreatecontext.*(failed|error)|opengl.*(context|window).*(failed|error)|the driver does not appear to support opengl)",
    )
    .unwrap()
});
/// Нативный фрейм драйвера видеокарты.
static RE_GPU_FRAME: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(nvoglv|atio6axx|atidxx|amdvlk|nvwgf2um|ig\d+icd|opengl32|libgl|libegl|glfw|vulkan|d3d1[12])")
        .unwrap()
});

/// Разбор падения: причина, виновник и подсказки.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Diagnosis {
    /// Нашли ли отчёт или лог вообще.
    pub found: bool,
    /// Источник: `crash-report` | `hs-err` | `latest-log` | `debug-log`.
    pub source: String,
    /// Имя файла, из которого взяли данные.
    pub file: Option<String>,
    /// Категория: `mod` | `dependency` | `mixin` | `memory` | `java` | `gpu` | `native` | `unknown`.
    pub kind: String,
    /// Короткий заголовок.
    pub title: String,
    /// Что именно произошло.
    pub summary: String,
    /// Мод-виновник (отображаемое имя).
    pub culprit: Option<String>,
    /// Файл мода-виновника.
    pub culprit_file: Option<String>,
    /// Все моды, попавшие под подозрение.
    pub suspects: Vec<String>,
    /// Что делать.
    pub hints: Vec<String>,
    /// Начало отчёта — для кнопки «показать лог».
    pub excerpt: Vec<String>,
    /// Ключ заголовка для `t()` (русская строка с `{...}`).
    pub title_key: Option<String>,
    /// Ключ описания для `t()`.
    pub summary_key: Option<String>,
    /// Ключи подсказок для `t()`.
    pub hint_keys: Vec<String>,
    /// Подстановки для ключей: `mod`, `frame`, `error`, `mods`.
    pub vars: BTreeMap<String, String>,
}

/// Строка списка модов из отчёта.
struct ModEntry {
    id: String,
    name: String,
    file: Option<String>,
}

impl ModEntry {
    /// Подпись для интерфейса: имя и, если отличается, id в скобках.
    fn label(&self) -> String {
        let n = self.name.trim();
        if n.is_empty() || n.eq_ignore_ascii_case(&self.id) {
            self.id.clone()
        } else if n.to_lowercase().starts_with(&self.id.to_lowercase()) {
            n.to_string()
        } else {
            format!("{n} ({})", self.id)
        }
    }
}

/// Диагностирует последнее падение профиля.
pub async fn diagnose(id: &str) -> Res<Diagnosis> {
    paths::validate_instance_id(id)?;
    let game = paths::instance_minecraft_dir(id);

    let Some((path, source)) = crate::logs::newest_log_in(&game)? else {
        let mut d = Diagnosis {
            found: false,
            kind: "unknown".into(),
            ..Default::default()
        };
        set_text(
            &mut d,
            "Отчёт не найден",
            "Лаунчер не нашёл ни crash-отчёта, ни логов: игра упала до их создания.",
            &[
                "Откройте папку игры и проверьте каталог crash-reports вручную.",
                "Запустите игру ещё раз — при новом падении отчёт появится здесь.",
            ],
            BTreeMap::new(),
        );
        return Ok(d);
    };
    let from_log = matches!(source, "latest-log" | "debug-log");
    let text = read_capped(&path, 2_000_000, from_log)?;
    let mut d = analyze(&text, from_log);
    d.found = true;
    d.source = source.to_string();
    d.file = path.file_name().map(|s| s.to_string_lossy().to_string());
    Ok(d)
}

pub(crate) fn is_hs_err(p: &Path) -> bool {
    p.file_name()
        .and_then(|s| s.to_str())
        .map(|s| RE_PID.is_match(s))
        .unwrap_or(false)
}

#[cfg(test)]
#[tokio::test]
async fn crash_and_log_views_use_the_same_debug_and_vm_files() {
    use std::{fs::{self, File, FileTimes}, time::{Duration, SystemTime}};

    let id = uuid::Uuid::new_v4().simple().to_string();
    let game = paths::instance_minecraft_dir(&id);
    fs::create_dir_all(game.join("logs")).unwrap();
    let now = SystemTime::now();
    let fixture = |relative: &str, data: &str, age: u64| {
        let file = game.join(relative);
        fs::write(&file, data).unwrap();
        File::options().write(true).open(file).unwrap()
            .set_times(FileTimes::new().set_modified(now - Duration::from_secs(age))).unwrap();
    };
    fixture("logs/latest.log", "[main/INFO]: normal startup", 60);
    fixture("logs/debug.log", "java.lang.OutOfMemoryError: Java heap space", 20);
    let diagnostic = diagnose(&id).await.unwrap();
    let logs = crate::logs::analyze(&id).await.unwrap();
    assert_eq!(diagnostic.source, "debug-log");
    assert_eq!(diagnostic.file.as_deref(), Some("debug.log"));
    assert_eq!(logs.file, diagnostic.file);
    assert!(logs.findings.iter().any(|finding| finding.id == "oom"));

    fixture("hs_err_pid123.log", "# Java VM: fixture\n# fatal error", 0);
    let diagnostic = diagnose(&id).await.unwrap();
    let logs = crate::logs::analyze(&id).await.unwrap();
    assert_eq!(diagnostic.source, "hs-err");
    assert_eq!(diagnostic.file.as_deref(), Some("hs_err_pid123.log"));
    assert_eq!(logs.file, diagnostic.file);
    fs::remove_dir_all(paths::instance_dir(&id)).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn crash_epilogue_uses_the_linked_report_without_masking_a_new_launch() {
    use std::{fs::{self, File, FileTimes}, time::{Duration, SystemTime}};
    let id = uuid::Uuid::new_v4().simple().to_string();
    let game = paths::instance_minecraft_dir(&id);
    let reports = game.join("crash-reports");
    let logs_dir = game.join("logs");
    fs::create_dir_all(&reports).unwrap();
    fs::create_dir_all(&logs_dir).unwrap();
    let now = SystemTime::now();
    let fixture = |file: &Path, text: &str, age: u64| {
        fs::write(file, text).unwrap();
        File::options().write(true).open(file).unwrap()
            .set_times(FileTimes::new().set_modified(now - Duration::from_secs(age))).unwrap();
    };
    let report = reports.join("crash-fixture.txt");
    let latest = logs_dir.join("latest.log");
    fixture(&report, "---- Minecraft Crash Report ----\nDescription: fixture\njava.lang.OutOfMemoryError: Java heap space", 65);
    fixture(&latest, "[Render thread/INFO]: Crash report saved to: C:\\game\\crash-reports\\crash-fixture.txt", 63);
    let logs = crate::logs::analyze(&id).await.unwrap();
    let diagnostic = diagnose(&id).await.unwrap();
    assert_eq!(diagnostic.source, "crash-report");
    assert_eq!(logs.file, diagnostic.file);
    assert!(logs.findings.iter().any(|finding| finding.id == "oom"));
    fixture(&latest, "[Render thread/INFO]: Crash report saved to: /game/crash-reports/unrelated-crash-fixture.txt", 63);
    assert_eq!(diagnose(&id).await.unwrap().source, "latest-log");
    fixture(&latest, "[Render thread/INFO]: Stopping!", 0);
    assert_eq!(diagnose(&id).await.unwrap().source, "latest-log");
    fs::remove_dir_all(paths::instance_dir(&id)).unwrap();
}

/// Читает файл, обрезая по размеру и корректной границе UTF-8.
fn read_capped(path: &Path, max: usize, tail: bool) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    if tail {
        let start = file.metadata()?.len().saturating_sub(max as u64);
        file.seek(SeekFrom::Start(start))?;
    }
    let mut bytes = Vec::new();
    file.take(max as u64).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Подставляет `{name}` в шаблон.
fn fill(tpl: &str, vars: &BTreeMap<String, String>) -> String {
    let mut s = tpl.to_string();
    for (k, v) in vars {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

/// Заполняет «русский» текст (его видит ИИ) и ключи для локализации в интерфейсе.
fn set_text(
    d: &mut Diagnosis,
    title: &str,
    summary: &str,
    hints: &[&str],
    vars: BTreeMap<String, String>,
) {
    d.title = fill(title, &vars);
    d.summary = fill(summary, &vars);
    d.hints = hints.iter().map(|h| fill(h, &vars)).collect();
    d.title_key = Some(title.to_string());
    d.summary_key = Some(summary.to_string());
    d.hint_keys = hints.iter().map(|h| (*h).to_string()).collect();
    d.vars = vars;
}

/// Похоже ли, что latest.log закончился нормальным выходом, а не падением.
fn log_looks_clean(text: &str) -> bool {
    let mut lines: Vec<&str> = text.lines().rev().take(80).collect();
    lines.reverse();
    let tail = lines.join("\n").to_lowercase();
    let normal = tail.contains("stopping!")
        || tail.contains("exiting event polling thread")
        || tail.contains("all dimensions are saved");
    if !normal {
        return false;
    }
    let low = tail;
    let markers = [
        "exception in thread \"main\"",
        "uncaught exception",
        "a fatal error has been detected",
        "---- minecraft crash report ----",
        "crash report saved to",
        "failed to start the minecraft",
    ];
    !markers.iter().any(|m| low.contains(m))
}

/// Разбирает текст отчёта/лога.
fn analyze(text: &str, from_log: bool) -> Diagnosis {
    let diagnostic_text = if from_log {
        text.lines().filter(|line| !line.contains("/INFO]") && !line.contains("/WARN]")).collect::<Vec<_>>().join("\n")
    } else { text.to_string() };
    let low = diagnostic_text.to_lowercase();
    let mods = parse_mods(text);
    let suspects = parse_suspected(text);
    let description = RE_DESC
        .captures(text)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let throws = collect_throws(text, from_log);
    let primary = throws.first().cloned().unwrap_or_default();
    let stack = stack_region(text);

    let mut d = Diagnosis {
        kind: "unknown".into(),
        title: "Игра упала".into(),
        summary: if description.is_empty() {
            primary.clone()
        } else {
            description.clone()
        },
        excerpt: head_excerpt(text),
        title_key: Some("Игра упала".into()),
        ..Default::default()
    };

    if !primary.is_empty() {
        d.summary = if description.is_empty() {
            primary.clone()
        } else {
            format!("{description} — {primary}")
        };
    }

    // 4. latest.log без падения: не выдумываем GPU из-за слова OpenGL.
    if from_log && log_looks_clean(text) {
        d.kind = "unknown".into();
        set_text(
            &mut d,
            "В логе нет падения",
            "latest.log заканчивается нормальным выходом игры, стека ошибки нет. Скорее всего, это лог прошлого запуска, а текущее падение не успело в него записаться.",
            &[
                "Посмотрите консоль лаунчера — ошибка могла остаться только в stderr.",
                "Запустите игру снова: при новом падении появится crash-report.",
            ],
            BTreeMap::new(),
        );
        return d;
    }

    // 1. Память.
    if low.contains("outofmemoryerror")
        || low.contains("java heap space")
        || low.contains("gc overhead limit exceeded")
        || low.contains("insufficient memory")
    {
        d.kind = "memory".into();
        set_text(
            &mut d,
            "Не хватило оперативной памяти",
            "Игре не хватило выделенной памяти — JVM была убита с OutOfMemoryError.",
            &[
                "Откройте профиль → «Java и память» и поднимите верхний предел (например, 6144 МБ).",
                "Не ставьте больше ~70% всей оперативной памяти — станет только хуже.",
                "Проверьте, нет ли рядом тяжёлых сборок с сотнями модов.",
            ],
            BTreeMap::new(),
        );
        return d;
    }

    // 2. Падение самой JVM (нативный код, драйвер, мод с JNI).
    if low.contains("a fatal error has been detected by the java runtime")
        || low.contains("exception_access_violation")
        || low.contains("sigtrap")
        || low.contains("problematic frame")
    {
        let frame = problematic_frame(text);
        let gpu = frame
            .as_deref()
            .map(|f| RE_GPU_FRAME.is_match(f))
            .unwrap_or(false);
        let mut vars = BTreeMap::new();
        if let Some(f) = &frame {
            vars.insert("frame".to_string(), f.clone());
        }
        if gpu {
            d.kind = "gpu".into();
            set_text(
                &mut d,
                "Проблема с графикой",
                if frame.is_some() {
                    "JVM упала в драйвере видеокарты: {frame}"
                } else {
                    "JVM упала в нативном коде драйвера видеокарты."
                },
                &[
                    "Обновите драйвер видеокарты (NVIDIA/AMD/Intel).",
                    "Проверьте, что видеокарта не отключена и игра не запущена в режиме удалённого рабочего стола.",
                    "Уберите моды рендера/шейдеров, если падение началось после их установки.",
                ],
                vars,
            );
        } else {
            d.kind = "native".into();
            set_text(
                &mut d,
                "Авария Java (нативный код)",
                if frame.is_some() {
                    "JVM упала на нативном вызове: {frame}"
                } else {
                    "Процесс Java завершился аварийно (не обычное исключение)."
                },
                &[
                    "Чаще всего это драйвер видеокарты или мод с нативным кодом (шейдеры, рендер).",
                    "Обновите драйвер видеокарты.",
                    "Уберите недавно добавленные моды и запустите снова.",
                ],
                vars,
            );
        }
        d.culprit = frame;
        return d;
    }

    // 3. Неподходящая версия Java.
    if low.contains("unsupportedclassversionerror")
        || low.contains("class file version")
        || low.contains("requires java")
        || low.contains("unsupported class file major version")
    {
        d.kind = "java".into();
        let mut vars = BTreeMap::new();
        if primary.is_empty() {
            set_text(
                &mut d,
                "Неподходящая версия Java",
                "Мод или загрузчик собраны под другую версию Java. Игра не смогла загрузить классы.",
                &[
                    "Проверьте требуемую версию Java в настройках профиля и в сообщении об ошибке. Например, Minecraft 1.21 требует Java 21, а 26.2 — Java 25. У модов и загрузчика могут быть дополнительные требования.",
                    "Если Java нужной версии нет — скачайте её в настройках лаунчера.",
                ],
                vars,
            );
        } else {
            vars.insert("error".into(), primary.clone());
            set_text(
                &mut d,
                "Неподходящая версия Java",
                "Мод или загрузчик собраны под другую версию Java. {error}",
                &[
                    "Проверьте требуемую версию Java в настройках профиля и в сообщении об ошибке. Например, Minecraft 1.21 требует Java 21, а 26.2 — Java 25. У модов и загрузчика могут быть дополнительные требования.",
                    "Если Java нужной версии нет — скачайте её в настройках лаунчера.",
                ],
                vars,
            );
        }
        return d;
    }

    // 5. Графика: только настоящие ошибки окна/контекста.
    if RE_GPU.is_match(&diagnostic_text) {
        d.kind = "gpu".into();
        set_text(
            &mut d,
            "Проблема с графикой",
            "Игра не смогла создать окно/контекст OpenGL.",
            &[
                "Обновите драйвер видеокарты (NVIDIA/AMD/Intel).",
                "Проверьте, что видеокарта не отключена и игра не запущена в режиме удалённого рабочего стола.",
                "Уберите моды рендера/шейдеров, если падение началось после их установки.",
            ],
            BTreeMap::new(),
        );
        return d;
    }

    // 6. Конфликт зависимостей.
    if low.contains("incompatible mod set")
        || low.contains("missing or unsupported mandatory dependencies")
        || (low.contains("requires") && (low.contains("which is missing") || low.contains("but only the following")))
        || low.contains("mod resolution encountered an incompatible mod set")
    {
        d.kind = "dependency".into();
        let involved = quoted_entities(text);
        let mut vars = BTreeMap::new();
        if involved.is_empty() {
            set_text(
                &mut d,
                "Модам не хватает зависимостей",
                "Набор модов несовместим: чего-то не хватает или версии не совпадают.",
                &[
                    "Прочитайте строки «requires … which is missing» в отчёте — там перечислено, чего не хватает.",
                    "Установите недостающие моды или уберите лишние.",
                    "Проверьте, что все моды одной версии Minecraft.",
                ],
                vars,
            );
        } else {
            vars.insert("mods".into(), involved.join(", "));
            set_text(
                &mut d,
                "Модам не хватает зависимостей",
                "Проблема с модами: {mods}.",
                &[
                    "Прочитайте строки «requires … which is missing» в отчёте — там перечислено, чего не хватает.",
                    "Установите недостающие моды или уберите лишние.",
                    "Проверьте, что все моды одной версии Minecraft.",
                ],
                vars,
            );
        }
        d.culprit = involved.first().cloned();
        return d;
    }

    // 7. Падение миксина/Mixin.
    if low.contains("mixin apply")
        || low.contains("mixinapplyerror")
        || low.contains("critical injection failure")
        || low.contains("mixin transformation of") && low.contains("failed")
    {
        d.kind = "mixin".into();
        let (culprit, file) = find_culprit(&stack, &mods, &suspects);
        let mut vars = BTreeMap::new();
        if let Some(c) = &culprit {
            vars.insert("mod".into(), c.clone());
            set_text(
                &mut d,
                "Мод не смог внедриться (Mixin)",
                "Mixin-патч не применился, вероятный виновник — {mod}.",
                &[
                    "Обновите виновный мод до версии под ваш Minecraft.",
                    "Уберите конфликтующий мод или его версию для другой сборки.",
                ],
                vars,
            );
        } else {
            set_text(
                &mut d,
                "Мод не смог внедриться (Mixin)",
                "Mixin-патч не применился: мод несовместим с этой версией игры или другого мода.",
                &[
                    "Обновите виновный мод до версии под ваш Minecraft.",
                    "Уберите конфликтующий мод или его версию для другой сборки.",
                ],
                vars,
            );
        }
        d.culprit = culprit;
        d.culprit_file = file;
        return d;
    }

    // 8. «Подозреваемые» из отчёта Forge/NeoForge.
    if !suspects.is_empty() {
        d.kind = "mod".into();
        let (culprit, file) = find_culprit(&stack, &mods, &suspects);
        let mut vars = BTreeMap::new();
        if let Some(c) = &culprit {
            vars.insert("mod".into(), c.clone());
        }
        if !primary.is_empty() {
            vars.insert("error".into(), primary.clone());
        }
        set_text(
            &mut d,
            if culprit.is_some() {
                "Виноват мод: {mod}"
            } else {
                "Виноват мод"
            },
            if primary.is_empty() {
                "Отчёт прямо указывает на мод."
            } else {
                "Отчёт прямо указывает на мод. {error}"
            },
            &[
                "Обновите или удалите виновный мод.",
                "Проверьте, что его версия совпадает с версией Minecraft.",
            ],
            vars,
        );
        d.culprit = culprit;
        d.culprit_file = file;
        return d;
    }

    // 9. Пробуем найти мод по стеку.
    let (culprit, culprit_file) = find_culprit(&stack, &mods, &suspects);
    if let Some(culprit) = culprit {
        d.kind = "mod".into();
        let mut vars = BTreeMap::new();
        vars.insert("mod".into(), culprit.clone());
        if !primary.is_empty() {
            vars.insert("error".into(), primary.clone());
        }
        set_text(
            &mut d,
            "Виноват мод: {mod}",
            if primary.is_empty() {
                "Судя по стеку, ошибка пришла из {mod}."
            } else {
                "{error}\n\nСудя по стеку, ошибка пришла из {mod}."
            },
            &[
                "Обновите виновный мод или удалите его и проверьте запуск.",
                "Если не помогло — отключите моды по половине, чтобы найти конфликт.",
            ],
            vars,
        );
        d.culprit = Some(culprit);
        d.culprit_file = culprit_file;
        return d;
    }

    // 10. Не разобрались, но покажем исключение.
    let mut vars = BTreeMap::new();
    if primary.is_empty() {
        d.summary = "Точную причину определить не удалось — смотрите лог.".into();
        d.summary_key = Some("Точную причину определить не удалось — смотрите лог.".into());
    } else {
        vars.insert("error".into(), primary.clone());
        d.summary =
            format!("{primary}\n\nТочную причину определить не удалось — смотрите лог.");
        d.summary_key =
            Some("{error}\n\nТочную причину определить не удалось — смотрите лог.".into());
    }
    d.hints = vec![
        "Откройте отчёт и посмотрите блок «Caused by» — там обычно указан мод.".into(),
        "Отключите половину модов и запустите: так конфликт находится быстрее всего.".into(),
    ];
    d.hint_keys = vec![
        "Откройте отчёт и посмотрите блок «Caused by» — там обычно указан мод.".into(),
        "Отключите половину модов и запустите: так конфликт находится быстрее всего.".into(),
    ];
    d.vars = vars;
    d
}

/// Ищет строку с нативным фреймом в hs_err.
fn problematic_frame(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Problematic frame:") {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
            // В hs_err фрейм обычно на следующей строке.
            if let Some(next) = lines.get(i + 1).map(|s| s.trim()) {
                if !next.is_empty() {
                    return Some(next.to_string());
                }
            }
        }
    }
    None
}

/// Список модов из секций «Mod List:» (Forge/NeoForge) и «Fabric Mods:».
fn parse_mods(text: &str) -> Vec<ModEntry> {
    let mut out: Vec<ModEntry> = Vec::new();
    let mut mode = "";
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("Mod List:") {
            mode = "forge";
            continue;
        }
        if t.starts_with("Fabric Mods:") {
            mode = "fabric";
            continue;
        }
        if mode.is_empty() {
            continue;
        }
        if t.is_empty() || t.starts_with("-- ") || t.starts_with("Details:") || t.starts_with("Uptime:") {
            mode = "";
            continue;
        }
        if mode == "forge" {
            let parts: Vec<&str> = t.split('|').collect();
            if parts.len() >= 3 {
                out.push(ModEntry {
                    id: parts[0].trim().to_string(),
                    name: parts[1].trim().to_string(),
                    file: parts
                        .get(3)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                });
            }
        } else if let Some((id, rest)) = t.split_once(':') {
            out.push(ModEntry {
                id: id.trim().to_string(),
                name: rest.trim().to_string(),
                file: None,
            });
        }
    }
    out
}

/// Строка «Suspected Mods:» (Forge/NeoForge).
fn parse_suspected(text: &str) -> Vec<String> {
    RE_SUSPECT
        .captures(text)
        .map(|c| {
            c[1]
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
                .collect()
        })
        .unwrap_or_default()
}

/// Заголовки исключений. В отчёте главное — первое, в логе — последнее.
fn collect_throws(text: &str, from_log: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let t = if from_log { t.split_once("/ERROR]: ").or_else(|| t.split_once("/FATAL]: ")).map(|(_,t)|t).unwrap_or(t) } else { t };
        let body = t.strip_prefix("Caused by: ").unwrap_or(t);
        if RE_THROW.is_match(body) {
            out.push(t.to_string());
        }
    }
    if from_log && out.len() > 1 {
        // В логе интересен последний краш, а не первый за сессию.
        let n = out.len();
        return out[n - 1..].to_vec();
    }
    out.truncate(10);
    out
}

/// Часть отчёта до подробного разбора — там исключение и стек.
fn stack_region(text: &str) -> String {
    let end = text
        .find("A detailed walkthrough")
        .or_else(|| text.find("-- System Details --"))
        .unwrap_or(text.len());
    text[..end].to_string()
}

/// Первые строки отчёта — для кнопки «показать лог».
fn head_excerpt(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if out.len() >= 60 {
            break;
        }
        if line.contains("-- System Details --") {
            break;
        }
        out.push(line.trim_end().to_string());
    }
    while out.first().map(|s| s.is_empty()).unwrap_or(false) {
        out.remove(0);
    }
    out
}

/// Ищет виновника: сначала по «Suspected Mods», потом по стеку.
fn find_culprit(
    stack: &str,
    mods: &[ModEntry],
    suspects: &[String],
) -> (Option<String>, Option<String>) {
    if let Some(s) = suspects.first() {
        let id = s.split('(').next().unwrap_or(s).trim();
        if let Some(m) = mods.iter().find(|m| m.id.eq_ignore_ascii_case(id)) {
            return (Some(m.label()), m.file.clone());
        }
        return (Some(s.clone()), None);
    }

    // Мешает только скучный минимум загрузчика.
    const SKIP: [&str; 7] = [
        "minecraft",
        "java",
        "forge",
        "neoforge",
        "fabricloader",
        "fabric-api",
        "quilt_loader",
    ];
    let low = stack.to_lowercase();
    let mut best: Option<(&ModEntry, usize)> = None;
    for m in mods {
        let id = m.id.to_lowercase();
        if id.len() < 4 || SKIP.contains(&id.as_str()) {
            continue;
        }
        let hits = low.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-').filter(|token| *token == id).count();
        if hits > 0 && best.as_ref().map(|(_, s)| hits > *s).unwrap_or(true) {
            best = Some((m, hits));
        }
    }
    match best {
        Some((m, _)) => (Some(m.label()), m.file.clone()),
        None => (None, None),
    }
}

/// Имена в кавычках из строк про зависимости.
fn quoted_entities(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let l = line.to_lowercase();
        if !(l.contains("requires") || l.contains("missing") || l.contains("incompatible")) {
            continue;
        }
        let mut parts = line.split('\'');
        let _ = parts.next();
        while let Some(v) = parts.next() {
            let _ = parts.next();
            let v = v.trim();
            if !v.is_empty() && !out.iter().any(|x| x == v) {
                out.push(v.to_string());
            }
            if out.len() >= 6 {
                return out;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "-- Minecraft Crash Report --\n\
Description: Rendering overlay\n\n\
java.lang.NoSuchMethodError: 'void com.example.broken.Foo.bar()'\n\
\tat com.example.broken.Foo.bar(Foo.java:10)\n\n\
A detailed walkthrough of the error\n\
-- System Details --\n\
Details:\n\
\tMod List: \n\
\t\tminecraft|Minecraft|1.20.1|client.jar\n\
\t\tbroken|Broken Mod|1.0|broken-1.0.jar\n\
\tSuspected Mods: broken (Broken Mod)\n";

    #[test]
    fn finds_suspected_mod() {
        let d = analyze(REPORT, false);
        assert_eq!(d.kind, "mod");
        assert_eq!(d.culprit.as_deref(), Some("Broken Mod"));
        assert_eq!(d.culprit_file.as_deref(), Some("broken-1.0.jar"));
    }

    #[test]
    fn detects_oom() {
        let t = "Description: Ticking entity\njava.lang.OutOfMemoryError: Java heap space\n";
        let d = analyze(t, false);
        assert_eq!(d.kind, "memory");
    }

    #[test]
    fn detects_dependency() {
        let t = "Incompatible mod set!\nMod 'Sodium' (sodium) 0.5 requires version 1.20.1 of 'sodiumextra', which is missing!\n";
        let d = analyze(t, false);
        assert_eq!(d.kind, "dependency");
    }

    #[test]
    fn open_gl_success_is_not_gpu_crash() {
        let log = "[12:00:00] [Render thread/INFO]: Backend library: LWJGL version 3.3.3\n\
                   [12:00:01] [Render thread/INFO]: OpenGL Version: 3.3.0 NVIDIA 577.00\n\
                   [12:00:02] [Render thread/INFO]: Created window using SDL video driver: windows\n\
                   [12:00:03] [Render thread/ERROR]: RealmsServiceException: Failed to parse into SignedJWT\n\
                   [12:05:00] [Render thread/INFO]: Stopping!\n\
                   [12:05:01] [Render thread/INFO]: Exiting event polling thread.\n";
        let d = analyze(log, true);
        assert_ne!(d.kind, "gpu", "OpenGL в успешном логе — не краш GPU");
        assert_eq!(d.title_key.as_deref(), Some("В логе нет падения"));
    }

    #[test]
    fn real_glfw_error_is_gpu() {
        let log = "[12:00:00] [main/ERROR]: GLFW error 65542: WGL: The driver does not appear to support OpenGL\n\
                   [12:00:01] [main/ERROR]: Failed to create window\n";
        let d = analyze(log, true);
        assert_eq!(d.kind, "gpu");
        assert_eq!(d.title_key.as_deref(), Some("Проблема с графикой"));
    }

    #[test]
    fn missing_dependency_is_not_gpu() {
        let log = "Mod resolution encountered an incompatible mod set!\n\
                   Mod 'create' (create) 0.5.1 requires 'flywheel' which is missing!\n";
        let d = analyze(log, false);
        assert_eq!(d.kind, "dependency");
    }

    #[tokio::test]
    #[ignore = "читает реальный профиль; нужен ARBUZ_TEST_INSTANCE"]
    async fn live_instance_diagnosis() {
        let id = std::env::var("ARBUZ_TEST_INSTANCE").expect("ARBUZ_TEST_INSTANCE");
        let d = diagnose(&id).await.expect("diagnosis");
        println!(
            "kind={} title={} source={} file={:?}",
            d.kind, d.title, d.source, d.file
        );
        assert_ne!(d.kind, "gpu", "успешный latest.log не должен быть GPU-крашем");
    }

    #[test]
    fn recovered_memory_error_is_not_crash() {
        let log = "[main/ERROR]: java.lang.OutOfMemoryError: recovered\n[Render thread/INFO]: Stopping!";
        assert_eq!(analyze(log, true).title_key.as_deref(), Some("В логе нет падения"));
    }

    #[test]
    fn normal_mixin_message_is_not_crash() {
        let log = "[main/INFO]: Mixing Foo into Bar\n[main/ERROR]: java.lang.IllegalStateException: something else";
        assert_ne!(analyze(log, true).kind, "mixin");
    }

    #[test]
    fn stale_report_does_not_override_current_log() {
        let dir = std::env::temp_dir().join(format!("arbuz-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let crash = dir.join("crash-reports/old.txt");
        let log = dir.join("logs/latest.log");
        let f = std::fs::File::create(crash).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))).unwrap();
        std::fs::write(&log, b"startup\n\xff\nlast error").unwrap();
        assert_eq!(crate::logs::newest_log_in(&dir).unwrap().unwrap().0, log);
        assert_eq!(read_capped(&log, 10, true).unwrap(), "last error");
        assert!(read_capped(&log, 100, false).unwrap().contains("last error"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn heuristic_text_is_localizable() {
        let report = "Description: Mixin apply failed\n\
                      mixin apply failed create.mixins.json:ExampleMixin -> net.minecraft.Foo\n\
                      Suspected Mods: create\n";
        let d = analyze(report, false);
        assert!(d.title_key.is_some());
        assert!(d.summary_key.is_some());
        assert!(!d.hint_keys.is_empty());
        assert_eq!(d.vars.get("mod").map(String::as_str), Some("create"));
        assert!(!d.summary.contains("{mod}"));
    }
}
