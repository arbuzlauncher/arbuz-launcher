#![cfg(windows)]

//! Изоляция игры.
//!
//! Песочница работает на **всех** уровнях, а не только на `strict`:
//! - низкая целостность (low integrity): игра и моды могут писать только
//!   внутрь папки профиля, всё остальное — только чтение;
//! - job-объект: игра умирает вместе с лаунчером;
//! - `std`/`strict`: запрет создавать дочерние процессы (мод не запустит
//!   `cmd.exe`, установщик или сторонний загрузчик);
//! - `strict`: HOME/APPDATA/LOCALAPPDATA/TEMP перенаправляются в
//!   `instances/<id>/container`, чтобы мод не видел реальные пути профиля.
//!
//! Буфер обмена по умолчанию **не ограничивается**. Остальные UI-ограничения
//! job-объекта (`HANDLES`, `SYSTEMPARAMETERS`, `DISPLAYSETTINGS`,
//! `GLOBALATOMS`, `DESKTOP`) не используются: они ломают создание окна и
//! OpenGL-контекста, из-за чего Sodium и шейдеры не запускаются. Опционально
//! (`mod_isolation_clipboard`) включается только запрет чтения/записи буфера
//! обмена — он не влияет на окно и рендер.
//!
//! Дополнительно файлы лаунчера (`config.json`, `accounts.json`) получают
//! метку medium с `NO_READ_UP`: low-процесс игры не может их прочитать.

use crate::{
    error::{err, Res},
    paths,
};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

