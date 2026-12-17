fn main() {
    tauri_build::build();
    println!("cargo:rerun-if-env-changed=ARBUZ_BUNDLE_PYTHON_VER");
    if let Ok(major_minor) = std::env::var("ARBUZ_BUNDLE_PYTHON_VER") {
        println!("cargo:rustc-env=ARBUZ_BUNDLE_PYTHON_VER={major_minor}");
        #[cfg(target_os = "linux")]
        {
            println!("cargo:rustc-link-arg-bin=arbuz-launcher=-Wl,-rpath,$ORIGIN/../lib/Arbuz Launcher/python-runtime/lib");
            println!(
                "cargo:rustc-link-arg-bin=arbuz-launcher=-Wl,-rpath,$ORIGIN/python-runtime/lib"
            );
        }
        #[cfg(target_os = "macos")]
        println!(
            "cargo:rustc-link-arg-bin=arbuz-launcher=-Wl,-rpath,@executable_path/../Frameworks"
        );
    }
    #[cfg(windows)]
    copy_python_runtime();
}

/// Windows resolves the stable-ABI shim before main(). The rest of the
/// complete distribution stays in its own directory.
#[cfg(windows)]
fn copy_python_runtime() {
    use std::{fs, path::Path};

    fn copy_dir(source: &Path, dest: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dest)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let child = dest.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_dir(&entry.path(), &child)?;
            } else {
                fs::copy(entry.path(), child)?;
            }
        }
        Ok(())
    }

    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").unwrap();
    let out = std::env::var_os("OUT_DIR").unwrap();
    let profile = Path::new(&out).ancestors().nth(3).unwrap();
    let source = Path::new(&manifest).join("python-runtime/windows");
    println!("cargo:rerun-if-changed=python-runtime/windows");
    if !source.is_dir() {
        println!("cargo:warning=Run scripts/fetch-python.ps1 before starting Windows builds");
        return;
    }
    copy_dir(&source, &profile.join("python-runtime")).expect("copy the complete Python runtime");
    for name in [
        "python3.dll",
        "python312.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
    ] {
        let file = source.join(name);
        if file.is_file() {
            fs::copy(file, profile.join(name)).expect("copy Python bootstrap DLL");
        }
    }
}
