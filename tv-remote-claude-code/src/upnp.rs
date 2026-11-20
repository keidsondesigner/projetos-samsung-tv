//! UPnP: descoberta das TVs (SSDP) e volume/mudo via RenderingControl.
//! A API de controle da Samsung só "aperta" VOL+/VOL−; o RenderingControl
//! permite ler e definir o nível exato (0–100) para o slider.

use anyhow::{Context, Result, anyhow, bail};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

const SSDP_ADDR: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);

#[derive(Clone, Debug, PartialEq)]
pub struct FoundTv {
    pub name: String,
    pub ip: String,
    pub location: String,
}

/// IPv4 locais utilizáveis (ignora loopback e link-local).
fn local_ipv4s() -> Vec<Ipv4Addr> {
    let probe = |dst: &str| -> Option<Ipv4Addr> {
        let s = UdpSocket::bind("0.0.0.0:0").ok()?;
        s.connect(dst).ok()?;
        match s.local_addr().ok()?.ip() {
            IpAddr::V4(v) if !v.is_loopback() && !v.is_link_local() => Some(v),
            _ => None,
        }
    };
    // a rota padrão já resolve o caso comum; o multicast cobre o resto
    let mut ips: Vec<Ipv4Addr> = [probe("192.168.0.1:9"), probe("10.0.0.1:9"), probe("239.255.255.250:1900")]
        .into_iter()
        .flatten()
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

/// Procura TVs Samsung (MediaRenderer) por alguns segundos.
pub fn discover(timeout: Duration) -> Vec<FoundTv> {
    let (tx, rx) = mpsc::channel::<String>();
    for ip in local_ipv4s() {
        let tx = tx.clone();
        thread::spawn(move || {
            let _ = search_on(ip, timeout, &tx);
        });
    }
    drop(tx);
    let mut seen = HashSet::new();
    let mut tvs = Vec::new();
    for location in rx {
        if !seen.insert(location.clone()) {
            continue;
        }
        if let Ok(Some(d)) = describe(&location) {
            if d.manufacturer.to_lowercase().contains("samsung") && !tvs.iter().any(|t: &FoundTv| t.ip == d.ip) {
                tvs.push(FoundTv { name: d.name, ip: d.ip, location });
            }
        }
    }
    tvs
}

fn search_on(ip: Ipv4Addr, timeout: Duration, tx: &Sender<String>) -> Result<()> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_multicast_if_v4(&ip)?;
    sock.set_multicast_ttl_v4(4)?;
    sock.bind(&SocketAddr::V4(SocketAddrV4::new(ip, 0)).into())?;
    let sock: UdpSocket = sock.into();
    sock.set_read_timeout(Some(Duration::from_millis(250)))?;
    for _ in 0..2 {
        let msg = "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\n\
                   ST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";
        sock.send_to(msg.as_bytes(), SSDP_ADDR)?;
        thread::sleep(Duration::from_millis(120));
    }
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            for line in String::from_utf8_lossy(&buf[..n]).lines() {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("location") {
                        let _ = tx.send(v.trim().to_string());
                    }
                }
            }
        }
    }
    Ok(())
}

struct Description {
    name: String,
    manufacturer: String,
    ip: String,
    rendering_control: Option<(String, String)>, // (controlURL absoluto, serviceType)
}

fn describe(location: &str) -> Result<Option<Description>> {
    let xml = ureq::get(location)
        .timeout(Duration::from_secs(3))
        .call()
        .map_err(|e| anyhow!("{e}"))?
        .into_string()?;
    let doc = roxmltree::Document::parse(&xml).context("XML inválido")?;
    let text_of = |name: &str| {
        doc.descendants()
            .find(|n| n.tag_name().name() == name)
            .and_then(|n| n.text())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let rendering_control = doc.descendants().filter(|n| n.tag_name().name() == "service").find_map(|svc| {
        let child = |name: &str| {
            svc.children().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).map(|s| s.trim().to_string())
        };
        let st = child("serviceType")?;
        st.contains(":RenderingControl:").then(|| (resolve_url(location, &child("controlURL").unwrap_or_default()), st))
    });
    let Some(ip) = host_of(location) else { return Ok(None) };
    Ok(Some(Description { name: text_of("friendlyName"), manufacturer: text_of("manufacturer"), ip, rendering_control }))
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

fn host_of(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let hostport = rest.split('/').next()?;
    Some(hostport.rsplit_once(':').map(|(h, _)| h).unwrap_or(hostport).to_string())
}

// ------------------------------------------------------------------ volume

fn soap(control_url: &str, service: &str, action: &str, args: &str) -> Result<String> {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:{action} xmlns:u=\"{service}\"><InstanceID>0</InstanceID><Channel>Master</Channel>{args}</u:{action}></s:Body></s:Envelope>"
    );
    match ureq::post(control_url)
        .timeout(Duration::from_secs(3))
        .set("Content-Type", "text/xml; charset=\"utf-8\"")
        .set("SOAPAction", &format!("\"{service}#{action}\""))
        .send_string(&body)
    {
        Ok(r) => Ok(r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, _)) => bail!("{action}: HTTP {code}"),
        Err(e) => bail!("{action}: {e}"),
    }
}

