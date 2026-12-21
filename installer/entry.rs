// The desktop/start-menu path never names a partially updated payload.
// This shim needs only the OS runtime, not Python, WebView2 or a DLL from the package.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{env, fs, io, path::Path, process::{self, Command}};

fn start(root: &Path) -> io::Result<i32> {
    let dir = match fs::read(root.join("arbuz-active-slot"))?.as_slice() {
        b"a" => "arbuz-slot-a",
        b"b" => "arbuz-slot-b",
        _ => return Err(io::Error::other("Invalid Arbuz program slot; reinstall the launcher")),
    };
    let args: Vec<_> = env::args_os().skip(1).collect();
    let wait = args.iter().any(|arg| arg == "--packaging-smoke-test" || arg == "--webview-smoke-test");
    let mut child = Command::new(root.join(dir).join("arbuz-launcher.exe")).args(args).spawn()?;
    // Normal GUI launches release the stable EXE immediately. Installer smoke
    // tests need the real payload's completion/exit code, not just CreateProcess.
    if wait { Ok(child.wait()?.code().unwrap_or(1)) } else { Ok(0) }
}

// A deferred package never replaces the live shortcut or selector. Run the
// candidate directly, from the owned and ticketed inactive slot, then commit
// one byte only after the actual rendered launcher acknowledges this attempt.
fn plain_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| {
        #[cfg(windows)]
        { use std::os::windows::fs::MetadataExt; m.is_dir() && m.file_attributes() & 0x400 == 0 }
        #[cfg(not(windows))]
        { m.is_dir() }
    })
}

fn directory(root: &Path, id: &str) -> io::Result<std::path::PathBuf> {
    let dir = root.join(format!("arbuz-slot-{id}"));
    if !plain_dir(&dir) || fs::read(dir.join(".arbuz-managed-slot-v1"))? != b"ArbuzLauncher/slot/1"
        || !dir.join("arbuz-launcher.exe").is_file() {
        return Err(io::Error::other("Expected an owned, runnable Arbuz slot"));
    }
    Ok(dir)
}

