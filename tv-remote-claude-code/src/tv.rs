//! Cliente da API de controle remoto das TVs Samsung Tizen (2016+), que é a
//! mesma usada pelo app SmartThings:
//!
//!   wss://IP:8002/api/v2/channels/samsung.remote.control?name=<base64>&token=<token>
//!
//! Na primeira conexão a TV mostra "Permitir este dispositivo?"; ao aceitar,
//! responde `ms.channel.connect` com `data.token`, que guardamos para as próximas.
//! Também usa a REST em http://IP:8001/api/v2/ (nome, MAC, estado) e
//! Wake-on-LAN para ligar a TV quando ela está desligada.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const CLIENT_NAME: &str = "Controle do PC";
const WS_PORT: u16 = 8002;
const REST_PORT: u16 = 8001;

/// Comandos que a interface manda para a thread da TV.
#[derive(Debug, Clone)]
pub enum Cmd {
    /// Aperta e solta uma tecla do controle (ex.: "KEY_HOME").
    Key(&'static str),
    /// Envia texto para o campo de digitação aberto na TV.
    Text(String),
    /// Fecha/confirma o teclado da TV.
    TextEnd,
    /// Abre um app pelo id (app_type 2 = DEEP_LINK, 4 = NATIVE_LAUNCH).
    Launch { id: String, app_type: i64 },
    /// Pede de novo a lista de apps instalados.
    RefreshApps,
    /// Liga (Wake-on-LAN) ou desliga (KEY_POWER).
    Power,
    /// Troca de TV ou atualiza IP/MAC/token.
    SetTarget(Target),
    /// Esquece o token e pede permissão de novo na TV.
    Repair,
    Quit,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Target {
    pub ip: String,
    pub mac: Option<String>,
    pub token: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Nenhuma TV configurada ainda.
    NoTarget,
    Connecting,
    /// A TV está mostrando "Permitir?" — o usuário precisa aceitar com o controle físico.
    AwaitingApproval,
    Connected,
    /// O usuário recusou na TV.
    Denied,
    /// Mandamos Wake-on-LAN e estamos esperando a TV subir.
    WakingUp,
    /// TV desligada/fora da rede (mensagem amigável).
    Offline(String),
}

#[derive(Debug, Clone, Default)]
pub struct DeviceInfo {
    pub name: String,
    pub model: String,
    pub mac: Option<String>,
    pub power_state: Option<String>,
    pub token_auth: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub id: String,
    pub name: String,
    pub app_type: i64,
}

#[derive(Debug, Clone)]
pub enum Event {
    Status(Status),
    Info(DeviceInfo),
    /// Token novo recebido (salvar na configuração).
    Token(String),
    Apps(Vec<App>),
    /// A TV abriu (true) ou fechou (false) o teclado na tela.
    Ime(bool),
    /// Mensagem curta de erro/aviso para o rodapé.
    Notice(String),
}

/// Inicia a thread que mantém a conexão com a TV.
pub fn spawn(target: Option<Target>, cmds: Receiver<Cmd>, events: Sender<Event>, wake: impl Fn() + Send + 'static) {
    thread::spawn(move || {
        let mut worker = Worker { target, cmds, events, wake: Box::new(wake), waking_until: None, text_started: false };
        worker.run();
    });
}

struct Worker {
    target: Option<Target>,
    cmds: Receiver<Cmd>,
    events: Sender<Event>,
    /// Acorda a interface para redesenhar quando chega um evento.
    wake: Box<dyn Fn() + Send>,
    waking_until: Option<Instant>,
    text_started: bool,
}

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

enum Flow {
    Continue,
    Reconnect,
    Quit,
}

impl Worker {
    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
        (self.wake)();
    }

    fn status(&self, s: Status) {
        self.emit(Event::Status(s));
    }

    fn run(&mut self) {
        let mut next_attempt = Instant::now();
        let mut last_status = None;
        loop {
            // ------------------------------------------------ desconectado
            match self.handle_offline_cmds() {
                Flow::Quit => return,
                Flow::Reconnect => next_attempt = Instant::now(),
                Flow::Continue => {}
            }
            let Some(target) = self.target.clone() else {
                if last_status != Some(Status::NoTarget) {
                    self.status(Status::NoTarget);
                    last_status = Some(Status::NoTarget);
                }
                thread::sleep(Duration::from_millis(100));
                continue;
            };
            if Instant::now() < next_attempt {
                thread::sleep(Duration::from_millis(80));
                continue;
            }
            let waking = self.waking_until.is_some_and(|t| Instant::now() < t);
            if !waking {
                self.waking_until = None;
                self.status(Status::Connecting);
            }

            // REST: confirma que a TV está na rede e pega nome/MAC
            match rest_info(&target.ip) {
                Ok(info) => {
                    if let Some(mac) = info.mac.clone().filter(|m| target.mac.as_ref() != Some(m)) {
                        if let Some(t) = self.target.as_mut() {
                            t.mac = Some(mac);
                        }
                    }
                    self.emit(Event::Info(info));
                }
                Err(_) => {
                    let s = if waking { Status::WakingUp } else { Status::Offline("TV desligada ou fora da rede".into()) };
                    last_status = Some(s.clone());
                    self.status(s);
                    next_attempt = Instant::now() + Duration::from_millis(if waking { 1000 } else { 3000 });
                    continue;
                }
            }

            // WebSocket + pareamento
            let target = self.target.clone().unwrap();
            match self.connect(&target) {
                Ok(Some(mut ws)) => {
                    self.waking_until = None;
                    self.text_started = false;
                    self.status(Status::Connected);
                    last_status = Some(Status::Connected);
                    let flow = self.connected_loop(&mut ws);
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    match flow {
                        Flow::Quit => return,
                        Flow::Reconnect => next_attempt = Instant::now(),
                        Flow::Continue => {
                            // conexão caiu (TV desligada pelo KEY_POWER, Wi-Fi...)
                            let s = Status::Offline("Conexão com a TV perdida".into());
                            self.status(s.clone());
                            last_status = Some(s);
                            next_attempt = Instant::now() + Duration::from_secs(2);
                        }
                    }
                }
                Ok(None) => {
                    // abortado por comando (troca de TV / sair) — o loop trata
                    next_attempt = Instant::now();
                }
                Err(ConnectError::Denied) => {
                    self.status(Status::Denied);
                    last_status = Some(Status::Denied);
                    // não insiste: espera o usuário pedir de novo (Repair)
                    next_attempt = Instant::now() + Duration::from_secs(3600);
                }
                Err(ConnectError::Other(e)) => {
                    let s = Status::Offline(e);
                    self.status(s.clone());
                    last_status = Some(s);
                    next_attempt = Instant::now() + Duration::from_secs(4);
                }
            }
        }
    }

    /// Comandos aceitos sem conexão: troca de alvo, ligar (WoL), sair.
    fn handle_offline_cmds(&mut self) -> Flow {
        let mut flow = Flow::Continue;
        loop {
            match self.cmds.try_recv() {
                Ok(Cmd::Quit) | Err(TryRecvError::Disconnected) => return Flow::Quit,
                Ok(Cmd::SetTarget(t)) => {
                    self.target = Some(t);
                    flow = Flow::Reconnect;
                }
                Ok(Cmd::Repair) => {
                    if let Some(t) = self.target.as_mut() {
                        t.token = None;
                    }
                    flow = Flow::Reconnect;
                }
                Ok(Cmd::Power) => {
                    match self.target.as_ref().and_then(|t| t.mac.clone().map(|m| (t.ip.clone(), m))) {
                        Some((ip, mac)) => match wake_on_lan(&mac, &ip) {
                            Ok(()) => {
                                self.waking_until = Some(Instant::now() + Duration::from_secs(40));
                                self.status(Status::WakingUp);
                                flow = Flow::Reconnect;
                            }
                            Err(e) => self.emit(Event::Notice(format!("Wake-on-LAN falhou: {e}"))),
                        },
                        None => self.emit(Event::Notice(
                            "Ainda não sei o MAC da TV: ligue-a uma vez pelo controle físico".into(),
                        )),
                    }
                }
                Ok(_) => {} // teclas sem conexão são descartadas
                Err(TryRecvError::Empty) => return flow,
            }
        }
    }

    fn connect(&mut self, target: &Target) -> std::result::Result<Option<Ws>, ConnectError> {
        let addr: SocketAddr = (target.ip.as_str(), WS_PORT)
            .to_socket_addrs()
            .map_err(|e| ConnectError::Other(format!("IP inválido: {e}")))?
            .next()
            .ok_or_else(|| ConnectError::Other("IP inválido".into()))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
            .map_err(|_| ConnectError::Other("A TV não aceitou a conexão (porta 8002)".into()))?;
        tcp.set_nodelay(true).ok();
        tcp.set_read_timeout(Some(Duration::from_millis(250))).ok();
        tcp.set_write_timeout(Some(Duration::from_secs(5))).ok();

        let mut url = format!(
            "wss://{}:{WS_PORT}/api/v2/channels/samsung.remote.control?name={}",
            target.ip,
            B64.encode(CLIENT_NAME)
        );
        if let Some(tok) = &target.token {
            url.push_str("&token=");
            url.push_str(tok);
        }
        // A TV usa certificado autoassinado: não há como validar.
        let tls = native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .use_sni(false)
            .build()
            .map_err(|e| ConnectError::Other(format!("TLS: {e}")))?;
        let (mut ws, _) = handshake_retrying(url, tcp, tls)?;

        // Primeiro evento: connect (com token) / unauthorized / timeOut.
        let started = Instant::now();
        let mut announced = false;
        loop {
            match self.handle_offline_cmds() {
                Flow::Quit => {
                    let _ = self.events.send(Event::Status(Status::NoTarget));
                    let _ = ws.close(None);
                    return Ok(None);
                }
                Flow::Reconnect => {
                    let _ = ws.close(None);
                    return Ok(None);
                }
                Flow::Continue => {}
            }
            if !announced && started.elapsed() > Duration::from_millis(1200) {
                announced = true;
                self.status(Status::AwaitingApproval);
            }
            if started.elapsed() > Duration::from_secs(60) {
                return Err(ConnectError::Other("A TV não respondeu ao pedido de permissão".into()));
            }
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                    match v["event"].as_str().unwrap_or("") {
                        "ms.channel.connect" => {
                            if let Some(tok) = v["data"]["token"].as_str().map(str::to_string) {
                                if target.token.as_deref() != Some(tok.as_str()) {
                                    if let Some(t) = self.target.as_mut() {
                                        t.token = Some(tok.clone());
                                    }
                                    self.emit(Event::Token(tok));
                                }
                            }
                            return Ok(Some(ws));
                        }
                        "ms.channel.unauthorized" => return Err(ConnectError::Denied),
                        "ms.channel.timeOut" => {
                            return Err(ConnectError::Other("Ninguém respondeu ao pedido na TV".into()));
                        }
                        _ => {} // ed.edenTV.update, ms.voiceApp.hide... ignorados
                    }
                }
                Ok(Message::Close(_)) => return Err(ConnectError::Other("A TV fechou a conexão".into())),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(ConnectError::Other(format!("Conexão recusada pela TV: {e}"))),
            }
        }
    }

    fn connected_loop(&mut self, ws: &mut Ws) -> Flow {
        if let MaybeTlsStream::NativeTls(s) = ws.get_mut() {
            s.get_ref().set_read_timeout(Some(Duration::from_millis(30))).ok();
        }
        let _ = send_json(ws, &apps_request());
        let mut last_ping = Instant::now();
        loop {
            // envia comandos pendentes
            loop {
                let cmd = match self.cmds.try_recv() {
                    Ok(c) => c,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Flow::Quit,
                };
                let msg = match cmd {
                    Cmd::Quit => return Flow::Quit,
                    Cmd::SetTarget(t) => {
                        let same = self.target.as_ref().is_some_and(|c| c.ip == t.ip && c.token == t.token);
                        self.target = Some(t);
                        if same {
                            continue;
                        }
                        return Flow::Reconnect;
                    }
                    Cmd::Repair => {
                        if let Some(t) = self.target.as_mut() {
                            t.token = None;
                        }
                        return Flow::Reconnect;
                    }
                    Cmd::Power => Some(key_msg("KEY_POWER")),
                    Cmd::Key(k) => Some(key_msg(k)),
                    Cmd::RefreshApps => Some(apps_request()),
                    Cmd::Launch { id, app_type } => Some(launch_msg(&id, app_type)),
                    Cmd::Text(text) => {
                        if !self.text_started {
                            self.text_started = true;
                            let _ = send_json(ws, &json!({
                                "method": "ms.channel.emit",
                                "params": { "event": "custom.remote.textReceived", "to": "broadcast" }
                            }));
                        }
                        Some(json!({
                            "method": "ms.remote.control",
                            "params": {
                                "Cmd": B64.encode(text.as_bytes()),
                                "DataOfCmd": "base64",
                                "TypeOfRemote": "SendInputString"
                            }
                        }))
                    }
                    Cmd::TextEnd => Some(json!({
                        "method": "ms.remote.control",
                        "params": { "TypeOfRemote": "SendInputEnd" }
                    })),
                };
                if let Some(m) = msg {
                    if send_json(ws, &m).is_err() {
                        return Flow::Continue;
                    }
                }
            }

            // mantém a conexão viva / detecta queda
            if last_ping.elapsed() > Duration::from_secs(15) {
                last_ping = Instant::now();
                if ws.send(Message::Ping(Vec::new().into())).is_err() {
                    return Flow::Continue;
                }
            }

            // eventos da TV
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                    match v["event"].as_str().unwrap_or("") {
                        "ed.installedApp.get" => {
                            let apps = parse_apps(&v);
                            if !apps.is_empty() {
                                self.emit(Event::Apps(apps));
                            }
                        }
                        "ms.remote.imeStart" => {
                            self.text_started = false;
                            self.emit(Event::Ime(true));
                        }
                        "ms.remote.imeEnd" | "ms.remote.imeDone" => {
                            self.text_started = false;
                            self.emit(Event::Ime(false));
                        }
                        "ms.error" => {
                            let msg = v["data"]["message"].as_str().unwrap_or("comando recusado pela TV");
                            self.emit(Event::Notice(format!("TV: {msg}")));
                        }
                        _ => {}
                    }
                }
                Ok(Message::Close(_)) => return Flow::Continue,
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    // nada chegou: aproveita para enviar o que estiver pendente
                    let _ = ws.flush();
                }
                Err(_) => return Flow::Continue,
            }
        }
    }
}

