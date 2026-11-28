use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::Child;

use anyhow::{Context, Result, bail, ensure};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instance {
    pub pid: Pid,
    pub created: Option<u64>,
}

const MONITOR_RIGHTS: u32 = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;

#[derive(Debug, PartialEq, Eq)]
pub enum LaunchStatus {
    Running,
    Exited(Option<u32>),
}

pub struct LaunchedClient {
    pid: Pid,
    created: Option<u64>,
    handle: Option<OwnedHandle>,
    missing_from_list: bool,
}

impl LaunchedClient {
    pub fn new(child: Child) -> Result<Self> {
        let pid = Pid::from_u32(child.id());
        ensure!(pid.as_u32() != 0, "Windows 未返回有效的客户端 PID");
        let created = created_at(child.as_raw_handle()).ok();
        let handle = open(pid, MONITOR_RIGHTS).unwrap_or_else(|_| child.into());
        Ok(Self {
            pid,
            created,
            handle: Some(handle),
            missing_from_list: false,
        })
    }

    pub fn pid(&self) -> Pid {
        self.pid
    }

    pub fn poll(&mut self, instances: impl IntoIterator<Item = Instance>) -> LaunchStatus {
        if let Some(handle) = &self.handle {
            if let Ok(status) = poll_handle(handle) {
                self.missing_from_list = false;
                return status;
            }
            self.handle = None;
        }

        if let Some(expected) = self.created
            && let Ok(handle) = open(self.pid, MONITOR_RIGHTS)
            && created_at(handle.as_raw_handle()).ok() == Some(expected)
            && let Ok(status) = poll_handle(&handle)
        {
            self.handle = Some(handle);
            self.missing_from_list = false;
            return status;
        }

        let listed = instances.into_iter().any(|instance| {
            instance.pid == self.pid
                && (self.created.is_none()
                    || instance.created.is_none()
                    || self.created == instance.created)
        });
        // A process scan can race with launch or exit. Confirm absence on the next scan.
        let confirmed_absence = !listed && self.missing_from_list;
        self.missing_from_list = !listed;
        if confirmed_absence {
            LaunchStatus::Exited(None)
        } else {
            LaunchStatus::Running
        }
    }
}

fn poll_handle(handle: &OwnedHandle) -> io::Result<LaunchStatus> {
    let handle = handle.as_raw_handle();
    // SAFETY: The owned process handle is retained for both calls, and the output is writable.
    unsafe {
        match WaitForSingleObject(handle, 0) {
            WAIT_TIMEOUT => Ok(LaunchStatus::Running),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if GetExitCodeProcess(handle, &mut code) == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(LaunchStatus::Exited(Some(code)))
            }
            WAIT_FAILED => Err(io::Error::last_os_error()),
            status => Err(io::Error::other(format!(
                "unexpected process wait status {status}"
            ))),
        }
    }
}

fn matching_pids(name: &str) -> Vec<Pid> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, ProcessRefreshKind::new());
    let own = Pid::from_u32(std::process::id());
    system
        .processes()
        .values()
        .filter(|process| {
            process.pid() != own && process.name().eq_ignore_ascii_case(OsStr::new(name))
        })
        .map(|process| process.pid())
        .collect()
}

pub fn instances(name: &str) -> Vec<Instance> {
    let mut instances: Vec<_> = matching_pids(name)
        .into_iter()
        .map(|pid| Instance {
            pid,
            created: open(pid, PROCESS_QUERY_LIMITED_INFORMATION)
                .and_then(|handle| created_at(handle.as_raw_handle()))
                .ok(),
        })
        .collect();
    instances.sort_unstable_by_key(|instance| (instance.created.unwrap_or(u64::MAX), instance.pid));
    instances
}

fn open(pid: Pid, rights: u32) -> io::Result<OwnedHandle> {
    // SAFETY: The PID comes from the process list and the handle is not inherited.
    let handle = unsafe { OpenProcess(rights, 0, pid.as_u32()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned a newly owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn created_at(handle: HANDLE) -> io::Result<u64> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: The caller holds a live process handle and all outputs are writable.
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

pub fn terminate(name: &str) -> Result<Pid> {
    match matching_pids(name).as_slice() {
        [] => bail!("未找到进程 {name}"),
        [pid] => terminate_checked(name, *pid, None),
        _ => bail!("找到多个 {name} 实例，请在进程管理窗口选择要退出的 PID"),
    }
}

pub fn terminate_instance(name: &str, instance: Instance) -> Result<Pid> {
    let created = instance
        .created
        .context("无法确认进程身份，请刷新列表或检查进程权限")?;
    terminate_checked(name, instance.pid, Some(created))
}

fn terminate_checked(name: &str, pid: Pid, created: Option<u64>) -> Result<Pid> {
    ensure!(pid.as_u32() != std::process::id(), "无法结束当前应用");
    let owned = open(
        pid,
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
    )
    .with_context(|| format!("无法打开 {name}（PID {pid}）"))?;
    let handle = owned.as_raw_handle();
    if let Some(created) = created {
        ensure!(
            created_at(handle)? == created,
            "PID {pid} 已被重用，请刷新进程列表"
        );
    }

    // Check the same handle we will terminate in case the original PID was reused.
    let mut image = vec![0u16; 32768];
    let mut length = image.len() as u32;
    // SAFETY: The handle is live, and length describes the writable UTF-16 buffer.
    if unsafe { QueryFullProcessImageNameW(handle, 0, image.as_mut_ptr(), &mut length) } == 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("无法核对 {name}（PID {pid}）"));
    }
    let image_name = OsString::from_wide(&image[..length as usize]);
    ensure!(
        Path::new(&image_name)
            .file_name()
            .is_some_and(|image| image.eq_ignore_ascii_case(OsStr::new(name))),
        "PID {pid} 已变更，无法核对 {name}"
    );

    // SAFETY: The live handle identifies the verified target process.
    if unsafe { TerminateProcess(handle, 1) } == 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("无法结束 {name}（PID {pid}）"));
    }
    match unsafe { WaitForSingleObject(handle, 2500) } {
        WAIT_OBJECT_0 => Ok(pid),
        WAIT_TIMEOUT => bail!("已请求结束 {name}（PID {pid}），等待退出超时"),
        WAIT_FAILED => Err(io::Error::last_os_error()).context("等待进程退出失败"),
        status => bail!("等待进程退出返回未知状态 {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopens_a_running_process_by_pid_and_creation_time() -> Result<()> {
        let pid = Pid::from_u32(std::process::id());
        let handle = open(pid, MONITOR_RIGHTS)?;
        let created = created_at(handle.as_raw_handle())?;
        let mut client = LaunchedClient {
            pid,
            created: Some(created),
            handle: None,
            missing_from_list: false,
        };
        assert_eq!(client.poll([]), LaunchStatus::Running);
        assert_eq!(client.pid(), pid);
        assert!(client.handle.is_some());
        Ok(())
    }

    #[test]
    fn unavailable_handle_uses_two_consecutive_missing_snapshots() {
        let pid = Pid::from_u32(1234);
        let instance = Instance { pid, created: None };
        let mut client = LaunchedClient {
            pid,
            created: None,
            handle: None,
            missing_from_list: false,
        };
        assert_eq!(client.poll([instance]), LaunchStatus::Running);
        assert_eq!(client.poll([]), LaunchStatus::Running);
        assert_eq!(client.poll([instance]), LaunchStatus::Running);
        assert_eq!(client.poll([]), LaunchStatus::Running);
        assert_eq!(client.poll([]), LaunchStatus::Exited(None));
    }
}
