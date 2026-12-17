//! Сборщик серверных паков: Vanilla, Paper, Purpur, Fabric, Quilt, Forge,
//! NeoForge. Скачивает серверное ядро, копирует моды и конфиги профиля и
//! упаковывает всё в zip со скриптами запуска.

use crate::error::{err, Res};
use crate::paths;
use crate::state::AppState;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ServerPackResult {
    pub path: String,
    pub files: u32,
    pub bytes: u64,
    pub loader: String,
    pub mc_version: String,
}

async fn get_json(state: &AppState, url: &str) -> Res<Value> {
    Ok(state
        .http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?)
}

async fn download(request: reqwest::RequestBuilder, dest: &Path) -> Res<u64> {
    let mut response = request.send().await?.error_for_status()?;
    let mut file = tokio::fs::File::create(dest).await?;
    let mut len = 0u64;
    while let Some(bytes) = response.chunk().await? {
        file.write_all(&bytes).await?;
        len += bytes.len() as u64;
    }
    file.flush().await?;
    if len == 0 {
        return err("Провайдер вернул пустой серверный JAR");
    }
    Ok(len)
}

fn validate_downloaded_jar(path: &Path) -> Res<()> {
    let file = std::fs::File::open(path)?;
    let archive = zip::ZipArchive::new(file).map_err(|error| {
        crate::error::AppError::Msg(format!(
            "Провайдер вернул повреждённый серверный JAR: {error}"
        ))
    })?;
    if archive.is_empty() {
        return err("Провайдер вернул серверный JAR без содержимого");
    }
    Ok(())
}

fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'+'))
}

fn validate_version(value: &str) -> Res<()> {
    if !valid_version(value) {
        return err(format!("Недопустимый идентификатор версии: {value}"));
    }
    Ok(())
}

fn loader_key(kind: &str) -> &'static str {
    match kind {
        "paper" => "Paper",
        "purpur" => "Purpur",
        "fabric" => "Fabric",
        "quilt" => "Quilt",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        _ => "Vanilla",
    }
}

async fn vanilla_jar(state: &AppState, mc: &str) -> Res<String> {
    let manifest = get_json(
        state,
        "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
    )
    .await?;
    let url = manifest["versions"]
        .as_array()
        .and_then(|a| a.iter().find(|v| v["id"].as_str() == Some(mc)))
        .and_then(|v| v["url"].as_str())
        .ok_or_else(|| crate::error::AppError::Msg(format!("Версия {mc} не найдена")))?;
    let vj = get_json(state, url).await?;
    vj["downloads"]["server"]["url"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| crate::error::AppError::Msg("У этой версии нет серверного jar".into()))
}

const PAPER_AGENT: &str = concat!(
    "ArbuzLauncher/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/arbuzlauncher/arbuz-launcher)"
);

fn paper_stable_download(builds: &Value) -> Option<(i64, &str)> {
    builds
        .as_array()?
        .iter()
        .filter(|build| build["channel"].as_str() == Some("STABLE"))
        .filter_map(|build| {
            Some((
                build["id"].as_i64()?,
                build["downloads"]["server:default"]["url"].as_str()?,
            ))
        })
        .max_by_key(|(id, _)| *id)
}

async fn paper_jar(state: &AppState, mc: &str) -> Res<(String, String)> {
    let url = format!("https://fill.papermc.io/v3/projects/paper/versions/{mc}/builds");
    let builds = state
        .http
        .get(url)
        .header(reqwest::header::USER_AGENT, PAPER_AGENT)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let (build, url) = paper_stable_download(&builds).ok_or_else(|| {
        crate::error::AppError::Msg(format!("Для Paper {mc} нет стабильной сборки"))
    })?;
    Ok((build.to_string(), url.to_owned()))
}

fn fabric_installer_version(list: &Value) -> Option<&str> {
    list.as_array()?
        .iter()
        .filter(|v| v["stable"].as_bool() == Some(true))
        .filter_map(|v| v["version"].as_str())
        .find(|version| valid_version(version))
}