enum ConnectError {
    Denied,
    Other(String),
}

/// O handshake TLS/WebSocket com timeout de leitura curto pode devolver
/// "Interrupted"/WouldBlock no meio; continua até concluir.
fn handshake_retrying(
    url: String,
    tcp: TcpStream,
    tls: native_tls::TlsConnector,
) -> std::result::Result<(Ws, tungstenite::handshake::client::Response), ConnectError> {
    use tungstenite::HandshakeError;
    use tungstenite::client::IntoClientRequest;
    let request = url.into_client_request().map_err(|e| ConnectError::Other(format!("URL: {e}")))?;
    // TLS primeiro (com retry), depois o upgrade WebSocket.
    let host = request.uri().host().unwrap_or("").to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut mid = match tls.connect(&host, tcp) {
        Ok(s) => return ws_upgrade(request, MaybeTlsStream::NativeTls(s), deadline),
        Err(native_tls::HandshakeError::WouldBlock(m)) => m,
        Err(native_tls::HandshakeError::Failure(e)) => return Err(ConnectError::Other(format!("TLS com a TV falhou: {e}"))),
    };
    loop {
        if Instant::now() > deadline {
            return Err(ConnectError::Other("TLS com a TV demorou demais".into()));
        }
        match mid.handshake() {
            Ok(s) => return ws_upgrade(request, MaybeTlsStream::NativeTls(s), deadline),
            Err(native_tls::HandshakeError::WouldBlock(m)) => mid = m,
            Err(native_tls::HandshakeError::Failure(e)) => {
                return Err(ConnectError::Other(format!("TLS com a TV falhou: {e}")));
            }
        }
    }

    fn ws_upgrade(
        request: tungstenite::handshake::client::Request,
        stream: MaybeTlsStream<TcpStream>,
        deadline: Instant,
    ) -> std::result::Result<(Ws, tungstenite::handshake::client::Response), ConnectError> {
        let mut res = tungstenite::client::client(request, stream);
        loop {
            match res {
                Ok(ok) => return Ok(ok),
                Err(HandshakeError::Interrupted(mid)) => {
                    if Instant::now() > deadline {
                        return Err(ConnectError::Other("WebSocket com a TV demorou demais".into()));
                    }
                    res = mid.handshake();
                }
                Err(HandshakeError::Failure(e)) => {
                    return Err(ConnectError::Other(format!("WebSocket recusado pela TV: {e}")));
                }
            }
        }
    }
}

