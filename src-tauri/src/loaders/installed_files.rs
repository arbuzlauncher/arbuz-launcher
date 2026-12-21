//! Forge-family processor results can be absent from the game version JSON.
//! Keep a receipt for client runtime outputs, never for a whole installer workspace.
use crate::error::{err, AppError, Res};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

// v1 receipts could be created without a patched client on recent NeoForge. Recheck
// those installations against the installer metadata before using them offline.
const RECEIPT: &str = ".arbuz-client-outputs-v3.json";
const STAGE_RECEIPT: &str = ".arbuz-neo-output-v2.json";
const OLD_RECEIPT: &str = ".arbuz-neo-output-v1.json";
#[derive(Serialize, Deserialize)]
struct InstalledJar {
    path: String,
    size: u64,
    modified: Option<u128>,
    sha256: String,
}

fn modification(m: &std::fs::Metadata) -> Option<u128> {
    m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|t| t.as_nanos())
}
fn digest(p: &Path) -> std::io::Result<String> {
    let mut sha = Sha256::new();
    let mut f = std::fs::File::open(p)?;
    std::io::copy(&mut f, &mut sha)?;
    Ok(hex::encode(sha.finalize()))
}

// A pre-receipt installation has no stage inventory. Validate the runtime outputs,
// not ephemeral mapping inputs or server-only products.
fn required_outputs(installer: &Path) -> Option<Vec<PathBuf>> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(installer).ok()?).ok()?;
    let profile = z.by_name("install_profile.json").ok()?;
    if profile.size() > 5 * 1024 * 1024 { return None; }
    let meta: serde_json::Value = serde_json::from_reader(profile.take(5 * 1024 * 1024)).ok()?;
    let forge = meta["profile"].as_str().is_some_and(|p| p.eq_ignore_ascii_case("forge"));
    if meta["spec"] != 1 && !(forge && meta["spec"] == 0) { return None; }
    let client_procs: Vec<_> = meta["processors"].as_array()?.iter()
        .filter(|p| p.get("sides").is_none_or(|s| s.as_array().is_some_and(|s| s.iter().any(|side| side == "client"))))
        .filter_map(|p| p["args"].as_array()).collect();
    let has = |opts: &[(&str, &str)]| client_procs.iter().any(|args|
        opts.iter().all(|(flag, val)| args.windows(2).any(|pair| pair[0] == *flag && pair[1] == *val)));
    let keys: &[&str] = match (meta["data"].get("MC_EXTRA"), meta["data"].get("MC_SRG")) {
        (Some(_), Some(_)) if has(&[("--extra","{MC_EXTRA}")]) &&
            (has(&[("--output","{MC_SRG}")]) || (forge && has(&[("--out-jar","{MC_SRG}")]) ))
            && has(&[("--output","{PATCHED}")]) => &["PATCHED", "MC_EXTRA", "MC_SRG"],
        (None, None) if has(&[("--task","PROCESS_MINECRAFT_JAR"),("--output","{PATCHED}")])
            || (forge && has(&[("--output","{PATCHED}"),("--apply","{BINPATCH}")])) => &["PATCHED"],
        _ => return None,
    };
    let mut files = Vec::new();
    for &key in keys {
        let coords = meta["data"][key]["client"].as_str()?.strip_prefix('[')?.strip_suffix(']')?;
        let rel = crate::mojang::rules::maven_path(coords)?;
        if !rel.ends_with(".jar") { return None; }
        files.push(crate::content::safe_rel(&rel)?);
    }
    for lib in meta["libraries"].as_array()? {
        let Some(name) = lib["name"].as_str() else { continue };
        if (name.starts_with("net.neoforged:neoforge:") || name.starts_with("net.neoforged:forge:") || name.starts_with("net.minecraftforge:forge:"))
            && name.trim_end_matches("@jar").ends_with(":universal")
        {
            let path = lib["downloads"]["artifact"]["path"].as_str().map(str::to_owned)
                .or_else(|| crate::mojang::rules::maven_path(name))?;
            files.push(crate::content::safe_rel(&path)?);
        }
    }
    Some(files)
}

fn readable_jar(path: &Path) -> bool {
    std::fs::File::open(path).ok().and_then(|f| zip::ZipArchive::new(f).ok())
        .is_some_and(|z| !z.is_empty())
}

