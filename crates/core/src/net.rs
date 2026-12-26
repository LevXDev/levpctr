//! Direct Internet connectivity: Pure-Rust UPnP IGD auto-port-forwarding, Tailscale/Mesh IP detection, & LAN IP.
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

#[derive(Debug, Clone, Default)]
pub struct NetworkInfo {
    pub lan_ip: String,
    pub mesh_ip: Option<String>, // Tailscale (100.64.0.0/10) or ZeroTier direct P2P mesh
    pub public_ip: Option<String>,
    pub upnp_mapped: bool,
}

pub fn local_lan_ip() -> String {
    for target in ["1.1.1.1:80", "192.168.1.1:80", "10.0.0.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(target).is_ok()
            && let Ok(SocketAddr::V4(v4)) = sock.local_addr()
            && !v4.ip().is_loopback()
            && *v4.ip() != Ipv4Addr::UNSPECIFIED
        {
            return v4.ip().to_string();
        }
    }
    String::from("127.0.0.1")
}

/// Detects an active Tailscale (`100.64.0.0/10`) or ZeroTier/VPN mesh IPv4 on Windows.
pub fn detect_mesh_ip() -> Option<String> {
    unsafe {
        let mut buf_len = 16 * 1024u32;
        let mut buf = vec![0u8; buf_len as usize];
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let rc = GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(buf.as_mut_ptr().cast()), &mut buf_len);
        if rc != 0 {
            return None;
        }
        let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !cur.is_null() {
            let adapter = &*cur;
            let mut ua = adapter.FirstUnicastAddress;
            while !ua.is_null() {
                let sa = (*ua).Address.lpSockaddr;
                if !sa.is_null() && (*sa).sa_family == AF_INET {
                    let sin = &*(sa.cast::<SOCKADDR_IN>());
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                    let [a, b, _, _] = ip.octets();
                    // RFC 6598 CGNAT range used by Tailscale (100.64.0.0 - 100.127.255.255)
                    if a == 100 && (64..=127).contains(&b) {
                        return Some(ip.to_string());
                    }
                }
                ua = (*ua).Next;
            }
            cur = adapter.Next;
        }
        None
    }
}

/// Attempts pure-Rust UPnP IGD port mapping on the home router and returns `(mapped, external_ip)`.
pub fn upnp_map_port(lan_ip: &str, port: u16) -> (bool, Option<String>) {
    let Some(location) = discover_igd_location() else {
        return (false, None);
    };
    let Some((host_port, path)) = parse_http_url(&location) else {
        return (false, None);
    };
    let Some(desc_xml) = http_get(&host_port, &path) else {
        return (false, None);
    };
    let Some((service_type, control_path)) = extract_wan_control(&desc_xml) else {
        return (false, None);
    };

    let add_body = format!(
        "<?xml version=\"1.0\"?>\
<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
<s:Body><u:AddPortMapping xmlns:u=\"{service_type}\">\
<NewRemoteHost></NewRemoteHost>\
<NewExternalPort>{port}</NewExternalPort>\
<NewProtocol>TCP</NewProtocol>\
<NewInternalPort>{port}</NewInternalPort>\
<NewInternalClient>{lan_ip}</NewInternalClient>\
<NewEnabled>1</NewEnabled>\
<NewPortMappingDescription>LevPCTR Remote Desktop</NewPortMappingDescription>\
<NewLeaseDuration>0</NewLeaseDuration>\
</u:AddPortMapping></s:Body></s:Envelope>"
    );
    let mapped = soap_post(&host_port, &control_path, &service_type, "AddPortMapping", &add_body)
        .is_some_and(|r| r.contains("200 OK"));

    let ip_body = format!(
        "<?xml version=\"1.0\"?>\
<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
<s:Body><u:GetExternalIPAddress xmlns:u=\"{service_type}\"/></s:Body></s:Envelope>"
    );
    let ext_ip = soap_post(&host_port, &control_path, &service_type, "GetExternalIPAddress", &ip_body)
        .and_then(|r| extract_xml_tag(&r, "NewExternalIPAddress"))
        .filter(|ip| !ip.is_empty() && ip != "0.0.0.0");

    (mapped, ext_ip)
}