fn send_json(ws: &mut Ws, v: &Value) -> Result<()> {
    ws.send(Message::Text(v.to_string().into())).context("envio para a TV falhou")
}

fn key_msg(key: &str) -> Value {
    json!({
        "method": "ms.remote.control",
        "params": { "Cmd": "Click", "DataOfCmd": key, "Option": "false", "TypeOfRemote": "SendRemoteKey" }
    })
}

fn apps_request() -> Value {
    json!({ "method": "ms.channel.emit", "params": { "event": "ed.installedApp.get", "to": "host" } })
}

fn launch_msg(id: &str, app_type: i64) -> Value {
    let action = if app_type == 4 { "NATIVE_LAUNCH" } else { "DEEP_LINK" };
    json!({
        "method": "ms.channel.emit",
        "params": {
            "event": "ed.apps.launch",
            "to": "host",
            "data": { "appId": id, "action_type": action, "metaTag": "" }
        }
    })
}

fn parse_apps(v: &Value) -> Vec<App> {
    let mut apps: Vec<App> = v["data"]["data"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    Some(App {
                        id: a["appId"].as_str()?.to_string(),
                        name: a["name"].as_str()?.trim().to_string(),
                        app_type: a["app_type"].as_i64().unwrap_or(2),
                    })
                })
                .filter(|a| !a.name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps.dedup_by(|a, b| a.id == b.id);
    apps
}