type Handle = *mut c_void;
type Bool = i32;
type Dword = u32;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct BasicLimit {
    per_process_time: i64,
    per_job_time: i64,
    limit_flags: Dword,
    min_ws: usize,
    max_ws: usize,
    active_processes: Dword,
    affinity: usize,
    priority: Dword,
    scheduling: Dword,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct IoCounters {
    read_ops: u64,
    write_ops: u64,
    other_ops: u64,
    read_bytes: u64,
    write_bytes: u64,
    other_bytes: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ExtLimit {
    basic: BasicLimit,
    io: IoCounters,
    process_mem: usize,
    job_mem: usize,
    peak_process_mem: usize,
    peak_job_mem: usize,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: Dword,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UiRestrictions {
    ui_restrictions: Dword,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TokenMandatoryLabel {
    label: SidAndAttributes,
}

#[repr(C)]
#[derive(Default)]
struct ThreadEntry32 {
    size: Dword,
    usage: Dword,
    thread_id: Dword,
    owner_pid: Dword,
    priority: i32,
    delta_priority: i32,
    flags: Dword,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: Dword, info: *mut c_void, len: Dword) -> Bool;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> Bool;
    fn CloseHandle(h: Handle) -> Bool;
    fn CreateToolhelp32Snapshot(flags: Dword, pid: Dword) -> Handle;
    fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry32) -> Bool;
    fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry32) -> Bool;
    fn OpenThread(access: Dword, inherit_handle: Bool, id: Dword) -> Handle;
    fn ResumeThread(thread: Handle) -> Dword;
    fn LocalFree(handle: Handle) -> Handle;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: Dword, token: *mut Handle) -> Bool;
    fn SetTokenInformation(token: Handle, class: Dword, info: *mut c_void, len: Dword) -> Bool;
    fn CreateWellKnownSid(
        kind: Dword,
        domain: *mut c_void,
        sid: *mut c_void,
        size: *mut Dword,
    ) -> Bool;
    fn GetNamedSecurityInfoW(
        name: *const u16,
        object_type: i32,
        security_info: Dword,
        owner: *mut Handle,
        group: *mut Handle,
        dacl: *mut Handle,
        sacl: *mut Handle,
        descriptor: *mut Handle,
    ) -> Dword;
    fn GetAclInformation(acl: Handle, info: Handle, len: Dword, class: Dword) -> Bool;
    fn GetAce(acl: Handle, idx: Dword, ace: *mut Handle) -> Bool;
    fn EqualSid(a: Handle, b: Handle) -> Bool;
    fn InitializeAcl(acl: *mut c_void, len: Dword, revision: Dword) -> Bool;
    fn AddMandatoryAce(
        acl: *mut c_void,
        ace_revision: Dword,
        flags: Dword,
        policy: Dword,
        label_sid: *mut c_void,
    ) -> Bool;
    fn SetNamedSecurityInfoW(
        name: *mut u16,
        object_type: i32,
        security_info: Dword,
        owner: *mut c_void,
        group: *mut c_void,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> Dword;
}

const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: Dword = 9;
const JOB_OBJECT_BASIC_UI_RESTRICTIONS: Dword = 4;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: Dword = 0x2000;
const JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION: Dword = 0x400;
const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: Dword = 0x0000_0008;
const JOB_OBJECT_UILIMIT_READCLIPBOARD: Dword = 0x0000_0002;
const JOB_OBJECT_UILIMIT_WRITECLIPBOARD: Dword = 0x0000_0004;

const TOKEN_ADJUST_DEFAULT: Dword = 0x0080;
const TOKEN_QUERY: Dword = 0x0008;
const TOKEN_INTEGRITY_LEVEL: Dword = 25;
const SE_GROUP_INTEGRITY: Dword = 0x0000_0020;
const WIN_LOW_LABEL_SID: Dword = 66;
const WIN_MEDIUM_LABEL_SID: Dword = 67;

const ACL_REVISION: Dword = 2;
const SE_FILE_OBJECT: i32 = 1;
const LABEL_SECURITY_INFORMATION: Dword = 0x0000_0010;
const SYSTEM_MANDATORY_LABEL_NO_WRITE_UP: Dword = 0x0000_0001;
const SYSTEM_MANDATORY_LABEL_NO_READ_UP: Dword = 0x0000_0002;

pub(crate) const CREATE_NO_WINDOW: Dword = 0x0800_0000;
pub(crate) const CREATE_SUSPENDED: Dword = 0x0000_0004;
const SNAPTHREAD: Dword = 0x0000_0004;
const THREAD_SUSPEND_RESUME: Dword = 0x0002;
const ACL_SIZE_INFORMATION: Dword = 2;
const MANDATORY_LABEL_ACE: u8 = 0x11;

pub(crate) static PROTECTED_FILES_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static ACTIVE_SESSIONS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn protected_sessions_active() -> bool {
    ACTIVE_SESSIONS.load(Ordering::Acquire) > 0
}

pub(crate) struct ProtectedSession;
impl ProtectedSession {
    pub(crate) fn begin() -> Self {
        ACTIVE_SESSIONS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}
impl Drop for ProtectedSession {
    fn drop(&mut self) {
        ACTIVE_SESSIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

// Own the OS handle (stored as usize so the launcher future remains Send).
pub(crate) struct OwnedHandle(usize);
impl OwnedHandle {
    fn new(raw: Handle) -> Option<Self> {
        (!raw.is_null() && raw as isize != -1).then(|| Self(raw as usize))
    }
    fn raw(&self) -> Handle {
        self.0 as Handle
    }
}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.raw());
        }
    }
}

fn protection_error(context: &str) -> crate::error::AppError {
    crate::error::AppError::Msg(format!(
        "Изоляция не запущена: {context} ({})",
        std::io::Error::last_os_error()
    ))
}

pub const OFF: &str = "off";
pub const MIN: &str = "min";
pub const STD: &str = "std";
pub const STRICT: &str = "strict";

pub fn level_of(enabled: bool, level: &str, has_isolated: bool) -> &'static str {
    if !enabled {
        return OFF;
    }
    match level {
        "strict" => STRICT,
        "std" => STD,
        _ if has_isolated => STD,
        _ => MIN,
    }
}

