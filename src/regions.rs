use std::ffi::{OsStr, c_void};
use std::io;
use std::net::IpAddr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{NonNull, null, null_mut};

use anyhow::{Context, Result, bail, ensure};
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows_sys::w;

const PATCH_CONFIG_URL: &str = "https://lzg.jijiagames.com/dn/Launcher/PatchConfigList.xml";
const MAX_XML_BYTES: usize = 1024 * 1024;
const MAX_PATCH_INFO_BYTES: usize = 512 * 1024;

#[derive(Clone)]
pub struct Region {
    pub name: String,
    login: Vec<(String, u16)>,
    version_url: Option<String>,
    reborn: bool,
}

impl Region {
    pub fn is_reborn(&self) -> bool {
        self.reborn
    }

    pub fn fetch_latest_version(&self) -> Result<Option<u32>> {
        let Some(base) = &self.version_url else {
            return Ok(None);
        };
        let url = format!("{}/PatchInfoServer.cfg", base.trim_end_matches('/'));
        let bytes = download_url(&url, MAX_PATCH_INFO_BYTES)
            .with_context(|| format!("无法读取 {} 的版本信息", self.name))?;
        let text = String::from_utf8_lossy(&bytes);
        let version = parse_version_cfg(&text)
            .with_context(|| format!("{} 的版本信息格式无效", self.name))?;
        Ok(Some(version))
    }

    pub fn launch_arguments(&self) -> Vec<String> {
        let addresses = self
            .login
            .iter()
            .map(|(address, _)| address.as_str())
            .collect::<Vec<_>>();
        let ports = self
            .login
            .iter()
            .map(|(_, port)| port.to_string())
            .collect::<Vec<_>>();
        let mut arguments = vec![
            format!("/ip:{}", addresses.join(";")),
            format!("/port:{}", ports.join(";")),
            "/Lver:2".into(),
            "/use_packing".into(),
        ];
        if !self.is_reborn() {
            arguments.push("/bgfx".into());
        }
        arguments
    }
}

pub fn fetch() -> Result<Vec<Region>> {
    let bytes = download_url(PATCH_CONFIG_URL, MAX_XML_BYTES).context("无法读取官方区服列表")?;
    let xml = std::str::from_utf8(&bytes).context("区服列表不是 UTF-8 数据")?;
    parse(xml)
}

pub fn parse_version_cfg(text: &str) -> Option<u32> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if parts
            .next()
            .is_some_and(|key| key.eq_ignore_ascii_case("version"))
            && let Some(value) = parts.next()
            && let Ok(version) = value.parse::<u32>()
        {
            return Some(version);
        }
    }
    None
}

fn parse(xml: &str) -> Result<Vec<Region>> {
    let document = roxmltree::Document::parse(xml).context("区服列表 XML 无效")?;
    let root = document.root_element();
    ensure!(root.has_tag_name("Document"), "区服列表缺少 Document 节点");
    let mut regions = Vec::new();
    for group in root
        .children()
        .filter(|node| node.has_tag_name("ChannelingList"))
    {
        let group_is_reborn = group.attribute("AreaType") == Some("2")
            || group.attribute("AreaShowName") == Some("怀旧服");
        for local in group.children().filter(|node| node.has_tag_name("Local")) {
            let Some(name) = local.attribute("localName").map(str::trim) else {
                continue;
            };
            if name.is_empty() || name == "回忆大区" || local.attribute("open") == Some("0") {
                continue;
            }
            let version_url = local
                .children()
                .find(|node| node.has_tag_name("Version"))
                .and_then(|node| node.attribute("addr"))
                .map(str::trim)
                .filter(|addr| parse_http_url(addr).is_ok())
                .map(ToOwned::to_owned);
            let login: Vec<_> = local
                .children()
                .filter(|node| node.has_tag_name("Login"))
                .filter_map(|node| {
                    let address = node.attribute("addr")?.trim();
                    let port = node.attribute("port")?.parse::<u16>().ok()?;
                    (port != 0 && valid_host(address)).then(|| (address.to_owned(), port))
                })
                .collect();
            if !login.is_empty() {
                regions.push(Region {
                    reborn: group_is_reborn || name == "怀旧大区",
                    name: name.into(),
                    login,
                    version_url,
                });
            }
        }
    }
    ensure!(!regions.is_empty(), "区服列表中没有可启动的区服");
    Ok(regions)
}

fn valid_host(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
        || (!host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && label
                        .as_bytes()
                        .last()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }))
}

struct InternetHandle(NonNull<c_void>);