/// Apps conhecidos (IDs das TVs Tizen 2020+) para quando a TV não manda a lista.
pub fn fallback_apps() -> Vec<App> {
    [
        ("111299001912", "YouTube"),
        ("3201907018807", "Netflix"),
        ("3201910019365", "Prime Video"),
        ("3201901017640", "Disney+"),
        ("3202301029760", "Max"),
        ("3201606009684", "Spotify"),
        ("3202203026841", "Twitch"),
        ("3201807016597", "Apple TV"),
        ("3201512006963", "Plex"),
        ("org.tizen.browser", "Internet"),
    ]
    .into_iter()
    .map(|(id, name)| App { id: id.into(), name: name.into(), app_type: if id.starts_with("org.") { 4 } else { 2 } })
    .collect()
}

/// GET http://IP:8001/api/v2/ — responde mesmo sem pareamento.
pub fn rest_info(ip: &str) -> Result<DeviceInfo> {
    let url = format!("http://{ip}:{REST_PORT}/api/v2/");
    let body = ureq::get(&url)
        .timeout(Duration::from_millis(2500))
        .call()
        .map_err(|e| anyhow!("{e}"))?
        .into_string()?;
    let v: Value = serde_json::from_str(&body).context("resposta inválida da TV")?;
    let d = &v["device"];
    let s = |k: &str| d[k].as_str().map(str::to_string).filter(|x| !x.is_empty());
    Ok(DeviceInfo {
        name: s("name").or_else(|| v["name"].as_str().map(str::to_string)).unwrap_or_else(|| "TV Samsung".into()),
        model: s("modelName").unwrap_or_default(),
        mac: s("wifiMac").filter(|m| m != "00:00:00:00:00:00"),
        power_state: s("PowerState"),
        token_auth: d["TokenAuthSupport"].as_str() == Some("true"),
    })
}