/// Prepare mandatory labels; never silently start an unisolated process.
pub fn prepare(level: &str, id: &str) -> Res<()> {
    if level == OFF {
        return Ok(());
    }
    let game = paths::instance_minecraft_dir(id);
    if std::fs::symlink_metadata(&game)?.file_attributes() & 0x400 != 0 {
        return err("Изоляция Windows требует папку игры внутри профиля, без перенаправления");
    }
    if !ensure_low_tree(&paths::instance_dir(id)) {
        return err("Не удалось подготовить файловую изоляцию Windows. Игра не запущена.");
    }
    if !protect_secrets() {
        return err("Не удалось защитить настройки и аккаунты. Игра не запущена.");
    }
    Ok(())
}

use std::os::windows::fs::MetadataExt;

/// The child was created suspended. Resume its sole initial thread only after
/// configuring the job and lowering the token; caller terminates on any error.
pub(crate) fn apply_and_resume(
    handle: Handle,
    pid: u32,
    level: &str,
    clipboard: bool,
) -> Res<OwnedHandle> {
    if handle.is_null() || level == OFF {
        return err("Некорректный процесс для изоляции");
    }
    unsafe {
        let job = make_job(level, clipboard)?;
        if AssignProcessToJobObject(job.raw(), handle) == 0 {
            return Err(protection_error(
                "не удалось назначить ограничения процесса",
            ));
        }
        lower_token(handle)?;
        let thread = initial_thread(pid)?;
        if ResumeThread(thread.raw()) != 1 {
            return Err(protection_error(
                "не удалось безопасно продолжить поток Java",
            ));
        }
        Ok(job)
    }
}

unsafe fn initial_thread(pid: u32) -> Res<OwnedHandle> {
    let snapshot = OwnedHandle::new(CreateToolhelp32Snapshot(SNAPTHREAD, 0))
        .ok_or_else(|| protection_error("не удалось открыть список потоков"))?;
    let size = std::mem::size_of::<ThreadEntry32>() as Dword;
    let mut entry = ThreadEntry32 {
        size,
        ..Default::default()
    };
    let mut valid = Thread32First(snapshot.raw(), &mut entry);
    let mut initial = None;
    while valid != 0 {
        if entry.size >= 16 && entry.owner_pid == pid {
            if initial.replace(entry.thread_id).is_some() {
                return err("У остановленного процесса Java больше одного потока");
            }
        }
        entry.size = size;
        valid = Thread32Next(snapshot.raw(), &mut entry);
    }
    let id = initial.ok_or_else(|| protection_error("не удалось найти начальный поток Java"))?;
    OwnedHandle::new(OpenThread(THREAD_SUSPEND_RESUME, 0, id))
        .ok_or_else(|| protection_error("не удалось открыть начальный поток Java"))
}

unsafe fn make_job(level: &str, clipboard: bool) -> Res<OwnedHandle> {
    let job = OwnedHandle::new(CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()))
        .ok_or_else(|| protection_error("не удалось создать ограничения процесса"))?;
    let mut info = ExtLimit::default();
    info.basic.limit_flags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    if level != MIN {
        info.basic.limit_flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        info.basic.active_processes = 1;
    }
    if SetInformationJobObject(
        job.raw(),
        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
        &mut info as *mut _ as *mut c_void,
        std::mem::size_of::<ExtLimit>() as Dword,
    ) == 0
    {
        return Err(protection_error(
            "не удалось настроить ограничения процесса",
        ));
    }
    if clipboard {
        let mut ui = UiRestrictions {
            ui_restrictions: JOB_OBJECT_UILIMIT_READCLIPBOARD | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };
        if SetInformationJobObject(
            job.raw(),
            JOB_OBJECT_BASIC_UI_RESTRICTIONS,
            &mut ui as *mut _ as *mut c_void,
            std::mem::size_of::<UiRestrictions>() as Dword,
        ) == 0
        {
            return Err(protection_error("не удалось ограничить буфер обмена"));
        }
    }
    Ok(job)
}

