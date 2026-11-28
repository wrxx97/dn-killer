use std::ffi::{OsStr, OsString};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, RPC_E_CHANGED_MODE};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};
use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_sys::w;

use crate::regions::Region;

pub const EXECUTABLE: &str = "DragonNest_x64.exe";
pub const REBORN_EXECUTABLE: &str = "dragonnest_reborn.exe";
pub const CLIENT_EXECUTABLES: [&str; 2] = [EXECUTABLE, REBORN_EXECUTABLE];
const LAUNCHER: &str = "DNLauncher.exe";
const VERSION_FILE: &str = "Version.cfg";

pub fn is_client_executable(name: &str) -> bool {
    CLIENT_EXECUTABLES
        .iter()
        .any(|client| name.eq_ignore_ascii_case(client))
}

pub fn discover() -> Option<PathBuf> {
    for view in [RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY] {
        for key in [
            w!(r"SOFTWARE\SHENGQUGAMES\DN"),
            w!(r"SOFTWARE\上海数龙科技有限公司\DragonNest"),
        ] {
            let mut buffer = vec![0u16; 32768];
            let mut bytes = (buffer.len() * size_of::<u16>()) as u32;
            // SAFETY: The key and value names are NUL-terminated and the buffer is writable.
            let status = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    key,
                    w!("Path"),
                    view | RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if status == ERROR_SUCCESS {
                let length = buffer.iter().position(|&unit| unit == 0)?;
                let path = PathBuf::from(OsString::from_wide(&buffer[..length])).join(EXECUTABLE);
                if let Ok(path) = validate_client(&path) {
                    return Some(path);
                }
            }
        }
    }
    None
}

pub fn validate_client(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute()
            && path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(OsStr::new(EXECUTABLE))),
        "请选择 {EXECUTABLE} 的完整路径"
    );
    ensure!(path.is_file(), "找不到客户端文件 {}", path.display());
    Ok(path.to_path_buf())
}

pub fn local_version(path: &Path, region: &Region) -> Option<u32> {
    let directory = path.parent()?;
    let version_dir = if region.is_reborn() {
        directory.join("Reborn")
    } else {
        directory.to_path_buf()
    };
    let text = std::fs::read_to_string(version_dir.join(VERSION_FILE)).ok()?;
    crate::regions::parse_version_cfg(&text)
}

pub fn check_update(path: &Path, region: &Region) -> Result<Option<(Option<u32>, u32)>> {
    let Some(remote) = region.fetch_latest_version()? else {
        return Ok(None);
    };
    let local = local_version(path, region);
    Ok((local != Some(remote)).then_some((local, remote)))
}

pub fn launch(path: &Path, region: &Region) -> Result<Child> {
    let client = validate_client(path)?;
    let directory = client.parent().context("客户端路径没有安装目录")?;
    let executable = if region.is_reborn() {
        directory.join("Reborn").join(REBORN_EXECUTABLE)
    } else {
        client.clone()
    };
    ensure!(
        executable.is_file(),
        "找不到该区服的客户端 {}",
        executable.display()
    );
    Command::new(&executable)
        .args(region.launch_arguments())
        .current_dir(directory)
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .with_context(|| format!("无法启动 {}", executable.display()))
}

pub fn launch_official(client: &Path) -> Result<()> {
    let launcher = validate_client(client)?.with_file_name(LAUNCHER);
    ensure!(
        launcher.is_file(),
        "客户端目录中找不到官方启动器 {LAUNCHER}"
    );
    let directory = launcher.parent().context("启动器路径没有安装目录")?;
    let launcher: Vec<u16> = launcher.as_os_str().encode_wide().chain([0]).collect();
    let directory: Vec<u16> = directory.as_os_str().encode_wide().chain([0]).collect();
    let mut operation = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: launcher.as_ptr(),
        lpDirectory: directory.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };

    // SAFETY: COM is initialized on this calling thread. The shell receives
    // NUL-terminated strings and a writable structure valid for the duration of the call.
    unsafe {
        let apartment = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        if apartment < 0 && apartment != RPC_E_CHANGED_MODE {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                apartment,
            )))
            .context("无法初始化 Windows 启动器接口");
        }
        let result = if ShellExecuteExW(&mut operation) == 0 {
            Err(std::io::Error::last_os_error()).context("无法打开官方启动器")
        } else {
            Ok(())
        };
        if apartment >= 0 {
            CoUninitialize();
        }
        result
    }
}