pub fn probe_network(port: u16, enable_upnp: bool) -> NetworkInfo {
    let lan_ip = local_lan_ip();
    let mesh_ip = detect_mesh_ip();
    let (upnp_mapped, mut public_ip) = if enable_upnp { upnp_map_port(&lan_ip, port) } else { (false, None) };
    if public_ip.is_none() {
        public_ip = fetch_public_ip_fallback();
    }
    NetworkInfo { lan_ip, mesh_ip, public_ip, upnp_mapped }
}

fn fetch_public_ip_fallback() -> Option<String> {
    let resp = http_get("api.ipify.org:80", "/")?;
    let body = resp.split("\r\n\r\n").nth(1)?.trim();
    if body.parse::<Ipv4Addr>().is_ok() { Some(body.to_owned()) } else { None }
}

fn discover_igd_location() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(900)));
    for st in [
        "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
        "urn:schemas-upnp-org:service:WANIPConnection:1",
        "urn:schemas-upnp-org:service:WANPPPConnection:1",
    ] {
        let req = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {st}\r\n\r\n"
        );
        let _ = sock.send_to(req.as_bytes(), "239.255.255.250:1900");
        let mut buf = [0u8; 2048];
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            let text = String::from_utf8_lossy(&buf[..n]);
            for line in text.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("LOCATION")
                {
                    return Some(v.trim().to_owned());
                }
            }
        }
    }
    None
}

fn parse_http_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host_port = if host.contains(':') { host.to_owned() } else { format!("{host}:80") };
    Some((host_port, path.to_owned()))
}

fn http_get(host_port: &str, path: &str) -> Option<String> {
    let addr: SocketAddr = std::net::ToSocketAddrs::to_socket_addrs(host_port).ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(1200)).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let host_hdr = host_port.split(':').next().unwrap_or(host_port);
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).ok()?;
    let mut out = Vec::new();
    let _ = s.take(128 * 1024).read_to_end(&mut out);
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn soap_post(host_port: &str, path: &str, service_type: &str, action: &str, body: &str) -> Option<String> {
    let addr: SocketAddr = std::net::ToSocketAddrs::to_socket_addrs(host_port).ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(1200)).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\n\
         Content-Length: {}\r\nSOAPACTION: \"{service_type}#{action}\"\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut out = Vec::new();
    let _ = s.take(32 * 1024).read_to_end(&mut out);
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn extract_wan_control(xml: &str) -> Option<(String, String)> {
    for target in [
        "urn:schemas-upnp-org:service:WANIPConnection:1",
        "urn:schemas-upnp-org:service:WANIPConnection:2",
        "urn:schemas-upnp-org:service:WANPPPConnection:1",
    ] {
        if let Some(pos) = xml.find(target) {
            let tail = &xml[pos..];
            if let Some(ctrl) = extract_xml_tag(tail, "controlURL") {
                let path = if ctrl.starts_with('/') { ctrl } else { format!("/{ctrl}") };
                return Some((target.to_owned(), path));
            }
        }
    }
    None
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml[start..start + end].trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_upnp_xml_and_url() {
        let xml = "<service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/ctl/IPConn</controlURL></service>";
        let (st, ctrl) = extract_wan_control(xml).unwrap();
        assert_eq!(st, "urn:schemas-upnp-org:service:WANIPConnection:1");
        assert_eq!(ctrl, "/ctl/IPConn");
        assert_eq!(parse_http_url("http://192.168.1.1:5000/rootDesc.xml").unwrap(), (String::from("192.168.1.1:5000"), String::from("/rootDesc.xml")));
    }
}