unsafe fn lower_token(handle: Handle) -> Res<()> {
    let mut sid_buf = [0u32; 17];
    let mut len = std::mem::size_of_val(&sid_buf) as Dword;
    let sid = sid_buf.as_mut_ptr() as Handle;
    if CreateWellKnownSid(WIN_LOW_LABEL_SID, std::ptr::null_mut(), sid, &mut len) == 0 {
        return Err(protection_error(
            "не удалось создать метку низкой целостности",
        ));
    }
    let mut raw = std::ptr::null_mut();
    if OpenProcessToken(handle, TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &mut raw) == 0 {
        return Err(protection_error("не удалось открыть токен Java"));
    }
    let token = OwnedHandle::new(raw).ok_or_else(|| protection_error("токен Java недоступен"))?;
    let mut label = TokenMandatoryLabel {
        label: SidAndAttributes {
            sid,
            attributes: SE_GROUP_INTEGRITY,
        },
    };
    if SetTokenInformation(
        token.raw(),
        TOKEN_INTEGRITY_LEVEL,
        &mut label as *mut _ as Handle,
        std::mem::size_of::<TokenMandatoryLabel>() as Dword + len,
    ) == 0
    {
        return Err(protection_error(
            "не удалось понизить целостность процесса Java",
        ));
    }
    Ok(())
}

fn ensure_low_tree(root: &Path) -> bool {
    let marker = root.join(".arbuz-isolated-v2");
    // Проверяем метку, а не только маркер: старый/битый маркер не должен
    // приводить к «low token + medium files».
    if !(marker.is_file() && is_low(root)) && !label_tree(root) {
        return false;
    }
    // Ключевые каталоги должны быть low, иначе игра не запишет логи/конфиги.
    for sub in [
        "minecraft/logs",
        "minecraft/config",
        "minecraft/saves",
        "minecraft/mods",
        "container",
    ] {
        let p = root.join(sub);
        if p.exists() && !is_low(&p) {
            return false;
        }
    }
    if !is_low(root) {
        return false;
    }
    let _ = std::fs::write(&marker, b"arbuz isolation v2");
    true
}

/// Файлы лаунчера не должны быть доступны low-процессу игры на чтение:
/// там лежат настройки, список аккаунтов и прочие внутренние данные.
fn protect_secrets() -> bool {
    [paths::config_file(), paths::accounts_file()]
        .iter()
        .all(|p| protect_secret(p))
}

/// Ставит на файл метку medium с `NO_WRITE_UP | NO_READ_UP`: medium-лаунчер
/// читает и пишет как обычно, low-игра — не читает и не пишет.
pub(crate) fn protect_secret(path: &Path) -> bool {
    if !path.is_file() {
        return true;
    }
    unsafe {
        let mut sid_buf = [0u32; 17];
        let mut sid_len = std::mem::size_of_val(&sid_buf) as Dword;
        if CreateWellKnownSid(
            WIN_MEDIUM_LABEL_SID,
            std::ptr::null_mut(),
            sid_buf.as_mut_ptr() as *mut c_void,
            &mut sid_len,
        ) == 0
        {
            return false;
        }

        // ACL требует выравнивания; [u32] даёт его на всех целевых платформах.
        let mut acl_buf = [0u32; 64];
        let acl = acl_buf.as_mut_ptr() as *mut c_void;
        if InitializeAcl(acl, (acl_buf.len() * 4) as Dword, ACL_REVISION) == 0 {
            return false;
        }
        let policy = SYSTEM_MANDATORY_LABEL_NO_WRITE_UP | SYSTEM_MANDATORY_LABEL_NO_READ_UP;
        if AddMandatoryAce(
            acl,
            ACL_REVISION,
            0,
            policy,
            sid_buf.as_mut_ptr() as *mut c_void,
        ) == 0
        {
            return false;
        }

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        SetNamedSecurityInfoW(
            wide.as_ptr() as *mut u16,
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            acl,
        ) == 0
    }
}

/// Абсолютный путь к `icacls.exe`, чтобы не подхватить одноимённый файл из PATH.
fn icacls_exe() -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .map(|r| {
            std::path::PathBuf::from(r)
                .join("System32")
                .join("icacls.exe")
        })
        .filter(|p| p.is_file())
        .unwrap_or_else(|| std::path::PathBuf::from("icacls.exe"))
}

