//! NeoForge — ТЗ §7.6.

use crate::error::*;
use crate::java::RuntimePlan;
use crate::loaders::{install_with_installer, LoaderVersion};
use crate::models::Instance;
use crate::state::AppState;
use tauri::AppHandle;

const MAVEN: &str = "https://maven.neoforged.net";

#[derive(serde::Deserialize)]
struct Versions {
    versions: Vec<String>,
}

/// Версии NeoForge для указанной версии Minecraft (от новых к старым).
pub async fn versions(http: &reqwest::Client, mc: &str) -> Res<Vec<LoaderVersion>> {
    let list: Versions = http
        .get(format!(
            "{MAVEN}/api/maven/versions/releases/net/neoforged/{}", artifact(mc)
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    Ok(compatible(list.versions, mc))
}

fn compatible(versions: Vec<String>, mc: &str) -> Vec<LoaderVersion> {
    let mut out: Vec<String> = versions
        .into_iter()
        .filter(|v| mc_of(v).as_deref() == Some(mc))
        .collect();

    out.sort_by_key(|v| (stable(v, mc), numeric_key(v)));
    out.reverse();

    out.into_iter()
        .map(|version| LoaderVersion {
            stable: stable(&version, mc),
            version,
        })
        .collect()
}

fn artifact(mc: &str) -> &'static str { if mc == "1.20.1" { "forge" } else { "neoforge" } }
fn stable(v: &str, mc: &str) -> bool {
    !v.strip_prefix(&format!("{mc}-")).unwrap_or(v).contains('-')
}

/// Все части версии — числа. Суффиксы (`21.1.31-beta`) дают `None`.
fn parts(v: &str) -> Option<Vec<u64>> {
    v.split('.').map(|x| x.parse::<u64>().ok()).collect()
}

/// Ключ сортировки — все числа версии по порядку.
fn numeric_key(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit())
        .filter(|x| !x.is_empty())
        .filter_map(|x| x.parse().ok())
        .collect()
}

/// Minecraft, которому соответствует версия NeoForge.
/// Старая нумерация: `A.B.C` → `1.A.B` (при `B = 0` → `1.A`).
/// Годовая: `A.B.C.build` → `A.B.C` (при `C = 0` → `A.B`).
fn mc_of(neo: &str) -> Option<String> {
    if let Some(loader) = neo.strip_prefix("1.20.1-") {
        return (parts(loader).is_some() && loader.starts_with("47.")).then(|| "1.20.1".into());
    }
    let core = neo.split_once('-').map_or(neo, |(core, _)| core);
    let p = parts(core)?;
    match p.len() {
        3 => Some(if p[1] == 0 {
            format!("1.{}", p[0])
        } else {
            format!("1.{}.{}", p[0], p[1])
        }),
        4 => Some(if p[2] == 0 {
            format!("{}.{}", p[0], p[1])
        } else {
            format!("{}.{}.{}", p[0], p[1], p[2])
        }),
        _ => None,
    }
}

/// Установка NeoForge тем же installer'ом, что и Forge.
pub async fn install(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    inst: &Instance,
    version: &str,
    runtime: RuntimePlan<'_>,
    lo: f32,
    hi: f32,
    kill: &mut tokio::sync::oneshot::Receiver<()>,
) -> Res<Option<String>> {
    let mc = inst.mc_version.as_str();
    let version = if mc == "1.20.1" && !version.starts_with("1.20.1-") {
        format!("1.20.1-{version}")
    } else { version.to_owned() };
    if mc_of(&version).as_deref() != Some(mc) {
        return err("Версия NeoForge не соответствует выбранной версии Minecraft");
    }
    let artifact = artifact(mc);
    install_with_installer(
        app,
        state,
        id,
        inst,
        format!(
            "{MAVEN}/releases/net/neoforged/{artifact}/{version}/{artifact}-{version}-installer.jar"
        ),
        format!("neoforge-{version}-installer.jar"),
        version.to_string(),
        "NeoForge",
        runtime,
        lo,
        hi,
        kill,
    )
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn neoforge_fork_uses_its_legacy_maven_coordinates_and_sorts_stable() {
        let releases = super::compatible(vec!["1.20.1-47.1.5".into(), "1.20.1-47.1.106".into(), "20.4.237".into()], "1.20.1");
        assert_eq!(super::artifact("1.20.1"), "forge");
        assert_eq!(releases.len(), 2);
        assert!(releases[0].stable);
        assert_eq!(releases[0].version, "1.20.1-47.1.106");
        assert_eq!(super::artifact("1.20.4"), "neoforge");
    }

    #[test]
    fn retains_compatibility_and_stability_for_new_and_legacy_betas() {
        let all = [
            "26.4.1.0-beta",
            "26.4.1.4-beta",
            "20.5.12-beta",
            "21.1.7",
            "21.1.22-beta",
        ]
        .map(String::from)
        .to_vec();
        let out = super::compatible(all.clone(), "26.4.1");
        assert_eq!(out[0].version, "26.4.1.4-beta");
        assert!(!out[0].stable);
        assert_eq!(super::compatible(all.clone(), "1.20.5").len(), 1);
        assert!(super::compatible(all, "1.21.1")[0].stable);
    }
}
