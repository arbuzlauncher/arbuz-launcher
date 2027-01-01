//! Бенчмарк сборки (Б5): измеряем только то, что можно снять честно из
//! лаунчера — время загрузки игры (до появления меню/атласов в логе) и
//! потребление RAM/CPU процесса за сессию. FPS из процесса не достать:
//! для него нужен мод внутри игры, этот вариант предложен пользователю
//! отдельно и здесь не реализуется.
//!
//! Прогон: `start` (до запуска игры) → игра стартует обычным путём →
//! `on_logs` ловит маркер готовности → сэмплер пишет RAM/CPU раз в 2 с →
//! `finish` на game-exit сохраняет отчёт в `<instance>/benchmarks.json`.

use crate::error::Res;
use crate::paths;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Один сэмпл ресурсов: RAM МБ, CPU %.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    pub ram_mb: u64,
    pub cpu_pct: f32,
}

/// Reports persist only counts, averages and peaks, even for long sessions.
#[derive(Default)]
struct Samples {
    count: u32,
    ram_sum: u64,
    ram_peak: u64,
    cpu_sum: f64,
    cpu_peak: f32,
}

impl Samples {
    fn push(&mut self, sample: Sample) {
        self.count += 1;
        self.ram_sum += sample.ram_mb;
        self.ram_peak = self.ram_peak.max(sample.ram_mb);
        self.cpu_sum += f64::from(sample.cpu_pct);
        self.cpu_peak = self.cpu_peak.max(sample.cpu_pct);
    }

    fn averages(&self) -> (u64, f32) {
        let n = self.count.max(1);
        (self.ram_sum / u64::from(n), (self.cpu_sum / f64::from(n)) as f32)
    }
}

/// Keep CPU deltas and OS handles only for the lifetime of one game.
/// The UI and a benchmark have independent sampling intervals.
#[derive(Clone)]
pub(crate) struct ProcessMonitor {
    pub pid: u32,
    sys: Arc<Mutex<sysinfo::System>>,
}

impl ProcessMonitor {
    pub fn new(pid: u32) -> Self {
        Self { pid, sys: Arc::new(Mutex::new(sysinfo::System::new())) }
    }

    pub fn sample(&self) -> Option<Sample> {
        if self.pid == 0 { return None; }
        let pid = sysinfo::Pid::from_u32(self.pid);
        let mut sys = self.sys.lock().unwrap_or_else(|e| e.into_inner());
        let fields = sysinfo::ProcessRefreshKind::new().with_memory().with_cpu();
        // sysinfo retains the last observation when a process no longer exists.
        if !sys.refresh_process_specifics(pid, fields) { return None; }
        let process = sys.process(pid)?;
        Some(Sample {
            ram_mb: process.memory() / 1024 / 1024,
            cpu_pct: process.cpu_usage(),
        })
    }
}

/// Активный прогон.
struct Run {
    generation: u64,
    id: String,
    world: Option<String>,
    started: Instant,
    spawned: Option<Instant>,
    monitor: Option<ProcessMonitor>,
    /// Время до готовности (меню/атласы), если маркер уже видели.
    loaded_ms: Option<u64>,
    samples: Samples,
}

static RUN: Lazy<Mutex<Option<Run>>> = Lazy::new(|| Mutex::new(None));

/// Маркеры готовности игры (меню почти готово): звуковой движок или атласы.
const LOAD_MARKERS: &[&str] = &[
    "Sound engine started",
    "Created: 1024x",
    "Created: 512x",
    "atlas/blocks.png",
];

/// Сохранённый прогон (в `benchmarks.json`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BenchRun {
    /// unix sec.
    pub date: i64,
    pub mc_version: String,
    pub loader: String,
    /// Число файлов в mods/.
    pub mods: u32,
    /// Мир запуска (quickPlay) или null — загрузка до меню.
    pub world: Option<String>,
    /// 0 — маркер готовности не увидели.
    pub load_ms: u64,
    pub preparation_ms: u64,
    pub measurement_version: u32,
    pub ram_avg_mb: u64,
    pub ram_peak_mb: u64,
    pub cpu_avg: f32,
    pub cpu_peak: f32,
    pub samples: u32,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BenchFile {
    runs: Vec<BenchRun>,
}

/// Начинает прогон: вызывается до запуска игры. Один прогон за раз.
pub fn start(id: &str, world: Option<&str>) -> Res<u64> {
    let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return crate::error::err("Бенчмарк уже идёт");
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let generation = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    *guard = Some(Run {
        generation,
        id: id.to_string(),
        world: world.map(str::to_string),
        started: Instant::now(),
        spawned: None,
        monitor: None,
        loaded_ms: None,
        samples: Samples::default(),
    });
    Ok(generation)
}

/// Discard only the matching reservation before Java acquired a PID.
pub(crate) fn cancel_if_pending(id: &str) {
    let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|run| run.id == id && run.monitor.is_none()) {
        *guard = None;
    }
}

/// Идёт ли сейчас бенчмарк этого профиля.
pub fn is_running(id: &str) -> bool {
    RUN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|r| r.id == id)
}