/// `icacls` ставит метку рекурсивно и включает наследование для новых файлов.
/// Это надёжнее самописного `SetNamedSecurityInfo` и работает без админа.
fn label_tree(root: &Path) -> bool {
    let status = std::process::Command::new(icacls_exe())
        .arg(root)
        .arg("/setintegritylevel")
        .arg("(OI)(CI)L")
        .arg("/T")
        .arg("/L")
        .arg("/Q")
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    matches!(status, Ok(s) if s.success())
}

/// Inspect the mandatory-label ACE directly rather than locale-dependent text.
fn is_low(path: &Path) -> bool {
    unsafe {
        let name: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let (mut acl, mut descriptor) = (std::ptr::null_mut(), std::ptr::null_mut());
        let empty = std::ptr::null_mut();
        if GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            empty,
            empty,
            empty,
            &mut acl,
            &mut descriptor,
        ) != 0
        {
            return false;
        }
        let result = if acl.is_null() {
            false
        } else {
            let mut acl_info = [0u32; 3]; // ACL_SIZE_INFORMATION
            let mut sid = [0u32; 17];
            let mut sid_len = std::mem::size_of_val(&sid) as Dword;
            GetAclInformation(
                acl,
                acl_info.as_mut_ptr().cast(),
                std::mem::size_of_val(&acl_info) as Dword,
                ACL_SIZE_INFORMATION,
            ) != 0
                && CreateWellKnownSid(
                    WIN_LOW_LABEL_SID,
                    std::ptr::null_mut(),
                    sid.as_mut_ptr().cast(),
                    &mut sid_len,
                ) != 0
                && (0..acl_info[0]).any(|i| {
                    let mut ace: Handle = std::ptr::null_mut();
                    if GetAce(acl, i, &mut ace) == 0 || ace.is_null() {
                        return false;
                    }
                    let data = ace.cast::<u8>();
                    let len = data.add(2).cast::<u16>().read_unaligned() as u32;
                    *data == MANDATORY_LABEL_ACE
                        && len >= 8 + sid_len
                        && (data.add(4).cast::<u32>().read_unaligned()
                            & SYSTEM_MANDATORY_LABEL_NO_WRITE_UP)
                            != 0
                        && EqualSid(data.add(8).cast(), sid.as_mut_ptr().cast()) != 0
                })
        };
        if !descriptor.is_null() {
            LocalFree(descriptor);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_temp_tree_low_and_verifies() {
        let dir = std::env::temp_dir().join("arbuz-sandbox-label-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();

        assert!(label_tree(&dir), "icacls не смог поставить метку");
        assert!(is_low(&dir), "на папке нет (NW)");

        // medium-процесс (сам тест) должен сохранять доступ на запись.
        std::fs::write(dir.join("a.txt"), b"world").unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn protects_secret_but_keeps_medium_access() {
        let dir = std::env::temp_dir().join("arbuz-sandbox-secret-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        std::fs::write(&file, br#"{"ok":true}"#).unwrap();

        assert!(protect_secret(&file), "не удалось поставить NO_READ_UP");

        // Лаунчер работает на medium и должен читать/писать без изменений.
        assert_eq!(std::fs::read(&file).unwrap(), br#"{"ok":true}"#);
        std::fs::write(&file, br#"{"ok":false}"#).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), br#"{"ok":false}"#);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "меняет метку реального профиля; нужен ARBUZ_TEST_INSTANCE"]
    fn labels_real_instance() {
        let id = std::env::var("ARBUZ_TEST_INSTANCE").expect("ARBUZ_TEST_INSTANCE");
        prepare(STRICT, &id).expect("не удалось пометить профиль");
        assert!(is_low(&paths::instance_dir(&id)));
        assert!(is_low(&paths::instance_dir(&id).join("minecraft/logs")));
    }
}