fn fabric_server_url(mc: &str, loader: &str, installer: &str) -> String {
    format!("https://meta.fabricmc.net/v2/versions/loader/{mc}/{loader}/{installer}/server/jar")
}

async fn purpur_jar(mc: &str) -> String {
    format!("https://api.purpurmc.org/v2/purpur/{mc}/latest/download")
}

async fn fabric_loader(state: &AppState, mc: &str, want: Option<&str>) -> Res<String> {
    if let Some(v) = want.filter(|s| !s.trim().is_empty()) {
        return Ok(v.trim().to_string());
    }
    let list = get_json(
        state,
        &format!("https://meta.fabricmc.net/v2/versions/loader/{mc}"),
    )
    .await?;
    list.as_array()
        .and_then(|a| a.first())
        .and_then(|v| v["loader"]["version"].as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| crate::error::AppError::Msg(format!("Fabric не поддерживает {mc}")))
}

fn quilt_loader_version(list: &Value) -> Option<&str> {
    let versions = list
        .as_array()?
        .iter()
        .filter_map(|v| v["loader"]["version"].as_str())
        .filter(|v| valid_version(v));
    // Quilt Meta does not guarantee that the first entry is the latest loader.
    versions
        .clone()
        .filter_map(|version| {
            let parts = version
                .split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            (parts.len() == 3).then_some((parts, version))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, version)| version)
        .or_else(|| versions.into_iter().next())
}

async fn quilt_loader(state: &AppState, mc: &str, want: Option<&str>) -> Res<String> {
    if let Some(v) = want.filter(|s| !s.trim().is_empty()) {
        return Ok(v.trim().to_string());
    }
    let list = get_json(
        state,
        &format!("https://meta.quiltmc.org/v3/versions/loader/{mc}"),
    )
    .await?;
    quilt_loader_version(&list)
        .map(|s| s.to_string())
        .ok_or_else(|| crate::error::AppError::Msg(format!("Quilt не поддерживает {mc}")))
}

fn forge_build_number<'a>(mc: &str, value: &'a str) -> &'a str {
    let prefix = format!("{mc}-");
    value.strip_prefix(&prefix).unwrap_or(value)
}

async fn forge_version(state: &AppState, mc: &str, want: Option<&str>) -> Res<String> {
    if let Some(v) = want.filter(|s| !s.trim().is_empty()) {
        return Ok(forge_build_number(mc, v.trim()).to_owned());
    }
    let promos = get_json(
        state,
        "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json",
    )
    .await?;
    let p = promos["promos"]
        .as_object()
        .ok_or_else(|| crate::error::AppError::Msg("Не удалось получить версии Forge".into()))?;
    p.get(&format!("{mc}-recommended"))
        .or_else(|| p.get(&format!("{mc}-latest")))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| crate::error::AppError::Msg(format!("Forge не поддерживает {mc}")))
}

