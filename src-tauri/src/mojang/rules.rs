// mojang/rules.rs
use serde::Deserialize; use std::collections::HashMap;
#[derive(Deserialize, Clone)] pub struct Rule { pub action: String, pub os: Option<RuleOs>, pub features: Option<HashMap<String, bool>> }
#[derive(Deserialize, Clone)] pub struct RuleOs { pub name: Option<String>, pub arch: Option<String>, pub version: Option<String> }
#[derive(Deserialize, Clone)] #[serde(untagged)] pub enum StrOrVec { One(String), Many(Vec<String>) }
#[derive(Deserialize, Clone)] #[serde(untagged)] pub enum Arg { Plain(String), Ruled { rules: Vec<Rule>, value: StrOrVec } }

#[cfg(target_os = "windows")] pub const OS_NAME: &str = "windows";
#[cfg(target_os = "macos")]   pub const OS_NAME: &str = "osx";
#[cfg(target_os = "linux")]   pub const OS_NAME: &str = "linux";

#[cfg(windows)]
fn host_os_version() -> Option<String> {
    let v = windows_version::OsVersion::current();
    Some(format!("{}.{}", v.major, v.minor))
}
#[cfg(target_os = "linux")]
fn host_os_version() -> Option<String> { sysinfo::System::kernel_version() }
#[cfg(target_os = "macos")]
fn host_os_version() -> Option<String> { sysinfo::System::os_version() }

#[cfg(test)]
fn allowed(rules: &[Rule], feats: &HashMap<&str, bool>) -> bool {
    allowed_for(rules, feats, std::env::consts::ARCH)
}
pub(crate) fn allowed_for(rules: &[Rule], feats: &HashMap<&str, bool>, arch: &str) -> bool {
    static VERSION: once_cell::sync::Lazy<Option<String>> = once_cell::sync::Lazy::new(host_os_version);
    allowed_on(rules, feats, OS_NAME, VERSION.as_deref(), arch)
}
pub(super) fn allowed_on(rules: &[Rule], feats: &HashMap<&str, bool>, os: &str, version: Option<&str>, arch: &str) -> bool {
    if rules.is_empty() { return true; }
    let mut ok = false;
    for r in rules {
        let os_ok = r.os.as_ref().map_or(true, |o|
            o.name.as_deref().map_or(true, |n| n == os)
            && o.arch.as_deref().map_or(true, |r| arch_matches(r, arch))
            && o.version.as_deref().map_or(true, |pattern| version.is_some_and(|v|
                regex::Regex::new(pattern).is_ok_and(|re| re.is_match(v)))));
        let f_ok = r.features.as_ref().map_or(true, |f|
            f.iter().all(|(k, v)| feats.get(k.as_str()).copied().unwrap_or(false) == *v));
        if os_ok && f_ok { ok = r.action == "allow"; }
    }
    ok
}

/// `os.arch` в правилах Mojang: `x86`, `x86_64`, `arm64`. Раньше проверялось
/// только `x86`, из-за чего `arm64`-правила считались подходящими для amd64.
fn arch_matches(a: &str, arch: &str) -> bool {
    match a {
        "x86" => arch == "x86",
        "x86_64" | "amd64" => arch == "x86_64",
        "arm64" | "aarch64" => arch == "aarch64",
        _ => false,
    }
}

