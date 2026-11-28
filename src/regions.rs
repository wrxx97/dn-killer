use std::ffi::c_void;
use std::io;
use std::net::IpAddr;
use std::ptr::{NonNull, null, null_mut};

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows_sys::w;

const MAX_XML_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct Region {
    pub name: String,
    login: Vec<(String, u16)>,
}

impl Region {
    pub fn is_reborn(&self) -> bool {
        self.name == "怀旧大区"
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
    let bytes = download().context("无法读取官方区服列表")?;
    let xml = std::str::from_utf8(&bytes).context("区服列表不是 UTF-8 数据")?;
    parse(xml)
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
        for local in group.children().filter(|node| node.has_tag_name("Local")) {
            let Some(name) = local.attribute("localName").map(str::trim) else {
                continue;
            };
            if name.is_empty() || name == "回忆大区" || local.attribute("open") == Some("0") {
                continue;
            }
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
                    name: name.into(),
                    login,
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

fn download() -> Result<Vec<u8>> {
    // SAFETY: Each API receives a live WinHTTP handle and valid static strings or local buffers.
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
        let connection = InternetHandle::new(WinHttpConnect(
            session.raw(),
            w!("lzg.jijiagames.com"),
            443,
            0,
        ))?;
        let request = InternetHandle::new(WinHttpOpenRequest(
            connection.raw(),
            w!("GET"),
            w!("/dn/Launcher/PatchConfigList.xml"),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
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
        ensure!(status == 200, "区服服务器返回 HTTP {status}");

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
                response.len() + read as usize <= MAX_XML_BYTES,
                "区服列表超过大小限制"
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
                <ChannelingList AreaShowName="正式服">
                    <Local localName="正式大区" open="1">
                        <Login addr="192.0.2.1" port="14301"/>
                        <Login addr="bad;argument" port="22222"/>
                        <Login addr="example.test" port="14302"/>
                    </Local>
                    <Local localName="回忆大区"><Login addr="192.0.2.8" port="14301"/></Local>
                    <Local localName="维护大区" open="0"><Login addr="192.0.2.9" port="14301"/></Local>
                </ChannelingList>
                <ChannelingList AreaShowName="怀旧服">
                    <Local localName="怀旧大区"><Login addr="198.51.100.1" port="14300"/></Local>
                </ChannelingList>
            </Document>"#,
        )?;
        assert_eq!(regions.len(), 2);
        assert!(!regions[0].is_reborn());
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
            regions[1].launch_arguments(),
            ["/ip:198.51.100.1", "/port:14300", "/Lver:2", "/use_packing"],
        );
        Ok(())
    }

    #[test]
    fn rejects_xml_without_a_valid_server() {
        assert!(parse("<html/>").is_err());
        assert!(parse("<Document/>").is_err());
    }
}