/// PID процесса игры появился (вызывает конвейер запуска).
pub fn on_pid(id: &str, pid: u32) {
    let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = guard.as_mut() {
        if r.id == id && r.spawned.is_none() && pid != 0 {
            r.spawned = Some(Instant::now());
            r.monitor = Some(ProcessMonitor::new(pid));
        }
    }
}

/// Ищем первый маркер готовности под одной блокировкой на порцию вывода.
pub fn on_logs(id: &str, lines: &[impl AsRef<str>]) {
    let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = guard.as_mut() {
        if r.id != id || r.loaded_ms.is_some() { return; }
        let Some(spawned) = r.spawned else { return; };
        let ready = lines.iter().any(|line| {
            let line = line.as_ref();
            if r.world.is_some() {
                world_ready(line)
            } else {
                !line.contains("[CHAT]") && LOAD_MARKERS.iter().any(|m| line.contains(m))
            }
        });
        if ready { r.loaded_ms = Some((spawned.elapsed().as_millis() as u64).max(1)); }
    }
}

fn world_ready(line: &str) -> bool {
    if !line.split_once("/INFO]").is_some_and(|(header, _)| header.rsplit('[').next() == Some("Server thread")) {
        return false;
    }
    crate::net::game_message(line)
        .and_then(|msg| msg.strip_suffix(" joined the game"))
        .is_some_and(|name| !name.is_empty() && name.len() <= 16 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

/// Один тик сэмплера (вызывается из задачи с интервалом).
pub fn tick(generation: u64) -> bool {
    let monitor = {
        let guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = guard.as_ref().filter(|r| r.generation == generation) else { return false };
        let Some(monitor) = &r.monitor else { return true };
        monitor.clone()
    };
    // Reading process attributes can block. Keep log handling and game exit free.
    let sample = monitor.sample();
    let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(r) = guard.as_mut().filter(|r| r.generation == generation) else { return false };
    if let Some(sample) = sample { r.samples.push(sample); }
    true
}

/// Итоги прогона (для сохранения).
fn summarize(r: &Run, mods: u32) -> BenchRun {
    let (ram_avg, cpu_avg) = r.samples.averages();
    BenchRun {
        date: chrono::Utc::now().timestamp(),
        mc_version: String::new(),
        loader: String::new(),
        mods,
        world: r.world.clone(),
        load_ms: r.loaded_ms.unwrap_or(0),
        preparation_ms: r.spawned.map_or(0, |t| (t-r.started).as_millis() as u64),
        measurement_version: 2,
        ram_avg_mb: ram_avg,
        ram_peak_mb: r.samples.ram_peak,
        cpu_avg,
        cpu_peak: r.samples.cpu_peak,
        samples: r.samples.count,
    }
}

/// Завершает прогон: считает итоги, дописывает в benchmarks.json профиля.
pub fn finish(id: &str, mc_version: &str, loader: &str, mods: u32) -> Res<Option<BenchRun>> {
    let mut guard = RUN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(run) = guard.take() else { return Ok(None) };
    if run.id != id {
        // Чужой game-exit: вернём прогон обратно.
        *guard = Some(run);
        return Ok(None);
    }
    let mut bench = summarize(&run, mods);
    bench.mc_version = mc_version.to_string();
    bench.loader = loader.to_string();
    save_run(id, &bench)?;
    Ok(Some(bench))
}

fn benchmarks_json(id: &str) -> PathBuf {
    paths::instance_dir(id).join("benchmarks.json")
}

fn read_history(path: &std::path::Path) -> Res<BenchFile> {
    match std::fs::read(path) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BenchFile::default()),
        Err(e) => Err(e.into()),
    }
}

fn save_run(id: &str, run: &BenchRun) -> Res<()> {
    use std::io::Write;
    let path = benchmarks_json(id);
    let mut file = read_history(&path)?;
    file.runs.push(run.clone());
    retain_latest(&mut file.runs, 100);
    let mut staged = tempfile::NamedTempFile::new_in(paths::instance_dir(id))?;
    staged.write_all(&serde_json::to_vec_pretty(&file)?)?;
    staged.as_file().sync_all()?;
    staged.persist(&path).map_err(|e| e.error)?;
    Ok(())
}

fn retain_latest<T>(runs: &mut Vec<T>, count: usize) {
    let excess = runs.len().saturating_sub(count);
    runs.drain(..excess);
}