/// Pacote mágico Wake-on-LAN (exige "Ligar com dispositivo móvel" ativado na TV).
pub fn wake_on_lan(mac: &str, tv_ip: &str) -> Result<()> {
    let bytes: Vec<u8> = mac
        .split([':', '-'])
        .map(|h| u8::from_str_radix(h, 16))
        .collect::<std::result::Result<_, _>>()
        .context("MAC inválido")?;
    if bytes.len() != 6 {
        bail!("MAC inválido");
    }
    let mut packet = vec![0xFFu8; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&bytes);
    }
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;
    // broadcast geral + broadcast da sub-rede da TV (assumindo /24) + direto no IP
    let mut dests = vec!["255.255.255.255".to_string()];
    if let Some((prefix, _)) = tv_ip.rsplit_once('.') {
        dests.push(format!("{prefix}.255"));
    }
    dests.push(tv_ip.to_string());
    for _ in 0..3 {
        for d in &dests {
            for port in [9u16, 7] {
                let _ = sock.send_to(&packet, (d.as_str(), port));
            }
        }
        thread::sleep(Duration::from_millis(60));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_parse_and_sort() {
        let v = json!({"event":"ed.installedApp.get","data":{"data":[
            {"appId":"3201907018807","app_type":2,"icon":"/x.png","is_lock":0,"name":"Netflix"},
            {"appId":"111299001912","app_type":2,"name":"YouTube"},
            {"appId":"org.tizen.browser","app_type":4,"name":"Internet"}
        ]}});
        let apps = parse_apps(&v);
        assert_eq!(apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Internet", "Netflix", "YouTube"]);
        assert_eq!(apps[0].app_type, 4);
    }

    #[test]
    fn launch_action_type() {
        assert_eq!(launch_msg("x", 4)["params"]["data"]["action_type"], "NATIVE_LAUNCH");
        assert_eq!(launch_msg("x", 2)["params"]["data"]["action_type"], "DEEP_LINK");
    }

    #[test]
    fn wol_rejects_bad_mac() {
        assert!(wake_on_lan("zz:11", "192.168.0.10").is_err());
    }
}