/// В новых профилях Mojang все нативные classifier'ы (`natives-windows`,
/// `natives-windows-arm64`, ...) идут обычными библиотеками с одинаковым
/// `os.name`. Архитектуру надо проверять по имени classifier'а, иначе на
/// amd64 в classpath попадает arm64-натив и LWJGL падает с
/// `Platform/architecture mismatch`.
pub(crate) fn native_classifier_for(name: &str, arch: &str) -> bool {
    let name = name.split('@').next().unwrap_or(name);
    let p: Vec<&str> = name.split(':').collect();
    let Some(cls) = p.get(3) else { return true; };
    if !cls.starts_with("natives-") {
        return true;
    }
    let c = cls.to_ascii_lowercase();
    if c.contains("arm64") || c.contains("aarch64") {
        arch == "aarch64"
    } else if c.ends_with("-x86") || c.contains("-x86-") {
        arch == "x86"
    } else {
        // classifier без суффикса архитектуры — это x86_64
        arch == "x86_64"
    }
}
pub(super) fn flat_for(args: &[Arg], feats: &HashMap<&str, bool>, arch: &str) -> Vec<String> {
    let mut o = vec![];
    for a in args { match a {
        Arg::Plain(s) => o.push(s.clone()),
        Arg::Ruled { rules, value } => if allowed_for(rules, feats, arch) { match value {
            StrOrVec::One(s) => o.push(s.clone()),
            StrOrVec::Many(v) => o.extend(v.iter().cloned()) } } } }
    o
}
/// Select Intel Java for a verified Intel-only LWJGL native, unless a higher-
/// priority child supplies its own applicable native for the same module.
pub(super) fn game_arch_on<'a>(libs: &[super::versions::Library], os: &str, host: &'a str) -> &'a str {
    if os != "osx" || host != "aarch64" { return host; }
    // A coordinate or Minecraft version label alone isn't proof of an ABI.
    // Pin the manifest's exact native artifact, which the downloader verifies.
    let mut seen = std::collections::HashSet::new();
    let intel = libs.iter().any(|l| {
        let Some(key) = l.natives.as_ref().and_then(|n| n.get(os)) else { return false; };
        let classifiers = l.downloads.as_ref().and_then(|d| d.classifiers.as_ref());
        if classifiers.is_some_and(|c| !c.contains_key(key)) { return false; }
        let sha = classifiers.and_then(|c| c.get(key)).and_then(|a| a.sha1.as_deref());
        let intel = matches!((l.name.as_str(),sha),
            ("org.lwjgl:lwjgl:3.2.1",Some("5a4c271d150906858d475603dcb9479453c60555")) |
            ("org.lwjgl.lwjgl:lwjgl-platform:2.9.2-nightly-20140822",Some("79f5ce2fea02e77fe47a3c745219167a542121d7")));
        if !allowed_on(&l.rules, &HashMap::new(), os, None, host)
            && !(intel && allowed_on(&l.rules, &HashMap::new(), os, None, "x86_64")) { return false; }
        let mut coord = l.name.split(':');
        seen.insert((coord.next(), coord.next())) && intel
    });
    if intel { "x86_64" } else { host }
}
pub(super) fn game_arch(libs: &[super::versions::Library]) -> &'static str {
    game_arch_on(libs, OS_NAME, std::env::consts::ARCH)
}

