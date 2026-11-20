//! Descoberta UPnP/SSDP de Media Renderers e controle via AVTransport (SOAP).

use anyhow::{Context, Result, anyhow, bail};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const SSDP_ADDR: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
const SEARCH_TARGETS: [&str; 2] =
    ["urn:schemas-upnp-org:device:MediaRenderer:1", "urn:schemas-upnp-org:service:AVTransport:1"];

#[derive(Clone, Debug)]
pub struct Renderer {
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    pub location: String,
    pub ip: IpAddr,
    pub control_url: String,
    pub service_type: String,
}

impl std::fmt::Display for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} — {} {} ({})", self.name, self.manufacturer, self.model, self.ip)
    }
}

/// IPv4 locais utilizáveis (ignora loopback e link-local).
pub fn local_ipv4s() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback() && !i.is_link_local())
        .filter_map(|i| match i.ip() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .collect()
}

/// IP local usado para alcançar `remote` (a interface certa mesmo com WSL/Hyper-V/VPN).
pub fn local_ip_towards(remote: IpAddr) -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect((remote, 9)).ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// Envia M-SEARCH por todas as interfaces e devolve os renderers que têm AVTransport.
pub fn discover(timeout: Duration) -> Vec<Renderer> {
    let (tx, rx) = mpsc::channel::<String>();
    for ip in local_ipv4s() {
        let tx = tx.clone();
        thread::spawn(move || {
            if let Err(e) = search_on(ip, timeout, &tx) {
                eprintln!("  (SSDP em {ip} falhou: {e})");
            }
        });
    }
    drop(tx);

    let mut seen = HashSet::new();
    let mut renderers = Vec::new();
    for location in rx {
        if !seen.insert(location.clone()) {
            continue;
        }
        match describe(&location) {
            Ok(Some(r)) => {
                if !renderers.iter().any(|x: &Renderer| x.control_url == r.control_url) {
                    renderers.push(r);
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("  (ignorando {location}: {e})"),
        }
    }
    renderers
}

fn search_on(ip: Ipv4Addr, timeout: Duration, tx: &mpsc::Sender<String>) -> Result<()> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_multicast_if_v4(&ip)?;
    sock.set_multicast_ttl_v4(4)?;
    sock.bind(&SocketAddr::V4(SocketAddrV4::new(ip, 0)).into())?;
    let sock: UdpSocket = sock.into();
    sock.set_read_timeout(Some(Duration::from_millis(250)))?;

    for round in 0..2 {
        for st in SEARCH_TARGETS {
            let msg = format!(
                "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\nUSER-AGENT: Windows/11 UPnP/1.1 dlna-mirror/0.1\r\n\r\n"
            );
            sock.send_to(msg.as_bytes(), SSDP_ADDR)?;
        }
        if round == 0 {
            thread::sleep(Duration::from_millis(150));
        }
    }

    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        match sock.recv_from(&mut buf) {
            Ok((n, _)) => {
                let text = String::from_utf8_lossy(&buf[..n]);
                for line in text.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("location") {
                            let _ = tx.send(v.trim().to_string());
                        }
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn http_get(url: &str) -> Result<String> {
    ureq::get(url)
        .timeout(Duration::from_secs(4))
        .call()
        .map_err(|e| anyhow!("{e}"))?
        .into_string()
        .context("resposta inválida")
}

/// Baixa a descrição do dispositivo e extrai o serviço AVTransport (None se não tiver).
pub fn describe(location: &str) -> Result<Option<Renderer>> {
    let xml = http_get(location)?;
    let doc = roxmltree::Document::parse(&xml).context("XML de descrição inválido")?;
    let text_of = |name: &str| {
        doc.descendants()
            .find(|n| n.tag_name().name() == name)
            .and_then(|n| n.text())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let url_base = text_of("URLBase");

    let service = doc.descendants().filter(|n| n.tag_name().name() == "service").find_map(|svc| {
        let child = |name: &str| {
            svc.children()
                .find(|c| c.tag_name().name() == name)
                .and_then(|c| c.text())
                .map(|s| s.trim().to_string())
        };
        let st = child("serviceType")?;
        st.contains(":AVTransport:").then(|| (st, child("controlURL").unwrap_or_default()))
    });
    let Some((service_type, control)) = service else { return Ok(None) };

    let base = if url_base.is_empty() { location } else { url_base.as_str() };
    let control_url = resolve_url(base, &control);
    let ip = host_of(location).ok_or_else(|| anyhow!("LOCATION sem host"))?;

    Ok(Some(Renderer {
        name: text_of("friendlyName"),
        manufacturer: text_of("manufacturer"),
        model: text_of("modelName"),
        location: location.to_string(),
        ip,
        control_url,
        service_type,
    }))
}

fn resolve_url(base: &str, rel: &str) -> String {
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    let after_scheme = base.find("://").map(|i| i + 3).unwrap_or(0);
    let origin_end = base[after_scheme..].find('/').map(|i| i + after_scheme).unwrap_or(base.len());
    if rel.starts_with('/') {
        format!("{}{}", &base[..origin_end], rel)
    } else {
        let dir_end = base.rfind('/').filter(|&i| i >= origin_end).map(|i| i + 1).unwrap_or(base.len());
        let dir = &base[..dir_end];
        if dir.ends_with('/') { format!("{dir}{rel}") } else { format!("{dir}/{rel}") }
    }
}

fn host_of(url: &str) -> Option<IpAddr> {
    let rest = url.split("://").nth(1)?;
    let hostport = rest.split('/').next()?;
    let host = hostport.rsplit_once(':').map(|(h, _)| h).unwrap_or(hostport);
    host.trim_matches(['[', ']']).parse().ok()
}

/// Escolhe o renderer: por IP/nome (`filter`), senão prefere Samsung.
pub fn pick(renderers: &[Renderer], filter: Option<&str>) -> Option<Renderer> {
    if let Some(f) = filter {
        let f = f.to_lowercase();
        return renderers
            .iter()
            .find(|r| r.ip.to_string() == f || r.name.to_lowercase().contains(&f) || r.model.to_lowercase().contains(&f))
            .cloned();
    }
    renderers
        .iter()
        .find(|r| r.manufacturer.to_lowercase().contains("samsung"))
        .or_else(|| renderers.first())
        .cloned()
}

/// Fallback quando o SSDP não acha nada: Samsung (Tizen) expõe o DMR em :9197/dmr.
pub fn probe_samsung(ip: &str) -> Result<Renderer> {
    let location = format!("http://{ip}:9197/dmr");
    describe(&location)?.ok_or_else(|| anyhow!("{location} não tem AVTransport"))
}

// ---------------------------------------------------------------- SOAP

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn soap(r: &Renderer, action: &str, args: &str) -> Result<String> {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:{action} xmlns:u=\"{st}\">{args}</u:{action}></s:Body></s:Envelope>",
        st = r.service_type
    );
    let res = ureq::post(&r.control_url)
        .timeout(Duration::from_secs(6))
        .set("Content-Type", "text/xml; charset=\"utf-8\"")
        .set("SOAPAction", &format!("\"{}#{action}\"", r.service_type))
        .send_string(&body);
    match res {
        Ok(resp) => Ok(resp.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            let detail = text
                .split("<errorDescription>")
                .nth(1)
                .and_then(|s| s.split('<').next())
                .unwrap_or("")
                .to_string();
            let code_upnp = text.split("<errorCode>").nth(1).and_then(|s| s.split('<').next()).unwrap_or("?");
            bail!("{action} recusado: HTTP {code}, UPnP {code_upnp} {detail}")
        }
        Err(e) => bail!("{action}: {e}"),
    }
}

pub fn set_uri(r: &Renderer, url: &str, mime: &str, title: &str) -> Result<()> {
    set_uri_with(r, url, mime, crate::server::DLNA_FEATURES, title)
}

pub fn set_uri_with(r: &Renderer, url: &str, mime: &str, features: &str, title: &str) -> Result<()> {
    let didl = format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns:sec=\"http://www.sec.co.kr/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\">\
         <dc:title>{}</dc:title>\
         <upnp:class>object.item.videoItem</upnp:class>\
         <res protocolInfo=\"http-get:*:{mime}:{}\">{}</res>\
         </item></DIDL-Lite>",
        xml_escape(title),
        features,
        xml_escape(url)
    );
    let args = format!(
        "<InstanceID>0</InstanceID><CurrentURI>{}</CurrentURI><CurrentURIMetaData>{}</CurrentURIMetaData>",
        xml_escape(url),
        xml_escape(&didl)
    );
    soap(r, "SetAVTransportURI", &args).map(|_| ())
}

pub fn play(r: &Renderer) -> Result<()> {
    soap(r, "Play", "<InstanceID>0</InstanceID><Speed>1</Speed>").map(|_| ())
}

pub fn stop(r: &Renderer) -> Result<()> {
    soap(r, "Stop", "<InstanceID>0</InstanceID>").map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(resolve_url("http://192.168.0.5:9197/dmr", "/upnp/control/AVTransport1"),
            "http://192.168.0.5:9197/upnp/control/AVTransport1");
        assert_eq!(resolve_url("http://10.0.0.2:1234/desc/dev.xml", "ctl/avt"), "http://10.0.0.2:1234/desc/ctl/avt");
        assert_eq!(resolve_url("http://10.0.0.2:1234", "ctl"), "http://10.0.0.2:1234/ctl");
        assert_eq!(host_of("http://192.168.0.5:9197/dmr"), Some("192.168.0.5".parse().unwrap()));
    }
}