pub(super) fn write_receipt(profile: &Path, libraries: &Path, installer: &Path) -> Res<()> {
    let outputs = required_outputs(installer).ok_or_else(||
        AppError::Msg("Не удалось проверить схему клиентских библиотек установщика Forge/NeoForge".into()))?;
    let mut files = Vec::new();
    for rel in outputs {
        let path = libraries.join(&rel);
        if !readable_jar(&path) {
            return err(format!("Установщик не создал обязательную клиентскую библиотеку: {}", rel.display()));
        }
        let rel = rel.to_str().ok_or_else(|| AppError::Msg("Некорректное имя библиотеки".into()))?.replace('\\', "/");
        let m = path.metadata()?;
        files.push(InstalledJar { path: rel, size: m.len(), modified: modification(&m), sha256: digest(&path)? });
    }
    files.sort_by(|a,b| a.path.cmp(&b.path));
    std::fs::write(profile.join(RECEIPT), serde_json::to_vec(&files)?)?;
    Ok(())
}

fn record_ok(libraries: &Path, file: &InstalledJar) -> bool {
    let Some(rel) = crate::content::safe_rel(&file.path) else { return false; };
    let path = libraries.join(rel);
    let Ok(m) = path.metadata() else { return false; };
    m.is_file() && m.len() > 0 && m.len() == file.size &&
        ((file.modified.is_some() && modification(&m) == file.modified) || digest(&path).is_ok_and(|sha| sha == file.sha256))
}