async fn neoforge_version(state: &AppState, mc: &str, want: Option<&str>) -> Res<String> {
    if let Some(v) = want.filter(|s| !s.trim().is_empty()) {
        return Ok(v.trim().to_string());
    }
    let xml = state
        .http
        .get("https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    // 1.21.1 → 21.1.x; 1.20.4 → 20.4.x.
    let prefix = mc
        .strip_prefix("1.")
        .map(|s| format!("{s}."))
        .unwrap_or_else(|| format!("{mc}."));
    let mut best: Option<String> = None;
    for part in xml.split("<version>").skip(1) {
        let Some(v) = part.split("</version>").next() else {
            continue;
        };
        if v.starts_with(&prefix) {
            best = Some(v.trim().to_string());
        }
    }
    best.ok_or_else(|| crate::error::AppError::Msg(format!("NeoForge не поддерживает {mc}")))
}

#[derive(Clone, Copy)]
enum ServerStart {
    Direct,
    ForgeInstaller,
    QuiltInstaller,
}

fn write_scripts(
    dir: &Path,
    ram_mb: u32,
    jar: &str,
    start: ServerStart,
    mc: &str,
    lv: &str,
) -> Res<()> {
    let ram = ram_mb.clamp(1024, 65536);
    let (extra, bat, sh) = match start {
        ServerStart::ForgeInstaller => {
            std::fs::write(dir.join("install.bat"), format!("@echo off\r\ncd /d \"%~dp0\"\r\njava -jar \"{jar}\" --installServer\r\nexit /b %errorlevel%\r\n"))?;
            std::fs::write(dir.join("install.sh"), format!("#!/bin/sh\nset -eu\ncd -- \"$(dirname -- \"$0\")\"\nexec java -jar '{jar}' --installServer\n"))?;
            std::fs::write(dir.join("user_jvm_args.txt"), format!("-Xmx{ram}M\n"))?;
            ("Сначала выполните install.bat / sh install.sh. Память задаётся в user_jvm_args.txt.\n",
            "@echo off\r\ncd /d \"%~dp0\"\r\nif not exist run.bat (echo Run install.bat first. & exit /b 1)\r\ncall run.bat nogui\r\nexit /b %errorlevel%\r\n".to_string(),
            "#!/bin/sh\nset -eu\ncd -- \"$(dirname -- \"$0\")\"\n[ -f run.sh ] || { echo 'Run sh install.sh first.' >&2; exit 1; }\nexec sh ./run.sh nogui\n".to_string())
        }
        ServerStart::QuiltInstaller => {
            std::fs::write(dir.join("install.bat"), format!("@echo off\r\ncd /d \"%~dp0\"\r\njava -jar \"{jar}\" install server {mc} {lv} --download-server\r\nif errorlevel 1 exit /b %errorlevel%\r\nif not exist server\\quilt-server-launch.jar (echo Quilt installation did not produce the launcher. & exit /b 1)\r\nif not exist server\\server.jar (echo Quilt installation did not download the Minecraft server. & exit /b 1)\r\nexit /b 0\r\n"))?;
            std::fs::write(dir.join("install.sh"), format!("#!/bin/sh\nset -eu\ncd -- \"$(dirname -- \"$0\")\"\njava -jar '{jar}' install server {mc} {lv} --download-server\n[ -s server/quilt-server-launch.jar ] && [ -s server/server.jar ] || {{ echo 'Quilt installation is incomplete.' >&2; exit 1; }}\n"))?;
            ("Сначала выполните install.bat / sh install.sh.\n",
            format!("@echo off\r\ncd /d \"%~dp0\"\r\nif not exist server\\quilt-server-launch.jar (echo Run install.bat first. & exit /b 1)\r\ncd server\r\njava -Xmx{ram}M -jar quilt-server-launch.jar nogui\r\nexit /b %errorlevel%\r\n"),
            format!("#!/bin/sh\nset -eu\ncd -- \"$(dirname -- \"$0\")\"\n[ -f server/quilt-server-launch.jar ] || {{ echo 'Run sh install.sh first.' >&2; exit 1; }}\ncd server\nexec java -Xmx{ram}M -jar quilt-server-launch.jar nogui\n"))
        }
        ServerStart::Direct => (
            "",
            format!("@echo off\r\ncd /d \"%~dp0\"\r\njava -Xmx{ram}M -jar \"{jar}\" nogui\r\nexit /b %errorlevel%\r\n"),
            format!("#!/bin/sh\nset -eu\ncd -- \"$(dirname -- \"$0\")\"\nexec java -Xmx{ram}M -jar '{jar}' nogui\n"),
        ),
    };
    std::fs::write(dir.join("start.bat"), bat)?;
    std::fs::write(dir.join("start.sh"), sh)?;
    std::fs::write(dir.join("README.txt"), format!(
        "Серверный пак Arbuz Launcher\nВерсия игры: {mc}\nВерсия ядра/загрузчика: {lv}\n\n{extra}Windows: start.bat\nLinux/macOS: sh start.sh\n\nПеред первым запуском прочитайте EULA. Если согласны, измените {} на eula=true.\nПамять: {ram} МБ.\n",
        if matches!(start, ServerStart::QuiltInstaller) { "server/eula.txt" } else { "eula.txt" }
    ))?;
    let game_dir = server_content_dir(dir, start);
    std::fs::create_dir_all(&game_dir)?;
    std::fs::write(game_dir.join("eula.txt"), "eula=false\n")?;
    Ok(())
}

fn server_content_dir(root: &Path, start: ServerStart) -> PathBuf {
    if matches!(start, ServerStart::QuiltInstaller) {
        root.join("server")
    } else {
        root.to_owned()
    }
}

fn copy_dir(src: &Path, dst: &Path) -> Res<()> {
    std::fs::create_dir_all(dst)?;
    for item in std::fs::read_dir(src)? {
        let item = item?;
        let kind = item.file_type()?;
        let p = item.path();
        if p.extension().and_then(|x| x.to_str()) == Some("disabled") {
            continue;
        }
        let target = dst.join(item.file_name());
        if kind.is_file() {
            std::fs::copy(&p, &target).map_err(|e| {
                crate::error::AppError::Msg(format!("Не удалось скопировать {}: {e}", p.display()))
            })?;
        } else if kind.is_dir() {
            copy_dir(&p, &target)?;
        } else {
            return err(format!(
                "Нельзя включить ссылку или специальный файл в серверный пак: {}",
                p.display()
            ));
        }
    }
    Ok(())
}

struct WorkDirectory(PathBuf);

impl Drop for WorkDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct PendingArchive(PathBuf);

impl Drop for PendingArchive {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn zip_dir(root: &Path, dest: &Path) -> Res<(u32, u64)> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let temp_path = parent.join(format!(
        ".arbuz-serverpack-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    let tmp = PendingArchive(temp_path);
    let mut zw = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    let mut count = 0u32;
    let mut bytes = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for item in std::fs::read_dir(&dir)? {
            let item = item?;
            let p = item.path();
            let kind = item.file_type()?;
            if kind.is_dir() {
                stack.push(p);
                continue;
            }
            if !kind.is_file() {
                return err(format!("Необычный тип файла: {}", p.display()));
            }
            let rel = p
                .strip_prefix(root)
                .map_err(|e| crate::error::AppError::Msg(e.to_string()))?;
            let name = rel.to_str().ok_or_else(|| {
                crate::error::AppError::Msg(format!("Имя файла не UTF-8: {}", p.display()))
            })?;
            let name = name.replace(std::path::MAIN_SEPARATOR, "/");
            zw.start_file(name, opts)?;
            bytes += std::io::copy(&mut std::fs::File::open(&p)?, &mut zw)?;
            count += 1;
        }
    }
    zw.finish()?.sync_all()?;
    std::fs::rename(&tmp.0, dest)?;
    Ok((count, bytes))
}

/// Собирает серверный пак в `dest` (zip). Если задан профиль — копирует его
/// моды и конфиги.
pub async fn build(
    state: &AppState,
    instance_id: Option<&str>,
    kind: &str,
    mc_version: &str,
    loader_version: Option<&str>,
    dest: &str,
    ram_mb: u32,
) -> Res<ServerPackResult> {
    let kind = kind.trim().to_ascii_lowercase();
    let mc = mc_version.trim();
    validate_version(mc)?;
    if let Some(loader) = loader_version.map(str::trim).filter(|v| !v.is_empty()) {
        validate_version(loader)?;
    }
    let instance_id = instance_id.filter(|s| !s.is_empty());
    if let Some(id) = instance_id {
        paths::validate_instance_id(id)?;
    }
    let dest = PathBuf::from(dest.trim());
    if dest.as_os_str().is_empty() {
        return err("Не указан файл серверного пака");
    }
    if !dest
        .extension()
        .and_then(|x| x.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        return err("Серверный пак сохраняется в .zip");
    }

    let work = WorkDirectory(
        paths::root()
            .join("cache")
            .join(format!("serverpack-{}", uuid::Uuid::new_v4().simple())),
    );
    tokio::fs::create_dir_all(&work.0).await?;

    let (jar_name, start, resolved_loader, url) = match kind.as_str() {
        "paper" => {
            let (build, url) = paper_jar(state, mc).await?;
            ("server.jar".to_owned(), ServerStart::Direct, build, url)
        }
        "purpur" => (
            "server.jar".to_owned(),
            ServerStart::Direct,
            "latest".to_owned(),
            purpur_jar(mc).await,
        ),
        "fabric" => {
            let lv = fabric_loader(state, mc, loader_version).await?;
            validate_version(&lv)?;
            let list = get_json(state, "https://meta.fabricmc.net/v2/versions/installer").await?;
            let iv = fabric_installer_version(&list).ok_or_else(|| {
                crate::error::AppError::Msg("Не удалось выбрать стабильный Fabric Installer".into())
            })?;
            let url = fabric_server_url(mc, &lv, iv);
            ("server.jar".to_owned(), ServerStart::Direct, lv, url)
        }
        "quilt" => {
            let lv = quilt_loader(state, mc, loader_version).await?;
            validate_version(&lv)?;
            let installers =
                get_json(state, "https://meta.quiltmc.org/v3/versions/installer").await?;
            let installer = installers
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v["version"].as_str())
                .ok_or_else(|| {
                    crate::error::AppError::Msg("Не удалось выбрать Quilt Installer".into())
                })?;
            validate_version(installer)?;
            let jar = format!("quilt-installer-{installer}.jar");
            let url = format!("https://maven.quiltmc.org/repository/release/org/quiltmc/quilt-installer/{installer}/{jar}");
            (jar, ServerStart::QuiltInstaller, lv, url)
        }
        "forge" => {
            let lv = forge_version(state, mc, loader_version).await?;
            validate_version(&lv)?;
            let full = format!("{mc}-{lv}");
            let jar = format!("forge-{full}-installer.jar");
            let url =
                format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{full}/{jar}");
            (jar, ServerStart::ForgeInstaller, lv, url)
        }
        "neoforge" => {
            let lv = neoforge_version(state, mc, loader_version).await?;
            validate_version(&lv)?;
            let jar = format!("neoforge-{lv}-installer.jar");
            let url =
                format!("https://maven.neoforged.net/releases/net/neoforged/neoforge/{lv}/{jar}");
            (jar, ServerStart::ForgeInstaller, lv, url)
        }
        "vanilla" => (
            "server.jar".to_owned(),
            ServerStart::Direct,
            mc.to_owned(),
            vanilla_jar(state, mc).await?,
        ),
        _ => return err(format!("Неизвестный тип сервера: {kind}")),
    };

    let mut response = state.http.get(&url);
    if kind == "paper" {
        response = response.header(reqwest::header::USER_AGENT, PAPER_AGENT);
    }
    download(response, &work.0.join(&jar_name)).await?;
    let zip_dest = dest.clone();
    let script_mc = mc.to_owned();
    let profile = instance_id.map(str::to_owned);
    let (files, bytes) = tokio::task::spawn_blocking(move || {
        validate_downloaded_jar(&work.0.join(&jar_name))?;
        write_scripts(
            &work.0,
            ram_mb,
            &jar_name,
            start,
            &script_mc,
            &resolved_loader,
        )?;
        if let Some(id) = profile {
            let content = server_content_dir(&work.0, start);
            let game = paths::instance_minecraft_dir(&id);
            for name in ["mods", "config", "defaultconfigs"] {
                let src = game.join(name);
                match std::fs::symlink_metadata(&src) {
                    Ok(meta) if meta.is_dir() => copy_dir(&src, &content.join(name))?,
                    Ok(_) => {
                        return err(format!(
                            "Не удалось включить каталог в сборку: {}",
                            src.display()
                        ))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let props = game.join("server.properties");
            match std::fs::symlink_metadata(&props) {
                Ok(meta) if meta.is_file() => {
                    std::fs::copy(props, content.join("server.properties"))?;
                }
                Ok(_) => return err("server.properties должен быть обычным файлом"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        zip_dir(&work.0, &zip_dest)
    })
    .await
    .map_err(|e| crate::error::AppError::Msg(e.to_string()))??;

    Ok(ServerPackResult {
        path: dest.to_string_lossy().to_string(),
        files,
        bytes,
        loader: loader_key(&kind).to_string(),
        mc_version: mc.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_only_stable_downloads_and_builds_complete_coordinates() {
        let builds = json!([
            {"id": 100, "channel": "STABLE", "downloads": {"server:default": {"url": "old"}}},
            {"id": 140, "channel": "ALPHA", "downloads": {"server:default": {"url": "unstable"}}},
            {"id": 130, "channel": "STABLE", "downloads": {"server:default": {"url": "wanted"}}},
        ]);
        assert_eq!(paper_stable_download(&builds), Some((130, "wanted")));
        let installers =
            json!([{"version":"2.0.0","stable":false},{"version":"1.1.2","stable":true}]);
        let version = fabric_installer_version(&installers).unwrap();
        assert_eq!(
            fabric_server_url("1.21.1", "0.16.14", version),
            "https://meta.fabricmc.net/v2/versions/loader/1.21.1/0.16.14/1.1.2/server/jar"
        );
        let quilt = json!([
            {"loader":{"version":"0.20.0-beta.9"}},
            {"loader":{"version":"0.9.9"}},
            {"loader":{"version":"0.12.0"}},
            {"loader":{"version":"0.21.0-beta.1"}},
            {"loader":{"version":"0.11.3"}},
        ]);
        assert_eq!(quilt_loader_version(&quilt), Some("0.12.0"));
        assert_eq!(forge_build_number("1.20.1", "1.20.1-47.2.0"), "47.2.0");
        assert_eq!(forge_build_number("1.20.1", "47.2.0"), "47.2.0");
    }

    #[test]
    fn quilt_layout_uses_server_subdirectory() {
        let dir = WorkDirectory(
            std::env::temp_dir().join(format!("arbuz-quilt-test-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        write_scripts(
            &dir.0,
            2048,
            "quilt-installer.jar",
            ServerStart::QuiltInstaller,
            "1.21.1",
            "0.20.0-beta.9",
        )
        .unwrap();
        assert!(dir.0.join("server/eula.txt").is_file());
        assert!(std::fs::read_to_string(dir.0.join("install.sh"))
            .unwrap()
            .contains("install server 1.21.1 0.20.0-beta.9 --download-server"));
        assert!(std::fs::read_to_string(dir.0.join("start.bat"))
            .unwrap()
            .contains("server\\quilt-server-launch.jar"));
    }

    #[test]
    fn rejects_non_jar_before_export() {
        let dir = WorkDirectory(
            std::env::temp_dir().join(format!("arbuz-non-jar-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let jar = dir.0.join("server.jar");
        std::fs::write(&jar, "temporary CDN error page").unwrap();
        assert!(validate_downloaded_jar(&jar).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn archive_failure_does_not_replace_previous_export() {
        let dir = WorkDirectory(
            std::env::temp_dir().join(format!("arbuz-zip-test-{}", uuid::Uuid::new_v4())),
        );
        let source = dir.0.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let dest = dir.0.join("old.zip");
        std::fs::write(&dest, b"existing").unwrap();
        std::os::unix::fs::symlink(source.join("missing"), source.join("broken")).unwrap();
        assert!(zip_dir(&source, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}
