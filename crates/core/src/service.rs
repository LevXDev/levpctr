//! Official Windows LocalSystem Service (`LevPCTRService`) for full UAC ("Yes/OK") & Lock Screen remote control.
//! Uses documented Windows SCM & WTS session-token APIs; requires explicit owner UAC approval to install.
use std::ffi::c_void;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, PCWSTR, PWSTR};

pub const SERVICE_NAME: &str = "LevPCTRService";
pub const SERVICE_DISPLAY: &str = "LevPCTR Remote Control Host Service";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    NotInstalled,
    Stopped,
    Running,
}

static STOP_SERVICE: AtomicBool = AtomicBool::new(false);
static mut STATUS_HANDLE: SERVICE_STATUS_HANDLE = SERVICE_STATUS_HANDLE(null_mut());

/// Returns true if the current process is running as `NT AUTHORITY\SYSTEM` (capable of UAC Secure Desktop control).
pub fn is_running_as_system() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut size = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        let mut buf = vec![0u8; size.max(64) as usize];
        let is_sys = if GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), buf.len() as u32, &mut size).is_ok() {
            let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
            IsWellKnownSid(user.User.Sid, WinLocalSystemSid).as_bool()
        } else {
            false
        };
        let _ = CloseHandle(token);
        is_sys
    }
}

/// Queries whether `LevPCTRService` is installed and running (works without admin rights).
pub fn query_service_state() -> ServiceState {
    unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else {
            return ServiceState::NotInstalled;
        };
        let name = HSTRING::from(SERVICE_NAME);
        let state = match OpenServiceW(scm, PCWSTR(name.as_ptr()), SERVICE_QUERY_STATUS) {
            Ok(svc) => {
                let mut status = SERVICE_STATUS::default();
                let res = if QueryServiceStatus(svc, &mut status).is_ok()
                    && status.dwCurrentState == SERVICE_RUNNING
                {
                    ServiceState::Running
                } else {
                    ServiceState::Stopped
                };
                let _ = CloseServiceHandle(svc);
                res
            }
            Err(_) => ServiceState::NotInstalled,
        };
        let _ = CloseServiceHandle(scm);
        state
    }
}

/// Installs and starts `LevPCTRService` as `LocalSystem` (must be invoked from an elevated process).
pub fn install_and_start_service(exe_path: &Path) -> Result<(), String> {
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_CREATE_SERVICE | SC_MANAGER_CONNECT)
            .map_err(|e| format!("OpenSCManagerW failed (run as Administrator): {e}"))?;
        let name = HSTRING::from(SERVICE_NAME);
        let display = HSTRING::from(SERVICE_DISPLAY);
        let bin_cmd = HSTRING::from(format!("\"{}\" --service", exe_path.display()));

        // Reuse existing service if already registered, updating binary path cleanly
        let svc = match OpenServiceW(scm, PCWSTR(name.as_ptr()), SERVICE_ALL_ACCESS) {
            Ok(existing) => {
                let _ = ChangeServiceConfigW(
                    existing,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_cmd.as_ptr()),
                    None,
                    None,
                    None,
                    None,
                    None,
                    PCWSTR(display.as_ptr()),
                );
                existing
            }
            Err(_) => CreateServiceW(
                scm,
                PCWSTR(name.as_ptr()),
                PCWSTR(display.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(bin_cmd.as_ptr()),
                None,
                None,
                None,
                None, // LocalSystem account
                None,
            )
            .map_err(|e| {
                let _ = CloseServiceHandle(scm);
                format!("CreateServiceW failed: {e}")
            })?,
        };

        let _ = StartServiceW(svc, None);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        Ok(())
    }
}

pub fn uninstall_service() -> Result<(), String> {
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_CONNECT)
            .map_err(|e| format!("OpenSCManagerW failed: {e}"))?;
        let name = HSTRING::from(SERVICE_NAME);
        if let Ok(svc) = OpenServiceW(scm, PCWSTR(name.as_ptr()), SERVICE_STOP | 0x0001_0000 | SERVICE_QUERY_STATUS) {
            let mut status = SERVICE_STATUS::default();
            let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
            std::thread::sleep(Duration::from_millis(500));
            let _ = DeleteService(svc);
            let _ = CloseServiceHandle(svc);
        }
        let _ = CloseServiceHandle(scm);
        Ok(())
    }
}