#[cfg(windows)]
fn publish(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" { fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32; }
    let from: Vec<_> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<_> = to.as_os_str().encode_wide().chain([0]).collect();
    // REPLACE_EXISTING | WRITE_THROUGH: the selector is never unlinked.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 9) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
#[cfg(not(windows))]
fn publish(from: &Path, to: &Path) -> io::Result<()> { fs::rename(from, to) }

struct PendingFile(std::path::PathBuf);
impl Drop for PendingFile {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

fn activate(root: &Path, candidate: &Path, old: &str, ticket: &str, limit: std::time::Duration) -> io::Result<i32> {
    use std::{io::Write, time::Instant};
    let new = match old { "a" => "b", "b" => "a", _ => return Err(io::Error::other("Invalid previous slot")) };
    if ticket.len() != 32 || !ticket.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return Err(io::Error::other("Invalid update ticket"));
    }
    // Same lock as setup and uninstall. No registry/selector write for
    // portable, machine, nonowned, stale or concurrent updates.
    let mut opt = fs::OpenOptions::new(); opt.read(true);
    #[cfg(windows)]
    { use std::os::windows::fs::OpenOptionsExt; opt.share_mode(0); }
    let _hold = opt.open(root.join(".arbuz-setup-v1.lock"))?;
    let selector = root.join("arbuz-active-slot");
    let matches_attempt = || -> io::Result<bool> {
        Ok(fs::read(root.join("arbuz-install-scope"))? == b"CurrentUser"
            && fs::read(&selector)? == old.as_bytes()
            && directory(root, new)? == candidate && directory(root, old)?.is_dir()
            && fs::read(candidate.join(".arbuz-update-ticket"))? == ticket.as_bytes())
    };
    if !matches_attempt()? { return Err(io::Error::other("Installation/slot changed or was not staged for this update")); }
    let ready_path = candidate.join(format!(".ready-{ticket}"));
    fs::OpenOptions::new().create_new(true).write(true).open(&ready_path)?;
    let ready = PendingFile(ready_path);
    let mut child = match Command::new(candidate.join("arbuz-launcher.exe"))
        .current_dir(candidate).env("ARBUZ_WINDOWS_READY", ticket).spawn() {
        Ok(child) => child,
        Err(e) => { eprintln!("Staged launcher could not start: {e}"); return Ok(12); }
    };
    let since = Instant::now();
    loop {
        if child.try_wait()?.is_some() { return Ok(12); } // old default is still usable
        if since.elapsed() >= limit { return Ok(13); } // don't kill a slow GUI or start a duplicate
        if fs::read(&ready.0)? == ticket.as_bytes() { break; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !matches_attempt()? { return Err(io::Error::other("The staged update changed")); }
    let next_path = root.join(format!(".arbuz-next-{ticket}"));
    let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&next_path)?;
    let next = PendingFile(next_path);
    file.write_all(new.as_bytes())?; file.sync_all()?; drop(file);
    if child.try_wait()?.is_some() { return Ok(12); }
    if since.elapsed() >= limit { return Ok(13); }
    publish(&next.0, &selector)?;
    Ok(0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::{Duration, SystemTime, UNIX_EPOCH}};

    const TICKET: &str = "0123456789abcdef0123456789abcdef";

    struct Fixture(PathBuf);
    impl Fixture {
        fn new(case: &str, body: &str) -> Self {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = env::temp_dir().join(format!("arbuz-deferred-{case}-{}-{now}", process::id()));
            fs::create_dir(&path).unwrap();
            fs::write(path.join("arbuz-active-slot"), b"a").unwrap();
            fs::write(path.join("arbuz-install-scope"), b"CurrentUser").unwrap();
            fs::write(path.join(".arbuz-setup-v1.lock"), b"").unwrap();
            for name in ["a", "b"] {
                let slot = path.join(format!("arbuz-slot-{name}"));
                fs::create_dir(&slot).unwrap();
                fs::write(slot.join(".arbuz-managed-slot-v1"), b"ArbuzLauncher/slot/1").unwrap();
                let exe = slot.join("arbuz-launcher.exe");
                fs::write(&exe, if name == "b" { format!("#!/bin/sh\n{body}\n") } else { "#!/bin/sh\nexit 0\n".into() }).unwrap();
                fs::set_permissions(exe, fs::Permissions::from_mode(0o700)).unwrap();
            }
            fs::write(path.join("arbuz-slot-b/.arbuz-update-ticket"), TICKET).unwrap();
            Self(path)
        }

        fn activate(&self, ms: u64) -> io::Result<i32> {
            activate(&self.0, &self.0.join("arbuz-slot-b"), "a", TICKET, Duration::from_millis(ms))
        }

        fn assert_selected(&self, slot: &[u8]) {
            assert_eq!(fs::read(self.0.join("arbuz-active-slot")).unwrap(), slot);
            assert!(self.0.join("arbuz-slot-a/arbuz-launcher.exe").is_file());
            assert!(self.0.join("arbuz-slot-b/arbuz-launcher.exe").is_file());
            assert!(!self.0.join("arbuz-slot-b").join(format!(".ready-{TICKET}")).exists());
            assert!(!self.0.join(format!(".arbuz-next-{TICKET}")).exists());
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn ready_candidate_is_selected_only_after_actual_child_acknowledgement() {
        let fixture = Fixture::new("ready", r#"
          [ "$(cat ../arbuz-active-slot)" = a ] || exit 17
          [ -f ".ready-$ARBUZ_WINDOWS_READY" ] || exit 18
          printf %s "$ARBUZ_WINDOWS_READY" > ".ready-$ARBUZ_WINDOWS_READY"
          sleep 1
        "#);
        assert_eq!(fixture.activate(2000).unwrap(), 0);
        fixture.assert_selected(b"b");
    }

    #[test]
    fn early_exit_spawn_failure_and_timeout_leave_previous_generation_selected() {
        for (case, script, expected) in [
            ("early", "exit 12", 12),
            ("timeout", "sleep 1", 13),
            ("invalid-exe", "exit 12", 12),
        ] {
            let fixture = Fixture::new(case, script);
            if case == "invalid-exe" {
                fs::set_permissions(fixture.0.join("arbuz-slot-b/arbuz-launcher.exe"), fs::Permissions::from_mode(0o600)).unwrap();
            }
            assert_eq!(fixture.activate(400).unwrap(), expected);
            fixture.assert_selected(b"a");
        }
    }

    #[test]
    fn non_owned_manual_or_stale_attempt_cannot_start_the_candidate() {
        for case in ["portable", "machine", "unowned", "wrong-ticket", "stale-selector"] {
            let fixture = Fixture::new(case, "printf ran > child-started");
            let mut selected = b"a";
            match case {
                "portable" => fs::remove_file(fixture.0.join("arbuz-install-scope")).unwrap(),
                "machine" => fs::write(fixture.0.join("arbuz-install-scope"), b"AllUsers").unwrap(),
                "unowned" => fs::remove_file(fixture.0.join("arbuz-slot-b/.arbuz-managed-slot-v1")).unwrap(),
                "wrong-ticket" => fs::write(fixture.0.join("arbuz-slot-b/.arbuz-update-ticket"), b"mismatch").unwrap(),
                "stale-selector" => {
                    selected = b"b";
                    fs::write(fixture.0.join("arbuz-active-slot"), selected).unwrap();
                }
                _ => unreachable!(),
            }
            assert!(fixture.activate(400).is_err());
            fixture.assert_selected(selected);
            assert!(!fixture.0.join("arbuz-slot-b/child-started").exists());
        }
    }
}

fn main() {
    let result = env::current_exe().and_then(|path| {
        let dir = path.parent().ok_or_else(|| io::Error::other("No install folder"))?;
        let mut args = env::args_os().skip(1);
        if args.next().is_some_and(|s| s == "--confirm-staged-update-v1") {
            if path.file_name().and_then(|s| s.to_str()) != Some("arbuz-activate-v1.exe") {
                return Err(io::Error::other("Not the staged activation helper"));
            }
            return activate(dir.parent().ok_or_else(|| io::Error::other("No parent"))?, dir,
                &env::var("ARBUZ_UPDATE_PREVIOUS").unwrap_or_default(), &env::var("ARBUZ_UPDATE_TICKET").unwrap_or_default(),
                std::time::Duration::from_secs(90));
        }
        start(dir)
    });
    process::exit(result.unwrap_or_else(|e| { eprintln!("Arbuz could not start: {e}"); 1 }));
}