fn read_receipt(path: &Path) -> Res<Option<Vec<InstalledJar>>> {
    match std::fs::read(path) {
        Ok(b) => {
            let files: Vec<InstalledJar> = serde_json::from_slice(&b)?;
            if files.is_empty() { return err("Пустая квитанция библиотеки"); }
            Ok(Some(files))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

// V2 explicitly verified these runtime layouts before recording its entire
// staging directory. Recover that subset even if the cached installer was
// later cleaned up. Only accept complete canonical coordinate families; an
// unknown layout falls back to verifying the entire older receipt.
fn infer_v2_runtime(records: &[InstalledJar]) -> Option<Vec<&InstalledJar>> {
    let mut groups = Vec::new();
    let mut extra = Vec::new();
    for r in records {
        let Some((dir, filename)) = r.path.rsplit_once('/') else { continue };
        let Some((group_art, ver)) = dir.rsplit_once('/') else { continue };
        let art = group_art.rsplit('/').next()?;
        let key = format!("{art}-{ver}");
        match (group_art,filename.strip_prefix(&key)) {
            ("net/neoforged/minecraft-client-patched",Some(".jar")) => {
                let univ = format!("net/neoforged/neoforge/{ver}/neoforge-{ver}-universal.jar");
                groups.push((r,univ,false));
            }
            ("net/neoforged/neoforge" | "net/neoforged/forge" | "net/minecraftforge/forge",Some("-client.jar")) =>
                groups.push((r, format!("{dir}/{key}-universal.jar"),true)),
            ("net/minecraft/client",Some("-extra.jar")) =>
                extra.push((r,format!("{dir}/{key}-srg.jar"))),
            _ => {}
        }
    }
    let [(patched,universal,old_layout)] = groups.as_slice() else { return None };
    let find = |p:&str| records.iter().find(|r| r.path == p);
    let mut runtime = vec![*patched, find(universal)?];
    if *old_layout {
        let [(extra,srg)] = extra.as_slice() else { return None };
        runtime.extend([*extra,find(srg)?]);
    }
    Some(runtime)
}

pub(super) fn cache_ok(profile: &Path, libraries: &Path, installer: &Path) -> bool {
    let Ok(new) = read_receipt(&profile.join(RECEIPT)) else { return false; };
    if let Some(files) = new { return files.iter().all(|f| record_ok(libraries,f)); }

    let Ok(stage) = read_receipt(&profile.join(STAGE_RECEIPT)) else { return false; };
    if let Some(outputs) = required_outputs(installer) {
        let old = match stage {
            Some(records) => Some(records),
            None => match read_receipt(&profile.join(OLD_RECEIPT)) { Ok(v) => v, Err(_) => return false },
        };
        // V1 could omit actual outputs; check each required path regardless,
        // and preserve integrity checks for any previously recorded output.
        return outputs.iter().all(|rel| {
            let path = rel.to_string_lossy().replace('\\', "/");
            readable_jar(&libraries.join(rel)) && old.as_ref().and_then(|v| v.iter().find(|f| f.path == path))
                .is_none_or(|f| record_ok(libraries,f))
        });
    }
    if let Some(files) = stage {
        if let Some(runtime) = infer_v2_runtime(&files) {
            return runtime.into_iter().all(|r| record_ok(libraries,r));
        }
        return files.iter().all(|f| record_ok(libraries,f));
    }
    false // With no trusted metadata or receipt, don't publish a cache hit.
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn zip(path: &Path, name: &str, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        archive.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(bytes).unwrap();
        archive.finish().unwrap();
    }
    #[test]
    fn client_output_schemas_check_migration_and_fresh_receipts() {
        // Projections of official install_profile.json; fixture archives contain data only.
        for (src, count) in [
            (include_str!("fixtures/forge-36.2.34.json"), 4),
            (include_str!("fixtures/forge-47.2.0.json"), 4),
            (include_str!("fixtures/forge-52.0.8.json"), 2),
            (include_str!("fixtures/neoforge-21.1.268.json"), 4),
            (include_str!("fixtures/neoforge-21.11.48.json"), 2),
            (include_str!("fixtures/neoforge-26.2.0.95.json"), 2),
        ] {
            let temp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "neo-migrate").unwrap();
            let loc = temp.path();
            let jar = loc.join("installer.jar"); let libs = loc.join("libraries"); let v = loc.join("versions");
            std::fs::create_dir(&v).unwrap();
            zip(&jar, "install_profile.json", src.as_bytes());
            let outputs = required_outputs(&jar).unwrap();
            assert_eq!(outputs.len(), count);
            for f in &outputs { zip(&libs.join(f), "fixture.txt", b"installed"); }
            assert!(cache_ok(&v,&libs,&jar));
            write_receipt(&v,&libs,&jar).unwrap();
            assert!(cache_ok(&v,&libs,&loc.join("deleted-installer.jar")));
            // Previous v1 inventories may lack the patched client entirely.
            let records: Vec<InstalledJar> = serde_json::from_slice(&std::fs::read(v.join(RECEIPT)).unwrap()).unwrap();
            let patched = outputs[0].to_str().unwrap().replace('\\', "/");
            std::fs::write(v.join(OLD_RECEIPT),serde_json::to_vec(&records.iter().filter(|r| r.path!=patched).collect::<Vec<_>>()).unwrap()).unwrap();
            std::fs::remove_file(libs.join(&outputs[0])).unwrap();
            assert!(!cache_ok(&v,&libs,&jar));
            std::fs::remove_file(v.join(RECEIPT)).unwrap();
            assert!(!cache_ok(&v,&libs,&jar));
            assert!(write_receipt(&v,&libs,&jar).is_err());
            zip(&libs.join(&outputs[0]), "fixture.txt", b"installed");
            assert!(cache_ok(&v,&libs,&jar));
            std::fs::write(libs.join(&outputs[0]),b"truncated").unwrap();
            assert!(!cache_ok(&v,&libs,&jar));
        }
    }
    #[test]
    fn removal_of_installer_tools_never_invalidates_published_runtime() {
        // Both prior v2 layouts. Check offline migration even when both the
        // source installer and tool disappeared, but never accept lost output.
        for src in [include_str!("fixtures/neoforge-21.11.48.json"),include_str!("fixtures/neoforge-21.1.268.json")] {
            let tmp=tempfile::tempdir().unwrap();
            let (v,libs,jar)=(tmp.path().join("v"),tmp.path().join("lib"),tmp.path().join("installer.jar"));
            std::fs::create_dir(&v).unwrap(); zip(&jar,"install_profile.json",src.as_bytes());
            let outputs=required_outputs(&jar).unwrap();
            let tool=crate::mojang::rules::maven_path("net.neoforged.installertools:installertools:4.0.6:fatjar").unwrap();
            for rel in &outputs { zip(&libs.join(rel),"fixture",b"client"); }
            let tool_path=libs.join(&tool);zip(&tool_path,"fixture",b"tool");
            write_receipt(&v,&libs,&jar).unwrap();
            let mut records:Vec<InstalledJar>=serde_json::from_slice(&std::fs::read(v.join(RECEIPT)).unwrap()).unwrap();
            assert_eq!(records.len(),outputs.len());
            assert!(!records.iter().any(|r|r.path==tool));
            let m=tool_path.metadata().unwrap();
            records.push(InstalledJar{path:tool,size:m.len(),modified:modification(&m),sha256:digest(&tool_path).unwrap()});
            std::fs::write(v.join(STAGE_RECEIPT),serde_json::to_vec(&records).unwrap()).unwrap();
            std::fs::remove_file(tool_path).unwrap();
            assert!(cache_ok(&v,&libs,&jar));
            std::fs::remove_file(v.join(RECEIPT)).unwrap();
            assert!(cache_ok(&v,&libs,&jar));
            let missing=tmp.path().join("missing.jar");
            assert!(cache_ok(&v,&libs,&missing));
            for rel in outputs {
                let p=libs.join(rel);
                let bytes=std::fs::read(&p).unwrap();std::fs::remove_file(&p).unwrap();
                assert!(!cache_ok(&v,&libs,&jar));assert!(!cache_ok(&v,&libs,&missing));
                std::fs::write(p,bytes).unwrap();
            }
        }
    }

    #[test]
    fn forge_cache_gate_rejects_empty_libraries_and_fresh_stage_without_patched_client() {
        let tmp=tempfile::tempdir().unwrap();let libs=tmp.path().join("libs");let versions=tmp.path().join("versions");
        let id="1.20.1-forge-47.2.0";let v=versions.join(id);std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join(format!("{id}.json")),serde_json::to_vec(&serde_json::json!({
            "id":id,"inheritsFrom":"1.20.1","mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher",
            "libraries":[{"name":"cpw.mods:bootstraplauncher:1.1.2","downloads":{"artifact":{
                "url":"https://maven.minecraftforge.net/example.jar","size":42}}}]
        })).unwrap()).unwrap();
        let jar=tmp.path().join("installer.jar");
        zip(&jar,"install_profile.json",include_bytes!("fixtures/forge-47.2.0.json"));
        assert!(super::super::needs_processor_receipt(false,"1.20.1"));
        assert!(!super::super::needs_processor_receipt(false,"1.7.10"));
        assert!(!super::super::needs_processor_receipt(false,"1.12.2"));
        let find=||super::super::find_exact(&versions,&libs,"1.20.1","47.2.0","forge",Some(&jar),"x86_64").unwrap();
        assert!(find().is_none());
        let outputs=required_outputs(&jar).unwrap();
        for rel in outputs.iter().skip(1) { zip(&libs.join(rel),"fixture",b"client"); }
        assert!(find().is_none());assert!(write_receipt(&v,&libs,&jar).is_err());
        zip(&libs.join(&outputs[0]),"fixture",b"client");
        assert_eq!(find().as_deref(),Some(id));write_receipt(&v,&libs,&jar).unwrap();
        std::fs::remove_file(&jar).unwrap();assert_eq!(find().as_deref(),Some(id));
        std::fs::remove_file(libs.join(&outputs[0])).unwrap();assert!(find().is_none());
    }

    #[test]
    fn missing_metadata_unknown_and_server_only_layout_do_not_publish_receipts() {
        let temp = crate::paths::TempDir::new_in(&std::env::temp_dir(), "neo-schema").unwrap();
        let jar = temp.path().join("installer.jar");
        let v = temp.path().join("version"); std::fs::create_dir(&v).unwrap();
        let libs = temp.path().join("libs"); zip(&libs.join("unrelated.jar"), "data", b"ok");
        assert!(write_receipt(&v,&libs,&jar).is_err());
        let mut meta: serde_json::Value = serde_json::from_str(include_str!("fixtures/neoforge-26.2.0.95.json")).unwrap();
        meta["processors"][0]["sides"] = serde_json::json!(["server"]);
        zip(&jar,"install_profile.json", &serde_json::to_vec(&meta).unwrap());
        assert!(required_outputs(&jar).is_none());
        meta["processors"][0]["sides"] = serde_json::json!(["client"]);
        meta["spec"] = serde_json::json!(77);
        zip(&jar,"install_profile.json",&serde_json::to_vec(&meta).unwrap());
        assert!(write_receipt(&v,&libs,&jar).is_err());
        assert!(!v.join(RECEIPT).exists());
    }
}
