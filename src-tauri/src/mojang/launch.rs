use crate::error::{err, AppError, Res};
use crate::http::{download_all, Dl, Progress};
use crate::models::{Account, AccountKind, Instance, Loader};
use crate::state::AppState;
use crate::{paths, store};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tauri::{AppHandle, Emitter};

#[derive(Clone, serde::Serialize)]
pub struct GameLog {
    pub id: String,
    pub line: String,
}

/// Процесс игры запущен. Отдельное событие: кнопка «Остановить» не должна
/// зависеть от того, успела ли игра что-то написать в stdout.
#[derive(Clone, serde::Serialize)]
pub struct GameStart {
    pub id: String,
}

#[derive(Clone, serde::Serialize)]
pub struct GameExit {
    pub id: String,
    pub code: Option<i32>,
}

/// Результат конвейера запуска: игра завершилась либо пользователь нажал «Остановить».
enum Outcome {
    Done(Option<i32>),
    Cancelled,
}

/// Обёртка шага конвейера: ждём либо результат, либо сигнал остановки.
async fn step<T>(
    fut: impl std::future::Future<Output = Res<T>>,
    kill_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Option<Res<T>> {
    tokio::select! {
        biased;
        _ = &mut *kill_rx => None,
        r = fut => Some(r),
    }
}

/// Выполняет шаг; при остановке возвращает `Outcome::Cancelled` из конвейера.
macro_rules! step_or_cancel {
    ($kill:expr, $fut:expr) => {
        match step($fut, $kill).await {
            Some(r) => r?,
            None => return Ok(Outcome::Cancelled),
        }
    };
}

/// Ключ дедупликации classpath: `group:artifact[:classifier]`.
fn cp_key(name: &str) -> String {
    let p: Vec<&str> = name.split(':').collect();
    if p.len() >= 4 {
        format!("{}:{}:{}", p[0], p[1], p[3])
    } else if p.len() >= 2 {
        format!("{}:{}", p[0], p[1])
    } else {
        name.to_string()
    }
}

/// Разбивает строку JVM-аргументов по пробелам, учитывая двойные кавычки.
fn split_args(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut has = false;
    for c in s.chars() {
        match c {
            '"' => {
                in_quote = !in_quote;
                has = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Quick Play is described by the release metadata, not its naming scheme.
fn quick_play_supported(args: &[crate::mojang::rules::Arg], feature: &str) -> bool {
    args.iter().any(|arg| match arg {
        crate::mojang::rules::Arg::Ruled { rules, .. } => rules.iter().any(|r| {
            r.action == "allow" && r.features.as_ref().and_then(|f| f.get(feature)) == Some(&true)
        }),
        _ => false,
    })
}

fn legacy_server_address(server: &str) -> (&str, &str) {
    if let Some(bracketed) = server.strip_prefix('[') {
        if let Some((host, port)) = bracketed.split_once(']') {
            return (
                host,
                port.strip_prefix(':')
                    .filter(|p| p.parse::<u16>().is_ok())
                    .unwrap_or("25565"),
            );
        }
    }
    match server.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && port.parse::<u16>().is_ok() => (host, port),
        _ => (server, "25565"),
    }
}

/// Save the repository-published checksum for versioned Maven artifacts.
/// A fully verified cache can then start without a live Maven provider.
async fn maven_sha1(http: &reqwest::Client, url: &str, local: &Path) -> Res<String> {
    let name = local.file_name().unwrap_or_default().to_string_lossy();
    let cache = local.with_file_name(format!("{name}.arbuz-checksum.json"));
    let saved: Option<(String, String)> = crate::store::read_json(&cache).await.unwrap_or_default();
    if let Some((_, sha)) = saved.filter(|(source, s)| {
        source == url && s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        return Ok(sha);
    }
    let sha = crate::http::fetch_sha1(http, url).await
        .ok_or_else(|| AppError::Msg(format!("Нет проверенной контрольной суммы библиотеки {name}; подключитесь к сети для установки или восстановления.")))?;
    crate::store::write_json_atomic(&cache, &(url, &sha)).await?;
    Ok(sha)
}

/// Распаковка нативных jar-ов: пропускаем `META-INF/` и пути из `exclude`,
/// защищаемся от выхода за пределы каталога (включая `C:` и UNC-пути).
fn extract_natives(jar: &Path, out: &Path, excludes: &[String]) -> Res<()> {
    let f = std::fs::File::open(jar)?;
    let mut z = zip::ZipArchive::new(f)?;
    for i in 0..z.len() {
        let mut entry = z.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let raw = entry.name().replace('\\', "/");
        if raw.starts_with("META-INF/") {
            continue;
        }
        if excludes.iter().any(|ex| raw.starts_with(ex.as_str())) {
            continue;
        }
        let Some(rel) = crate::content::safe_rel(&raw) else {
            continue;
        };
        let out_path = out.join(&rel);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut w = std::fs::File::create(&out_path)?;
        std::io::copy(&mut entry, &mut w)?;
    }
    Ok(())
}

/// Относительный путь библиотеки внутри `shared/libraries`: берётся из
/// `downloads.artifact.path` либо вычисляется из maven-имени. `None`, если
/// путь пустой или может вывести за пределы каталога библиотек.
fn lib_rel(path: Option<&String>, name: &str) -> Option<String> {
    let rel = match path {
        Some(p) => p.clone(),
        None => crate::mojang::rules::maven_path(name)?,
    };
    crate::content::safe_rel(&rel).map(|_| rel)
}

/// Запуск игры. Возвращает `Ok(())` и тогда, когда запуск отменён пользователем.
pub async fn launch(
    app: AppHandle,
    state: &AppState,
    id: String,
    world: Option<String>,
    server: Option<String>,
    scan_override: bool,
) -> Res<()> {
    // Reserve the profile before account/launcher work so the frontend can
    // deliver a cancellation as soon as the backend accepts the launch.
    let (kill_tx, mut kill_rx) = tokio::sync::oneshot::channel::<()>();
    let inst = {
        let _operation = state.lock_profile_operation(&id).await;
        let mut running = state.running.lock().await;
        if running.contains_key(&id) {
            return err("Профиль уже запущен");
        }
        let inst = match store::read_instance(&id).await {
            Ok(inst) => inst,
            Err(e) => {
                crate::benchmark::cancel_if_pending(&id);
                return Err(e);
            }
        };
        if let Err(e) = crate::content::transaction::require_ready(&paths::instance_minecraft_dir(&id)) {
            crate::benchmark::cancel_if_pending(&id);
            return Err(e);
        }
        running.insert(id.clone(), Some(kill_tx));
        inst
    };
    let _ = app.emit("launch-ready", GameStart { id: id.clone() });

    let result = match step(crate::accounts::active(), &mut kill_rx).await {
        None => Ok(Outcome::Cancelled),
        Some(Ok(Some(acc))) => {
            run(
                &app,
                state,
                &id,
                &inst,
                &acc,
                world,
                server,
                scan_override,
                &mut kill_rx,
            )
            .await
        }
        Some(Ok(None)) => err("Выберите аккаунт"),
        Some(Err(e)) => Err(e),
    };
    let started = state.game_pids.lock().await.remove(&id).is_some();

    if !started {
        crate::benchmark::cancel_if_pending(&id);
    } else if crate::benchmark::is_running(&id) {
        let mods = std::fs::read_dir(paths::instance_minecraft_dir(&id).join("mods"))
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        e.path().is_file()
                            && e.path()
                                .extension()
                                .is_some_and(|x| x.eq_ignore_ascii_case("jar"))
                    })
                    .count() as u32
            })
            .unwrap_or(0);
        if let Some(run) =
            crate::benchmark::finish(&id, &inst.mc_version, inst.loader.label(), mods)
        {
            let _ = app.emit("bench-done", run);
        }
    }

    let exit_code = match &result {
        Ok(Outcome::Done(code)) => *code,
        _ => None,
    };
    let _ = crate::logs::journal_finish(&id, exit_code).await;
    let _ = crate::plugins::call_hook(
        "game.exit",
        &serde_json::json!({ "instanceId": id, "code": exit_code }),
    );
    if matches!(exit_code, Some(code) if code != 0) {
        let _ = crate::plugins::call_hook(
            "game.crash",
            &serde_json::json!({ "instanceId": id, "code": exit_code }),
        );
    }
    let _ = crate::plugins::call_hook(
        "game.exit.after",
        &serde_json::json!({ "instanceId": id, "code": exit_code }),
    );

    // Keep the reservation until all old-process bookkeeping is complete.
    state.running.lock().await.remove(&id);
    match result {
        Ok(Outcome::Done(code)) => {
            let _ = app.emit(
                "game-exit",
                GameExit {
                    id: id.clone(),
                    code,
                },
            );
            Ok(())
        }
        Ok(Outcome::Cancelled) => {
            let _ = app.emit(
                "game-exit",
                GameExit {
                    id: id.clone(),
                    code: None,
                },
            );
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Конвейер: сканер, файлы, библиотеки, ассеты, Java, аргументы, процесс, учёт времени.
async fn run(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    inst: &Instance,
    acc: &Account,
    world: Option<String>,
    server: Option<String>,
    scan_override: bool,
    kill_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Res<Outcome> {
    // E. Начало.
    let _ = app.emit(
        "progress",
        Progress {
            id: id.to_string(),
            pct: 0.0,
        },
    );

    // Плагины могут отменить запуск (например, свой родительский контроль).
    let hook = crate::plugins::call_hook(
        "instance.launch.before",
        &serde_json::json!({
            "instanceId": id,
            "name": inst.name,
            "mcVersion": inst.mc_version,
            "loader": inst.loader.label(),
        }),
    );
    if let Some(cancel) = hook.iter().rev().find_map(|r| {
        r.result
            .get("cancel")
            .and_then(|v| v.as_bool())
            .filter(|v| *v)
            .map(|_| r.result.clone())
    }) {
        let msg = cancel
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("Запуск отменён плагином");
        return err(msg.to_string());
    }

    // D. Защита Fractureiser работает всегда, даже если обычный сканер
    // выключен или пользователь подтвердил «запустить всё равно».
    if state.config.lock().await.fractureiser_guard {
        crate::scanner::fractureiser::enforce_instance(id).await?;
    }

    // D1. Сканер модов: до скачивания чего-либо. Пользователь мог явно
    // подтвердить «запустить всё равно» — тогда гейт пропускается.
    crate::scanner::launch_gate(state, id, scan_override).await?;

    // D2. Синхронизация настроек: подмешать выбранные ключи options.txt
    // и servers.dat из главного профиля до старта игры.
    if let Some(sync) = state.config.lock().await.sync.clone() {
        crate::sync::apply_before_launch(id, &sync).await?;
    }

    // F. Resolve the real base before selecting Java/loader and keep the client
    // source attached to the hierarchy node that owns it.
    use crate::mojang::versions;
    let base = step_or_cancel!(kill_rx, versions::merged(&state.http, &inst.mc_version));
    let required = base
        .java_version
        .as_ref()
        .map(|j| j.major_version)
        .unwrap_or(0);
    let initial_java = crate::java::required_major(inst.java_major, required)?;
    let explicit_java = inst
        .java_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    if let Some(path) = explicit_java {
        step_or_cancel!(kill_rx, crate::java::verify_java(Path::new(path), required));
    }
    let (vj, jar_lo) = if matches!(inst.loader, Loader::Vanilla) {
        (base, 0.0)
    } else {
        // The installer directly observes cancellation, terminates the child,
        // and waits for it before dropping the shared install guard.
        let installed =
            match crate::loaders::install(app, state, id, inst, initial_java, 0.0, 10.0, kill_rx)
                .await?
            {
                Some(installed) => installed,
                None => return Ok(Outcome::Cancelled),
            };
        if inst.loader_version.as_deref() != Some(installed.loader_version.as_str()) {
            let _operation = state.lock_profile_operation(id).await;
            let mut fresh = store::read_instance(id).await?;
            // Do not overwrite another loader choice saved during this launch.
            if fresh.mc_version == inst.mc_version
                && fresh.loader.label() == inst.loader.label()
                && fresh.loader_version == inst.loader_version
            {
                fresh.loader_version = Some(installed.loader_version);
                store::write_instance(&fresh).await?;
            }
        }
        (
            step_or_cancel!(
                kill_rx,
                versions::merged(&state.http, &installed.profile_id)
            ),
            10.0,
        )
    };

    let required_java = vj
        .java_version
        .as_ref()
        .map(|j| j.major_version)
        .unwrap_or(required);
    let java_major = crate::java::required_major(inst.java_major, required_java)?;
    if required_java != required {
        if let Some(path) = explicit_java {
            step_or_cancel!(
                kill_rx,
                crate::java::verify_java(Path::new(path), required_java)
            );
        }
    }

    let client = vj
        .client
        .as_ref()
        .ok_or_else(|| AppError::Msg("У версии Minecraft нет клиентского JAR".into()))?;
    if let Some(download) = &client.download {
        step_or_cancel!(
            kill_rx,
            download_all(
                app,
                &state.http,
                id,
                vec![Dl {
                    url: download.url.clone(),
                    path: client.path.clone(),
                    sha1: download.sha1.clone(),
                    sha256: None,
                    size: download.size,
                }],
                jar_lo,
                30.0
            )
        );
    } else if !client.path.is_file() {
        return err("Импортированный клиентский JAR больше не найден");
    }

    // G. (30 → 65) библиотеки и нативы.
    let server = server.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let game_args = vj
        .arguments
        .as_ref()
        .map(|a| a.game.as_slice())
        .unwrap_or(&[]);
    let quick_world =
        world.is_some() && quick_play_supported(game_args, "is_quick_play_singleplayer");
    let quick_server = !quick_world
        && server.is_some()
        && quick_play_supported(game_args, "is_quick_play_multiplayer");
    if world.is_some() && !quick_world {
        return err("Эта версия Minecraft не поддерживает прямой вход в мир. Запустите игру и выберите мир в меню.");
    }
    let mut feats: HashMap<&str, bool> = HashMap::new();
    feats.insert("has_custom_resolution", false);
    feats.insert("is_demo_user", false);
    feats.insert("has_quick_plays_support", quick_world || quick_server);
    feats.insert("is_quick_play_singleplayer", quick_world);
    feats.insert("is_quick_play_multiplayer", quick_server);

    let mut lib_items: Vec<Dl> = Vec::new();
    let mut cp_entries: Vec<(String, PathBuf)> = Vec::new();
    let mut native_jars: Vec<(PathBuf, Vec<String>)> = Vec::new();

    for lib in &vj.libraries {
        if !crate::mojang::rules::native_classifier_ok(&lib.name) {
            continue;
        }
        if !crate::mojang::rules::allowed(&lib.rules, &feats) {
            continue;
        }

        // Нативы (старые версии): скачиваем classifier, в classpath не кладём.
        if let Some(nat) = &lib.natives {
            let arch = if cfg!(target_arch = "x86") {
                "32"
            } else if cfg!(target_arch = "aarch64") {
                "arm64"
            } else {
                "64"
            };
            let key = nat
                .get(crate::mojang::rules::OS_NAME)
                .map(|s| s.replace("${arch}", arch));
            if let Some(key) = key {
                if let Some(art) = lib
                    .downloads
                    .as_ref()
                    .and_then(|d| d.classifiers.as_ref())
                    .and_then(|c| c.get(&key))
                {
                    let rel = match lib_rel(art.path.as_ref(), &lib.name) {
                        Some(r) => r,
                        None => return err("Некорректный путь библиотеки в профиле версии"),
                    };
                    let abs = paths::libraries_dir().join(&rel);
                    lib_items.push(Dl {
                        url: art.url.clone(),
                        path: abs.clone(),
                        sha1: art.sha1.clone(),
                        sha256: None,
                        size: art.size,
                    });
                    let excludes = lib
                        .extract
                        .as_ref()
                        .map(|e| e.exclude.clone())
                        .unwrap_or_default();
                    native_jars.push((abs, excludes));
                }
            }
            continue;
        }

        // Обычная библиотека с артефактом.
        if let Some(art) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
            let rel = match lib_rel(art.path.as_ref(), &lib.name) {
                Some(r) => r,
                None => return err("Некорректный путь библиотеки в профиле версии"),
            };
            let abs = paths::libraries_dir().join(&rel);
            lib_items.push(Dl {
                url: art.url.clone(),
                path: abs.clone(),
                sha1: art.sha1.clone(),
                sha256: None,
                size: art.size,
            });
            cp_entries.push((cp_key(&lib.name), abs));
            continue;
        }

        // Fabric-подобные: путь из maven-имени, url из базы библиотеки.
        // Профиль не содержит хеша, поэтому берём опубликованный `.sha1`.
        if let Some(base) = &lib.url {
            let Some(rel) = lib_rel(None, &lib.name) else {
                return err("Некорректное имя библиотеки в профиле версии");
            };
            let abs = paths::libraries_dir().join(&rel);
            let url = format!("{base}{rel}");
            let sha1 = step_or_cancel!(kill_rx, maven_sha1(&state.http, &url, &abs));
            lib_items.push(Dl {
                url,
                path: abs.clone(),
                sha1: Some(sha1),
                sha256: None,
                size: 0,
            });
            cp_entries.push((cp_key(&lib.name), abs));
        }
    }

    step_or_cancel!(
        kill_rx,
        download_all(app, &state.http, id, lib_items, 30.0, 65.0)
    );

    // H. Classpath: дедупликация по ключу, первое вхождение, client jar последним.
    let mut seen: HashSet<String> = HashSet::new();
    let mut cp: Vec<PathBuf> = Vec::new();
    for (k, p) in cp_entries {
        if seen.insert(k) {
            cp.push(p);
        }
    }
    cp.push(client.path.clone());
    let sep = if cfg!(windows) { ";" } else { ":" };
    let classpath = cp
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    // I. Распаковка нативов.
    let natives_dir = paths::instance_natives_dir(id);
    let jars = native_jars;
    let natives_out = natives_dir.clone();
    tokio::task::spawn_blocking(move || -> Res<()> {
        std::fs::create_dir_all(&natives_out)?;
        for (jar, excludes) in &jars {
            extract_natives(jar, &natives_out, excludes)?;
        }
        Ok(())
    })
    .await??;

    // J. (65 → 90) assets, including named views for old clients.
    let mut game_assets = paths::assets_dir();
    if let Some(ai) = &vj.asset_index {
        let mut plan = step_or_cancel!(
            kill_rx,
            crate::mojang::assets::plan(app, &state.http, id, ai, 65.0)
        );
        let jobs = std::mem::take(&mut plan.downloads);
        step_or_cancel!(
            kill_rx,
            download_all(app, &state.http, id, jobs, 66.0, 90.0)
        );
        game_assets = plan.game_assets();
        // Wait for this scoped filesystem operation before releasing the
        // profile, even if Stop arrives during the final copy.
        tokio::task::spawn_blocking(move || plan.materialize_legacy()).await??;
    }

    // K. (90 → 95) Java.
    let java: PathBuf = match explicit_java {
        Some(p) => PathBuf::from(p),
        None => step_or_cancel!(
            kill_rx,
            crate::java::ensure_java(app, &state.http, id, java_major, 90.0, 95.0)
        ),
    };

    // L. Токен.
    let token: String = match acc.kind {
        AccountKind::Offline => "0".to_string(),
        AccountKind::Elyby => {
            step_or_cancel!(kill_rx, crate::accounts::elyby::token(&state.http, acc))
        }
        AccountKind::Littleskin => step_or_cancel!(
            kill_rx,
            crate::accounts::littleskin::token(&state.http, acc)
        ),
        AccountKind::Microsoft => {
            step_or_cancel!(kill_rx, crate::accounts::microsoft::token(&state.http, acc))
        }
        AccountKind::Plugin => {
            let provider = crate::accounts::plugin_provider(&acc.id).unwrap_or_default();
            let results = crate::plugins::call_hook(
                "auth.token",
                &serde_json::json!({
                    "accountId": acc.id,
                    "provider": provider,
                    "name": acc.name,
                }),
            );
            let token = results.iter().rev().find_map(|r| {
                r.result
                    .get("token")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            });
            match token.or_else(|| crate::accounts::plugin_token(&acc.id)) {
                Some(t) => t,
                None => return err("Плагин не выдал токен для этого аккаунта"),
            }
        }
    };

    let injector_url: Option<&str> = match acc.kind {
        AccountKind::Elyby => Some("ely.by"),
        AccountKind::Littleskin => Some(crate::accounts::littleskin::INJECTOR_URL),
        _ => None,
    };
    let authlib: Option<(&str, PathBuf)> = match injector_url {
        Some(url) => Some((
            url,
            step_or_cancel!(kill_rx, crate::accounts::elyby::injector(&state.http)),
        )),
        None => None,
    };

    // M. Аргументы.
    let mut subst: HashMap<&str, String> = HashMap::new();
    subst.insert("auth_player_name", acc.name.clone());
    subst.insert("version_name", vj.id.clone());
    subst.insert(
        "game_directory",
        paths::instance_minecraft_dir(id)
            .to_string_lossy()
            .to_string(),
    );
    subst.insert(
        "assets_root",
        paths::assets_dir().to_string_lossy().to_string(),
    );
    subst.insert(
        "assets_index_name",
        vj.asset_index
            .as_ref()
            .map(|a| a.id.clone())
            .unwrap_or_default(),
    );
    subst.insert("auth_uuid", acc.id.clone());
    subst.insert("auth_access_token", token.clone());
    subst.insert(
        "auth_session",
        if matches!(acc.kind, AccountKind::Offline) {
            token.clone()
        } else {
            format!("token:{}:{}", token, acc.id.replace('-', ""))
        },
    );
    subst.insert("game_assets", game_assets.to_string_lossy().into_owned());
    subst.insert(
        "quickPlayPath",
        paths::instance_minecraft_dir(id)
            .join("arbuz-quick-play.json")
            .to_string_lossy()
            .into_owned(),
    );
    subst.insert("quickPlaySingleplayer", world.clone().unwrap_or_default());
    subst.insert(
        "quickPlayMultiplayer",
        server.unwrap_or_default().to_string(),
    );
    subst.insert("clientid", "arbuz-launcher".to_string());
    subst.insert("auth_xuid", "0".to_string());
    subst.insert(
        "user_type",
        if matches!(acc.kind, AccountKind::Microsoft) {
            "msa"
        } else {
            "mojang"
        }
        .to_string(),
    );
    subst.insert("version_type", "release".to_string());
    subst.insert("resolution_width", inst.width.to_string());
    subst.insert("resolution_height", inst.height.to_string());
    subst.insert(
        "natives_directory",
        natives_dir.to_string_lossy().to_string(),
    );
    subst.insert("launcher_name", "Arbuz Launcher".to_string());
    subst.insert("launcher_version", env!("CARGO_PKG_VERSION").to_string());
    subst.insert("classpath", classpath.clone());
    subst.insert("classpath_separator", sep.to_string());
    subst.insert(
        "library_directory",
        paths::libraries_dir().to_string_lossy().to_string(),
    );
    subst.insert("user_properties", "{}".to_string());

    let mut args: Vec<String> = Vec::new();
    // 1. Память.
    args.push(format!("-Xms{}M", inst.ram_min_mb));
    args.push(format!("-Xmx{}M", inst.ram_max_mb));
    // 2. authlib-injector для Ely.by/LittleSkin.
    if let Some((url, jar)) = &authlib {
        args.push(format!("-javaagent:{}={}", jar.to_string_lossy(), url));
    }
    // 3. JVM-аргументы профиля.
    args.extend(split_args(&inst.jvm_args));
    // 4. JVM-аргументы версии.
    if let Some(pargs) = &vj.arguments {
        for a in crate::mojang::rules::flat(&pargs.jvm, &feats) {
            args.push(crate::mojang::rules::subst(&a, &subst));
        }
    } else {
        args.push(format!(
            "-Djava.library.path={}",
            natives_dir.to_string_lossy()
        ));
        args.push("-cp".to_string());
        args.push(classpath.clone());
    }
    #[cfg(windows)]
    let (guard, clipboard) = {
        let (on, lvl, clipboard) = {
            let c = state.config.lock().await;
            (
                c.mod_isolation_enabled,
                c.mod_isolation_level.clone(),
                c.mod_isolation_clipboard,
            )
        };
        let has_isolated = !crate::content::load_meta(id).await.isolated.is_empty();
        (crate::sandbox::level_of(on, &lvl, has_isolated), clipboard)
    };
    #[cfg(windows)]
    let sandbox_temp = if guard != crate::sandbox::OFF {
        let cbox = paths::instance_dir(id).join("container");
        let ctemp = cbox.join("temp");
        tokio::fs::create_dir_all(&ctemp).await?;
        // These are VM options. Keep them ahead of the Java main class.
        args.push(format!("-Djava.io.tmpdir={}", ctemp.display()));
        args.push("-XX:-UsePerfData".into());
        if guard == crate::sandbox::STRICT {
            for d in ["home", "appdata", "local"] {
                tokio::fs::create_dir_all(cbox.join(d)).await?;
            }
            args.push(format!("-Duser.home={}", cbox.join("home").display()));
        }
        Some(ctemp)
    } else {
        None
    };

    // 5. Главный класс.
    let main_class = match &vj.main_class {
        Some(m) => m.clone(),
        None => return err("В версии нет mainClass"),
    };
    args.push(main_class);
    // 6. Игровые аргументы.
    if let Some(pargs) = &vj.arguments {
        for a in crate::mojang::rules::flat(&pargs.game, &feats) {
            args.push(crate::mojang::rules::subst(&a, &subst));
        }
    } else if let Some(ma) = &vj.minecraft_arguments {
        for a in split_args(ma) {
            args.push(crate::mojang::rules::subst(&a, &subst));
        }
    }
    // 7. Окно.
    if inst.fullscreen {
        args.push("--fullscreen".to_string());
    } else {
        args.push("--width".to_string());
        args.push(inst.width.to_string());
        args.push("--height".to_string());
        args.push(inst.height.to_string());
    }
    // Legacy multiplayer argument syntax only when Quick Play is absent.
    if !quick_world && !quick_server {
        if let Some(server) = server {
            let (host, port) = legacy_server_address(server);
            args.extend([
                "--server".to_string(),
                host.to_string(),
                "--port".to_string(),
                port.to_string(),
            ]);
        }
    }

    // Keep replacements of sensitive launcher files protected while Java runs.
    #[cfg(windows)]
    let _protection = if guard != crate::sandbox::OFF {
        let _files = crate::sandbox::PROTECTED_FILES_GATE.lock().await;
        let active = crate::sandbox::ProtectedSession::begin();
        let profile_id = id.to_string();
        tokio::task::spawn_blocking(move || crate::sandbox::prepare(guard, &profile_id)).await??;
        Some(active)
    } else {
        None
    };

    // O. Процесс.
    let mut cmd = tokio::process::Command::new(&java);
    cmd.args(&args)
        .current_dir(paths::instance_minecraft_dir(id))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(t) = &sandbox_temp {
        cmd.env("TEMP", t).env("TMP", t);
    }
    #[cfg(windows)]
    if guard == crate::sandbox::STRICT {
        let cbox = paths::instance_dir(id).join("container");
        cmd.env("HOME", cbox.join("home"))
            .env("USERPROFILE", cbox.join("home"))
            .env("APPDATA", cbox.join("appdata"))
            .env("LOCALAPPDATA", cbox.join("local"));
    }
    #[cfg(windows)]
    cmd.creation_flags(
        crate::sandbox::CREATE_NO_WINDOW
            | if guard == crate::sandbox::OFF {
                0
            } else {
                crate::sandbox::CREATE_SUSPENDED
            },
    );
    // A stop request during argument/sandbox preparation must not start Java.
    match kill_rx.try_recv() {
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
        _ => return Ok(Outcome::Cancelled),
    }
    let mut child = cmd.spawn()?;

    #[cfg(windows)]
    let _isolation_job = if guard != crate::sandbox::OFF {
        let result = match (child.raw_handle(), child.id()) {
            (Some(handle), Some(pid)) => {
                crate::sandbox::apply_and_resume(handle, pid, guard, clipboard)
            }
            _ => err("Не удалось получить остановленный процесс Java для изоляции"),
        };
        match result {
            Ok(job) => Some(job),
            Err(e) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(e);
            }
        }
    } else {
        None
    };
    state
        .game_pids
        .lock()
        .await
        .insert(id.to_string(), child.id().unwrap_or(0));
    crate::benchmark::on_pid(id, child.id().unwrap_or(0));
    crate::logs::journal_start(id);
    let _ = app.emit("game-start", GameStart { id: id.to_string() });
    let _ = crate::plugins::call_hook(
        "game.start",
        &serde_json::json!({ "instanceId": id, "name": inst.name, "mcVersion": inst.mc_version }),
    );

    // O. Чтение логов (токен маскируем, если он длиннее 8 символов).
    let mask = if token.len() > 8 {
        token.clone()
    } else {
        String::new()
    };

    let mut readers: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    if let Some(stdout) = child.stdout.take() {
        let app2 = app.clone();
        let id2 = id.to_string();
        let m = mask.clone();
        readers.push(tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        crate::benchmark::on_log(&id2, &line);
                        let line = if m.is_empty() {
                            line
                        } else {
                            line.replace(&m, "***")
                        };
                        let _ = app2.emit(
                            "game-log",
                            GameLog {
                                id: id2.clone(),
                                line,
                            },
                        );
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }));
    }

    if let Some(stderr) = child.stderr.take() {
        let app2 = app.clone();
        let id2 = id.to_string();
        let m = mask;
        readers.push(tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        crate::benchmark::on_log(&id2, &line);
                        let line = if m.is_empty() {
                            line
                        } else {
                            line.replace(&m, "***")
                        };
                        let _ = app2.emit(
                            "game-log",
                            GameLog {
                                id: id2.clone(),
                                line,
                            },
                        );
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }));
    }

    // P. Готово к игре.
    let _ = app.emit(
        "progress",
        Progress {
            id: id.to_string(),
            pct: 100.0,
        },
    );

    // Q. Ожидание завершения.
    let start = std::time::Instant::now();
    let mut status: Option<std::process::ExitStatus> = None;
    let mut killed = false;
    tokio::select! {
        st = child.wait() => { status = st.ok(); }
        _ = &mut *kill_rx => { killed = true; }
    }
    if killed {
        let _ = child.kill().await;
        status = child.wait().await.ok();
    }

    // R. Учёт времени игры.
    let elapsed = start.elapsed().as_secs();
    // Дожидаемся задач-читателей: иначе последние строки лога придут во фронтенд
    // уже после game-exit и снова «оживят» завершённый профиль.
    for mut h in readers {
        // Descendant processes can inherit stdout/stderr and keep the pipes open.
        if tokio::time::timeout(std::time::Duration::from_secs(2), &mut h)
            .await
            .is_err()
        {
            h.abort();
            let _ = h.await;
        }
    }
    let _operation = state.lock_profile_operation(id).await;
    let mut fresh = store::read_instance(id).await?;
    fresh.playtime_sec += elapsed;
    let key = chrono::Local::now().format("%Y-%m-%d").to_string();
    *fresh.playtime_days.entry(key).or_insert(0) += elapsed;
    fresh.last_played = Some(chrono::Utc::now().timestamp());
    store::write_instance(&fresh).await?;

    if killed {
        Ok(Outcome::Cancelled)
    } else {
        Ok(Outcome::Done(status.and_then(|s| s.code())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_quick_play_from_year_numbered_metadata() {
        let meta: crate::mojang::versions::VersionJson = serde_json::from_str(r#"{
            "id":"26.2", "arguments":{"game":[
                {"rules":[{"action":"allow","features":{"is_quick_play_singleplayer":true}}],"value":["--quickPlaySingleplayer","${quickPlaySingleplayer}"]}
            ]}, "javaVersion":{"majorVersion":25}
        }"#).unwrap();
        let args = meta.arguments.unwrap().game;
        assert!(quick_play_supported(&args, "is_quick_play_singleplayer"));
        assert!(!quick_play_supported(&args, "is_quick_play_multiplayer"));
        assert!(!quick_play_supported(&[], "is_quick_play_singleplayer"));
        assert_eq!(
            crate::java::required_major(21, meta.java_version.unwrap().major_version).unwrap(),
            25
        );
    }

    #[test]
    fn legacy_join_understands_ipv6() {
        assert_eq!(
            legacy_server_address("example.invalid:25566"),
            ("example.invalid", "25566")
        );
        assert_eq!(
            legacy_server_address("2001:db8::1"),
            ("2001:db8::1", "25565")
        );
        assert_eq!(
            legacy_server_address("[2001:db8::1]:25566"),
            ("2001:db8::1", "25566")
        );
    }
}