/// Прошлые прогоны профиля, свежие сверху.
pub fn list(id: &str) -> Res<Vec<BenchRun>> {
    let path = benchmarks_json(id);
    let file = read_history(&path)?;
    let mut runs = file.runs;
    runs.reverse();
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn history_retains_latest_hundred_including_new_sample() {
        let mut runs: Vec<_> = (0..=100).collect();
        retain_latest(&mut runs, 100);
        assert_eq!(runs, (1..=100).collect::<Vec<_>>());
    }

    #[test]
    fn marker_line_is_detected() {
        assert!(LOAD_MARKERS
            .iter()
            .any(|m| "[Render thread/INFO]: Sound engine started".contains(m)));
        assert!(LOAD_MARKERS.iter().any(|m| "[Render thread/INFO]: Created: 1024x512x4 minecraft:textures/atlas/blocks.png".contains(m)));
        assert!(!LOAD_MARKERS
            .iter()
            .any(|m| "[main/INFO]: Loading Minecraft 1.21".contains(m)));
    }

    #[test]
    fn world_benchmark_accepts_vanilla_and_logger_bearing_forge_join_lines() {
        for line in [
            "[17:21:40] [Server thread/INFO]: Fixture_1 joined the game",
            "[17:21:40] [Server thread/INFO] [minecraft/MinecraftServer]: Fixture_1 joined the game",
        ] { assert!(world_ready(line)); }
        for line in [
            "[Server thread/INFO]: [CHAT] Fixture_1 joined the game",
            "[Render thread/INFO]: Fixture_1 joined the game",
            "[Server thread/WARN] [minecraft/MinecraftServer]: Fixture_1 joined the game",
            "[Server thread/INFO]: Fixture_1 lost connection",
        ] { assert!(!world_ready(line)); }
    }

    #[test]
    fn monitor_reads_only_a_live_process_and_releases_its_history() {
        assert!(ProcessMonitor::new(0).sample().is_none());
        let monitor = ProcessMonitor::new(std::process::id());
        assert!(monitor.sample().unwrap().cpu_pct.is_finite());
        let in_flight = monitor.clone();
        let history = Arc::downgrade(&monitor.sys);
        drop(monitor);
        assert!(in_flight.sample().is_some());
        drop(in_flight);
        assert!(history.upgrade().is_none());
    }

    #[test]
    fn stats_average_and_peaks() {
        let mut s = Samples::default();
        assert_eq!(s.averages(), (0, 0.0));
        assert_eq!((s.count, s.ram_peak, s.cpu_peak), (0, 0, 0.0));
        for (ram_mb, cpu_pct) in [(1000, 10.0), (2000, 30.0), (3000, 20.0)] {
            s.push(Sample { ram_mb, cpu_pct });
        }
        let (ram_avg, cpu_avg) = s.averages();
        assert_eq!(s.count, 3);
        assert_eq!(ram_avg, 2000);
        assert_eq!(s.ram_peak, 3000);
        assert!((cpu_avg - 20.0).abs() < 0.01);
        assert!((s.cpu_peak - 30.0).abs() < 0.01);
    }

    /// Полный цикл прогона на временной папке без реальной игры.
    #[test]
    fn start_log_finish_round_trip() {
        let id = "b3ncht3st00000000000000000000000ff";
        let dir = paths::instance_dir(id);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(start(id, Some("bench_world")).is_ok());
        assert!(start(id, None).is_err(), "повторный старт запрещён");
        on_pid(id, 42);
        on_logs(id, &["[main/INFO]: Loading Minecraft"]);
        std::thread::sleep(Duration::from_millis(2));
        on_logs(id, &["[Render thread/INFO]: Sound engine started", "[Render thread/INFO]: Sound engine started"]);

        assert!(RUN.lock().unwrap().as_ref().unwrap().loaded_ms.is_none(), "sound engine is not world readiness");
        on_logs(id, &["unrelated", "[Server thread/INFO] [minecraft/MinecraftServer]: Alex joined the game", "later"]);
        let done = finish(id, "1.21.1", "fabric", 12);
        let run = done.unwrap().expect("run finished");
        assert_eq!(run.mc_version, "1.21.1");
        assert_eq!(run.mods, 12);
        assert!(run.load_ms >= 2, "маркер загрузки учтён: {}", run.load_ms);
        assert_eq!(run.ram_avg_mb, 0, "без сэмплов память нулевая");

        let listed = list(id).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].loader, "fabric");

        // A benchmark must collect without a visible console or any UI poll.
        let generation = start(id, None).unwrap();
        assert!(tick(generation));
        on_pid(id, std::process::id());
        assert!(!tick(generation - 1));
        assert!(tick(generation));
        let measured = finish(id, "1.21.1", "fabric", 12).unwrap().unwrap();
        assert_eq!(measured.samples, 1);
        assert!(!tick(generation));

        let path = benchmarks_json(id);
        for damaged in [b"{\"runs\":[".as_slice(), b"{}".as_slice()] {
            std::fs::write(&path, damaged).unwrap();
            assert!(list(id).is_err());
            assert!(start(id, None).is_ok());
            assert!(finish(id, "1.21.1", "fabric", 12).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), damaged);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(start(id, None).is_ok());
        assert!(finish(id, "1.21.1", "fabric", 12).is_err());
        assert!(path.is_dir(), "do not replace an inaccessible history");
        std::fs::remove_dir(&path).unwrap();
        assert!(list(id).unwrap().is_empty());

        // После завершения можно стартовать снова; отмена чистит состояние.
        assert!(start(id, None).is_ok());
        cancel_if_pending(id);
        assert!(start(id, None).is_ok());
        cancel_if_pending(id);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