/// Entry point when launched by Windows SCM with `--service`.
pub fn run_service_dispatcher() -> Result<(), String> {
    let mut name: Vec<u16> = SERVICE_NAME.encode_utf16().chain(Some(0)).collect();
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()).map_err(|e| e.to_string()) }
}

unsafe extern "system" fn service_ctrl_handler(ctrl: u32) {
    if ctrl == SERVICE_CONTROL_STOP || ctrl == SERVICE_CONTROL_SHUTDOWN {
        STOP_SERVICE.store(true, Ordering::Release);
        unsafe { set_status(SERVICE_STOP_PENDING, 0) };
    }
}

unsafe fn set_status(state: SERVICE_STATUS_CURRENT_STATE, win32_err: u32) {
    unsafe {
        let handle = STATUS_HANDLE;
        if handle.0.is_null() {
            return;
        }
        let st = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
            dwWin32ExitCode: win32_err,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: 3000,
        };
        let _ = SetServiceStatus(handle, &st);
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    unsafe {
        let name = HSTRING::from(SERVICE_NAME);
        let Ok(handle) = RegisterServiceCtrlHandlerW(PCWSTR(name.as_ptr()), Some(service_ctrl_handler)) else {
            return;
        };
        STATUS_HANDLE = handle;
        set_status(SERVICE_RUNNING, 0);

        let exe = std::env::current_exe().unwrap_or_default();
        let mut child_proc: Option<HANDLE> = None;
        let mut child_session: u32 = u32::MAX;

        while !STOP_SERVICE.load(Ordering::Acquire) {
            let active_session = WTSGetActiveConsoleSessionId();
            let alive = child_proc.is_some_and(|h| {
                let mut code = 0u32;
                GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32
            });

            if active_session != 0xFFFF_FFFF && (!alive || child_session != active_session) {
                if let Some(h) = child_proc.take() {
                    let _ = TerminateProcess(h, 0);
                    let _ = CloseHandle(h);
                }
                if let Some(h) = spawn_session_agent(&exe, active_session) {
                    child_proc = Some(h);
                    child_session = active_session;
                }
            }
            std::thread::sleep(Duration::from_millis(1200));
        }

        if let Some(h) = child_proc.take() {
            let _ = TerminateProcess(h, 0);
            let _ = CloseHandle(h);
        }
        set_status(SERVICE_STOPPED, 0);
    }
}

/// Duplicates the service's own `LocalSystem` token into the active interactive console session
/// so `--host-agent` runs with full SYSTEM privileges inside `winsta0\default` (able to capture & click UAC dialogs).
unsafe fn spawn_session_agent(exe: &Path, session_id: u32) -> Option<HANDLE> {
    unsafe {
        let mut self_tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut self_tok).ok()?;

        let mut dup_tok = HANDLE::default();
        let dup_res = DuplicateTokenEx(
            self_tok,
            TOKEN_ALL_ACCESS,
            None,
            SecurityIdentification,
            TokenPrimary,
            &mut dup_tok,
        );
        let _ = CloseHandle(self_tok);
        dup_res.ok()?;

        let sid_res = SetTokenInformation(
            dup_tok,
            TokenSessionId,
            (&raw const session_id).cast::<c_void>(),
            size_of::<u32>() as u32,
        );
        if sid_res.is_err() {
            let _ = CloseHandle(dup_tok);
            return None;
        }

        let mut desktop: Vec<u16> = "winsta0\\default".encode_utf16().chain(Some(0)).collect();
        let mut cmdline: Vec<u16> = format!("\"{}\" --host-agent", exe.display())
            .encode_utf16()
            .chain(Some(0))
            .collect();

        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let created = CreateProcessAsUserW(
            Some(dup_tok),
            None,
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS,
            None,
            None,
            &si,
            &mut pi,
        );
        let _ = CloseHandle(dup_tok);
        if created.is_ok() {
            let _ = CloseHandle(pi.hThread);
            Some(pi.hProcess)
        } else {
            None
        }
    }
}
