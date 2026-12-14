//! `executeCode`'s sandbox on Windows: the snippet runs at Low integrity, the level browsers give their renderers. A Low process can read what the
//! person can read but cannot write to anything of theirs (documents, registry, other programs): only folders marked Low, which here is the
//! scratch folder alone (`icacls /setintegritylevel Low`). Its output goes to files in that folder, read back once it ends or is stopped.

use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{
    DuplicateTokenEx, GetLengthSid, SecurityImpersonation, SetTokenInformation,
    TokenIntegrityLevel, TokenPrimary, PSID, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
};

use super::shell::Snapshot;

const SE_GROUP_INTEGRITY: u32 = 0x20;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('"', "\\\""))
}

fn failed(message: &str, started: Instant) -> Snapshot {
    Snapshot {
        stdout: String::new(),
        stderr: message.to_string(),
        exit_code: -1,
        timed_out: false,
        truncated: false,
        duration_ms: started.elapsed().as_millis() as u64,
        stdout_bytes: 0,
        stderr_bytes: 0,
    }
}

/// Runs `argv` at Low integrity in `directory` (made writable for Low first), for at most `seconds`.
pub(crate) fn run(argv: &[String], directory: &Path, seconds: u64) -> Snapshot {
    let started = Instant::now();
    let marked = crate::process::command("icacls")
        .arg(directory)
        .args(["/setintegritylevel", "(OI)(CI)Low"])
        .output()
        .is_ok_and(|out| out.status.success());
    if !marked {
        return failed("Kod için izole klasör hazırlanamadı.", started);
    }
    let out_path = directory.join("stdout.txt");
    let err_path = directory.join("stderr.txt");
    // cmd only joins the program to its two output files; the code itself is a file, never part of this line.
    let program = argv
        .iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let line = format!(
        "cmd.exe /d /s /c \"{program} > {} 2> {}\"",
        quote(&out_path.to_string_lossy()),
        quote(&err_path.to_string_lossy())
    );
    let mut line = wide(&line);
    let cwd = wide(&directory.to_string_lossy());

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | TOKEN_ASSIGN_PRIMARY,
            &mut token,
        ) == 0
        {
            return failed("Kod izole ortamda başlatılamadı.", started);
        }
        let mut low: HANDLE = std::ptr::null_mut();
        let duplicated = DuplicateTokenEx(
            token,
            0,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut low,
        );
        CloseHandle(token);
        if duplicated == 0 {
            return failed("Kod izole ortamda başlatılamadı.", started);
        }
        let mut sid: PSID = std::ptr::null_mut();
        let sid_text = wide("S-1-16-4096");
        if ConvertStringSidToSidW(sid_text.as_ptr(), &mut sid) == 0 {
            CloseHandle(low);
            return failed("Kod izole ortamda başlatılamadı.", started);
        }
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: SE_GROUP_INTEGRITY,
            },
        };
        let size = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid);
        let lowered = SetTokenInformation(
            low,
            TokenIntegrityLevel,
            &label as *const _ as *const _,
            size,
        );
        LocalFree(sid as _);
        if lowered == 0 {
            CloseHandle(low);
            return failed("Kod izole ortamda başlatılamadı.", started);
        }
        let mut startup: STARTUPINFOW = std::mem::zeroed();
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut info: PROCESS_INFORMATION = std::mem::zeroed();
        let created = CreateProcessAsUserW(
            low,
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            cwd.as_ptr(),
            &startup,
            &mut info,
        );
        CloseHandle(low);
        if created == 0 {
            return failed("Kod izole ortamda başlatılamadı.", started);
        }
        let limit = Duration::from_secs(seconds).as_millis() as u32;
        let timed_out = WaitForSingleObject(info.hProcess, limit) == WAIT_TIMEOUT;
        if timed_out {
            TerminateProcess(info.hProcess, 1);
            WaitForSingleObject(info.hProcess, 2_000);
        }
        let mut code: u32 = 1;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
        let read = |path: &Path| {
            std::fs::read(path)
                .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
                .unwrap_or_default()
        };
        let (stdout, stderr) = (read(&out_path), read(&err_path));
        Snapshot {
            stdout_bytes: stdout.len() as u64,
            stderr_bytes: stderr.len() as u64,
            stdout,
            stderr,
            exit_code: code as i64,
            timed_out,
            truncated: false,
            duration_ms: started.elapsed().as_millis() as u64,
        }
    }
}
