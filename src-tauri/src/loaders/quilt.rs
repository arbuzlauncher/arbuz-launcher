//! Quilt — ТЗ §7.6.

use crate::error::*;
use crate::loaders::LoaderVersion;

const META: &str = "https://meta.quiltmc.org/v3/versions/loader";

#[derive(serde::Deserialize)]
struct Entry {
    loader: Info,
}

#[derive(serde::Deserialize)]
struct Info {
    version: String,
}

/// Версии загрузчика Quilt для указанной версии Minecraft (от новых к старым).
/// Стабильность и очередность определяем по SemVer, не по порядку ответа.
pub async fn versions(http: &reqwest::Client, mc: &str) -> Res<Vec<LoaderVersion>> {
    let list: Vec<Entry> = http
        .get(format!("{META}/{mc}"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    Ok(order(list.into_iter().map(|e| e.loader.version)))
}

fn order(versions: impl IntoIterator<Item = String>) -> Vec<LoaderVersion> {
    let mut list: Vec<_> = versions
        .into_iter()
        .map(|version| {
            let parsed = semver::Version::parse(&version).ok();
            let stable = parsed.as_ref().is_some_and(|v| v.pre.is_empty());
            (stable, parsed, version)
        })
        .collect();
    list.sort_by(|a, b| b.cmp(a));
    list.into_iter()
        .map(|(stable, _, version)| LoaderVersion { version, stable })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn auto_prefers_newest_stable_over_provider_order_and_beta() {
        let out =
            super::order(["0.20.0-beta.9", "0.9.9", "0.31.0-beta.1", "0.30.2"].map(String::from));
        assert_eq!(out[0].version, "0.30.2");
        assert!(out[0].stable);
        assert!(!out[2].stable);
    }
}

/// Скачивает `profile/json` и сохраняет его в `shared/versions/<id>/<id>.json`.
pub async fn install(http: &reqwest::Client, mc: &str, loader: &str) -> Res<String> {
    let text = http
        .get(format!("{META}/{mc}/{loader}/profile/json"))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    crate::loaders::save_profile(&text).await
}