pub fn subst(s: &str, vars: &HashMap<&str, String>) -> String {
    let mut r = s.to_string();
    for (k, v) in vars { r = r.replace(&format!("${{{k}}}"), v); }
    r
}
/// Путь артефакта в maven-репозитории. `None`, если имя не разбирается
/// (`group:artifact:version`) — раньше здесь была паника индексинга.
pub fn maven_path(name: &str) -> Option<String> {
    let (coordinate, ext) = name.split_once('@').unwrap_or((name, "jar"));
    let fields = coordinate.split(':').collect::<Vec<_>>();
    let [group, artifact, version, extra @ ..] = fields.as_slice() else { return None };
    // These are path components, not paths. Do not silently drop extra fields or
    // manufacture filenames for traversal, placeholders or malformed extensions.
    let atom = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.ends_with('.') &&
        s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'+'));
    if !group.split('.').all(atom) || !atom(artifact) || !atom(version) || !atom(ext) { return None; }
    let cls = match extra { [] => String::new(), [classifier] if atom(classifier) => format!("-{classifier}"), _ => return None };
    Some(format!("{}/{artifact}/{version}/{artifact}-{version}{cls}.{ext}", group.replace('.', "/")))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn native_classifier_ok(name: &str) -> bool { native_classifier_for(name, std::env::consts::ARCH) }
    #[test]
    fn mac_game_abi_follows_the_manifest_and_native_artifact() {
        for (src, abi) in [
            (include_str!("fixtures/mac-natives-1.16.5.json"), "x86_64"),
            (include_str!("fixtures/mac-natives-1.18.2.json"), "x86_64"),
            (include_str!("fixtures/mac-natives-1.21.1.json"), "aarch64"),
        ] {
            let mut version: crate::mojang::versions::VersionJson = serde_json::from_str(src).unwrap();
            assert_eq!(game_arch_on(&version.libraries, "osx", "aarch64"), abi);
            assert_eq!(game_arch_on(&version.libraries, "linux", "aarch64"), "aarch64");
            assert_eq!(game_arch_on(&version.libraries, "osx", "x86_64"), "x86_64");
            if abi == "x86_64" {
                version.libraries[0].downloads.as_mut().unwrap().classifiers.as_mut().unwrap()
                    .get_mut("natives-macos").unwrap().sha1 = None;
                assert_eq!(game_arch_on(&version.libraries,"osx","aarch64"), "aarch64");
            }
        }
        let r: Vec<Rule> = serde_json::from_value(serde_json::json!([{"action":"allow","os":{"name":"osx","arch":"x86_64"}}])).unwrap();
        assert!(allowed_on(&r,&HashMap::new(),"osx",Some("14.0"),"x86_64"));
        assert!(!allowed_on(&r,&HashMap::new(),"osx",Some("14.0"),"aarch64"));
        assert!(native_classifier_for("org.lwjgl:lwjgl:3.3.3:natives-macos@jar", "x86_64"));
        assert!(!native_classifier_for("org.lwjgl:lwjgl:3.3.3:natives-macos-arm64", "x86_64"));
    }

    #[test]
    fn maven_path_builds_coordinates() {
        assert_eq!(
            maven_path("org.ow2.asm:asm:9.6").as_deref(),
            Some("org/ow2/asm/asm/9.6/asm-9.6.jar")
        );
        assert_eq!(
            maven_path("net.fabricmc:sponge-mixin:0.15.4+mixin.0.8.7").as_deref(),
            Some("net/fabricmc/sponge-mixin/0.15.4+mixin.0.8.7/sponge-mixin-0.15.4+mixin.0.8.7.jar")
        );
    }

    #[test]
    fn maven_path_rejects_malformed_name() {
        // Раньше здесь была паника индексинга p[2].
        assert!(maven_path("just-a-name").is_none());
        assert!(maven_path("g:a").is_none());
        assert!(maven_path("").is_none());
        for name in ["g:a:v::extra", "g:a:v:c:extra", "g:a:v:c@", "g:a:v@jar:c",
            "g:a:v:c@tar@xz", "g:a:../v", "g:a:v:../x", ".g:a:v", "g::v", "g:a:v:"] {
            assert!(maven_path(name).is_none(), "{name}");
        }
    }

    #[test]
    fn classifier_and_extension_are_independent() {
        for (c, expected) in [
            ("org.lwjgl:lwjgl:3.3.3:natives-linux@jar", "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar"),
            ("g:a:v:c@tar.gz", "g/a/v/a-v-c.tar.gz"), ("g:a:v@txt","g/a/v/a-v.txt"),
            ("g:a:v:c","g/a/v/a-v-c.jar"), ("g:a:v","g/a/v/a-v.jar"),
        ] { assert_eq!(maven_path(c).as_deref(), Some(expected)); }
    }

    #[test]
    fn native_classifier_respects_arch() {
        if cfg!(target_arch = "x86_64") {
            assert!(native_classifier_ok("org.lwjgl:lwjgl:3.4.3:natives-windows"));
            assert!(!native_classifier_ok(
                "org.lwjgl:lwjgl:3.4.3:natives-windows-arm64"
            ));
        }
        if cfg!(target_arch = "aarch64") {
            assert!(!native_classifier_ok("org.lwjgl:lwjgl:3.4.3:natives-windows"));
            assert!(native_classifier_ok(
                "org.lwjgl:lwjgl:3.4.3:natives-windows-arm64"
            ));
        }
        // Обычная библиотека без classifier'а не фильтруется.
        assert!(native_classifier_ok("org.lwjgl:lwjgl:3.4.3"));
    }

    #[test]
    fn legacy_lwjgl_uses_leopard_only_when_os_version_matches() {
        let rules: Vec<Rule> = serde_json::from_value(serde_json::json!([
            {"action":"allow"},{"action":"disallow","os":{"name":"osx","version":r"^10\.5\.\d$"}}
        ])).unwrap();
        let f = HashMap::new();
        assert!(!allowed_on(&rules, &f, "osx", Some("10.5.8"), std::env::consts::ARCH));
        assert!(allowed_on(&rules, &f, "osx", Some("14.6.1"), std::env::consts::ARCH));
        assert!(allowed_on(&rules, &f, "linux", Some("10.5.8"), std::env::consts::ARCH));
    }

    #[test]
    fn arch_rule_does_not_match_other_arch() {
        let arm = Rule {
            action: "allow".into(),
            os: Some(RuleOs {
                name: Some(OS_NAME.into()),
                arch: Some("arm64".into()), version: None,
            }),
            features: None,
        };
        let x64 = Rule {
            action: "allow".into(),
            os: Some(RuleOs {
                name: Some(OS_NAME.into()),
                arch: Some("x86_64".into()), version: None,
            }),
            features: None,
        };
        assert_eq!(allowed(&[arm], &HashMap::new()), cfg!(target_arch = "aarch64"));
        assert_eq!(allowed(&[x64], &HashMap::new()), cfg!(target_arch = "x86_64"));
    }
}