fn tag_value(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = xml[start..].find('<')? + start;
    Some(xml[start..end].trim().to_string())
}

#[derive(Debug, Clone)]
pub enum AudioCmd {
    /// Nova TV (IP); a thread procura o RenderingControl em :9197/dmr.
    SetTv(Option<String>),
    SetVolume(u32),
    SetMute(bool),
    /// Lê de novo agora (ex.: depois de VOL+ pelo teclado).
    Refresh,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AudioEvent {
    /// None = TV não expõe volume (ou está desligada).
    State { volume: Option<u32>, mute: Option<bool> },
}

/// Thread que mantém volume/mudo sincronizados com a TV.
pub fn spawn_audio(cmds: Receiver<AudioCmd>, events: Sender<AudioEvent>, wake: impl Fn() + Send + 'static) {
    thread::spawn(move || {
        let mut tv_ip: Option<String> = None;
        let mut rc: Option<(String, String)> = None;
        let mut last_lookup = Instant::now() - Duration::from_secs(60);
        let mut last_poll = Instant::now() - Duration::from_secs(60);
        let mut last_sent: Option<AudioEvent> = None;
        let mut pending_volume: Option<u32> = None;
        let mut pending_mute: Option<bool> = None;
        let send = |e: AudioEvent, last: &mut Option<AudioEvent>| {
            if last.as_ref() != Some(&e) {
                *last = Some(e.clone());
                let _ = events.send(e);
                wake();
            }
        };
        loop {
            match cmds.recv_timeout(Duration::from_millis(120)) {
                Ok(AudioCmd::SetTv(ip)) => {
                    if ip != tv_ip {
                        tv_ip = ip;
                        rc = None;
                        last_lookup = Instant::now() - Duration::from_secs(60);
                    }
                }
                Ok(AudioCmd::SetVolume(v)) => pending_volume = Some(v.min(100)),
                Ok(AudioCmd::SetMute(m)) => pending_mute = Some(m),
                Ok(AudioCmd::Refresh) => last_poll = Instant::now() - Duration::from_secs(60),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            // agrupa vários SetVolume do slider num só
            while let Ok(c) = cmds.try_recv() {
                match c {
                    AudioCmd::SetVolume(v) => pending_volume = Some(v.min(100)),
                    AudioCmd::SetMute(m) => pending_mute = Some(m),
                    AudioCmd::Refresh => last_poll = Instant::now() - Duration::from_secs(60),
                    AudioCmd::SetTv(ip) => {
                        if ip != tv_ip {
                            tv_ip = ip;
                            rc = None;
                        }
                    }
                }
            }

            if rc.is_none() {
                let Some(ip) = &tv_ip else { continue };
                if last_lookup.elapsed() < Duration::from_secs(8) {
                    continue;
                }
                last_lookup = Instant::now();
                rc = describe(&format!("http://{ip}:9197/dmr")).ok().flatten().and_then(|d| d.rendering_control);
                if rc.is_none() {
                    send(AudioEvent::State { volume: None, mute: None }, &mut last_sent);
                    continue;
                }
                last_poll = Instant::now() - Duration::from_secs(60);
            }
            let (url, st) = rc.clone().unwrap();

            let mut changed = false;
            if let Some(v) = pending_volume.take() {
                if soap(&url, &st, "SetVolume", &format!("<DesiredVolume>{v}</DesiredVolume>")).is_err() {
                    rc = None;
                    continue;
                }
                changed = true;
            }
            if let Some(m) = pending_mute.take() {
                let _ = soap(&url, &st, "SetMute", &format!("<DesiredMute>{}</DesiredMute>", m as u8));
                changed = true;
            }
            if changed || last_poll.elapsed() > Duration::from_millis(1500) {
                last_poll = Instant::now();
                let volume = soap(&url, &st, "GetVolume", "")
                    .ok()
                    .and_then(|x| tag_value(&x, "CurrentVolume"))
                    .and_then(|v| v.parse().ok());
                let mute = soap(&url, &st, "GetMute", "")
                    .ok()
                    .and_then(|x| tag_value(&x, "CurrentMute"))
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                if volume.is_none() {
                    rc = None; // TV saiu do ar: tenta localizar de novo depois
                }
                send(AudioEvent::State { volume, mute }, &mut last_sent);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tags_and_urls() {
        assert_eq!(tag_value("<a><CurrentVolume>17</CurrentVolume></a>", "CurrentVolume").as_deref(), Some("17"));
        assert_eq!(resolve_url("http://1.2.3.4:9197/dmr", "/upnp/control/RenderingControl1"),
            "http://1.2.3.4:9197/upnp/control/RenderingControl1");
        assert_eq!(host_of("http://192.168.15.5:9197/dmr").as_deref(), Some("192.168.15.5"));
    }
}