impl InternetHandle {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        NonNull::new(handle)
            .map(Self)
            .ok_or_else(io::Error::last_os_error)
    }

    fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for InternetHandle {
    fn drop(&mut self) {
        // SAFETY: This guard owns the WinHTTP handle.
        unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUrl<'a> {
    secure: bool,
    host: &'a str,
    port: u16,
    path: &'a str,
}

fn parse_http_url(url: &str) -> Result<ParsedUrl<'_>> {
    let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        bail!("不支持的更新地址协议：{url}");
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().context("更新地址端口无效")?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    ensure!(port != 0 && valid_host(host), "更新地址主机名无效：{host}");
    Ok(ParsedUrl {
        secure,
        host,
        port,
        path,
    })
}

fn download_url(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let parsed = parse_http_url(url)?;
    let host: Vec<u16> = OsStr::new(parsed.host).encode_wide().chain([0]).collect();
    let path: Vec<u16> = OsStr::new(parsed.path).encode_wide().chain([0]).collect();
    let flags = if parsed.secure {
        WINHTTP_FLAG_SECURE
    } else {
        0
    };
    // SAFETY: Each API receives a live WinHTTP handle and valid NUL-terminated UTF-16 strings
    // or writable local buffers.
    unsafe {
        let session = InternetHandle::new(WinHttpOpen(
            w!("DN Killer"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        check(WinHttpSetTimeouts(
            session.raw(),
            8_000,
            8_000,
            8_000,
            8_000,
        ))?;
        let connection =
            InternetHandle::new(WinHttpConnect(session.raw(), host.as_ptr(), parsed.port, 0))?;
        let request = InternetHandle::new(WinHttpOpenRequest(
            connection.raw(),
            w!("GET"),
            path.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        ))?;
        check(WinHttpSendRequest(
            request.raw(),
            null(),
            0,
            null(),
            0,
            0,
            0,
        ))?;
        check(WinHttpReceiveResponse(request.raw(), null_mut()))?;
        let mut status = 0u32;
        let mut status_len = size_of::<u32>() as u32;
        check(WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut status_len,
            null_mut(),
        ))?;
        ensure!(status == 200, "服务器返回 HTTP {status}");

        let mut response = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut read = 0;
            check(WinHttpReadData(
                request.raw(),
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            ))?;
            if read == 0 {
                return Ok(response);
            }
            ensure!(
                response.len() + read as usize <= max_bytes,
                "服务器返回内容超过大小限制"
            );
            response.extend_from_slice(&chunk[..read as usize]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dstarter_arguments_in_login_order() -> Result<()> {
        let regions = parse(
            r#"
            <Document>
                <ChannelingList AreaShowName="正式服" AreaType="1">
                    <Local localName="正式大区" open="1">
                        <Version addr="https://lzg.jijiagames.com/dn/patchinfo/Public/"/>
                        <Login addr="192.0.2.1" port="14301"/>
                        <Login addr="bad;argument" port="22222"/>
                        <Login addr="example.test" port="14302"/>
                    </Local>
                    <Local localName="回忆大区"><Login addr="192.0.2.8" port="14301"/></Local>
                    <Local localName="维护大区" open="0"><Login addr="192.0.2.9" port="14301"/></Local>
                </ChannelingList>
                <ChannelingList AreaShowName="怀旧服" AreaType="2">
                    <Local localName="怀旧大区">
                        <Version addr="https://lzg.jijiagames.com/dnr/PatchInfoServer/"/>
                        <Login addr="198.51.100.1" port="14300"/>
                    </Local>
                </ChannelingList>
            </Document>"#,
        )?;
        assert_eq!(regions.len(), 2);
        assert!(!regions[0].is_reborn());
        assert_eq!(
            regions[0].version_url.as_deref(),
            Some("https://lzg.jijiagames.com/dn/patchinfo/Public/")
        );
        assert_eq!(
            regions[0].launch_arguments(),
            [
                "/ip:192.0.2.1;example.test",
                "/port:14301;14302",
                "/Lver:2",
                "/use_packing",
                "/bgfx"
            ],
        );
        assert!(regions[1].is_reborn());
        assert_eq!(
            regions[1].version_url.as_deref(),
            Some("https://lzg.jijiagames.com/dnr/PatchInfoServer/")
        );
        assert_eq!(
            regions[1].launch_arguments(),
            ["/ip:198.51.100.1", "/port:14300", "/Lver:2", "/use_packing"],
        );
        Ok(())
    }

    #[test]
    fn parses_local_and_remote_version_configs() {
        assert_eq!(parse_version_cfg("Version 731\r\n"), Some(731));
        assert_eq!(
            parse_version_cfg("version 687\r\nbaseversion 21\r\njumpversion 660\r\n"),
            Some(687)
        );
        assert_eq!(parse_version_cfg("baseversion 21\r\n"), None);
    }

    #[test]
    fn rejects_xml_without_a_valid_server() {
        assert!(parse("<html/>").is_err());
        assert!(parse("<Document/>").is_err());
    }
}
