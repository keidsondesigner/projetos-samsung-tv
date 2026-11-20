//! Servidor HTTP de streaming (o que a TV acessa) + distribuição dos quadros
//! para todos os clientes conectados.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const STREAM_PATH: &str = "/screen.ts";

/// Flags DLNA para fluxo ao vivo: sem seek (OP=00), modo Streaming, DLNA 1.5.
pub const DLNA_FEATURES: &str = "DLNA.ORG_OP=00;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";
/// Para arquivos comuns: seek por bytes permitido (OP=01).
pub const DLNA_FEATURES_FILE: &str = "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum HttpMode {
    /// Sem Content-Length; fecha a conexão no fim (padrão, funciona na maioria das Samsung)
    Close,
    /// Transfer-Encoding: chunked
    Chunked,
    /// Content-Length gigante e falso (algumas TVs exigem tamanho)
    Length,
}

type Chunk = Arc<Vec<u8>>;

struct Client {
    id: u64,
    tx: SyncSender<Chunk>,
    started: bool,
}

/// Distribui cada quadro TS para os clientes; cliente novo só começa num keyframe.
#[derive(Default)]
pub struct Hub {
    clients: Mutex<Vec<Client>>,
    want_idr: AtomicBool,
    next_id: AtomicU64,
}

impl Hub {
    /// Desconecta todos os clientes (as threads HTTP terminam sozinhas).
    pub fn close(&self) {
        self.clients.lock().unwrap().clear();
    }

    pub fn subscribe(&self) -> (u64, Receiver<Chunk>) {
        // ~1 s de folga por cliente; se a rede atrasar mais que isso, ressincroniza
        // no próximo keyframe em vez de acumular atraso.
        let (tx, rx) = sync_channel(30);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.clients.lock().unwrap().push(Client { id, tx, started: false });
        self.want_idr.store(true, Ordering::Relaxed);
        (id, rx)
    }

    pub fn client_count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }

    pub fn take_idr_request(&self) -> bool {
        self.want_idr.swap(false, Ordering::Relaxed)
    }

    pub fn publish(&self, chunk: &Chunk, keyframe: bool) {
        let mut clients = self.clients.lock().unwrap();
        clients.retain_mut(|c| {
            if !c.started {
                if !keyframe {
                    return true;
                }
                c.started = true;
            }
            match c.tx.try_send(chunk.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    eprintln!("⚠ cliente #{} lento — ressincronizando no próximo keyframe", c.id);
                    c.started = false;
                    self.want_idr.store(true, Ordering::Relaxed);
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }
}

pub struct ServerConfig {
    pub mime: String,
    pub mode: HttpMode,
    /// Pré-carga experimental: KB de pacotes nulos enviados logo após o primeiro
    /// keyframe, para encher o buffer da TV sem acumular vídeo (0 = desligada).
    pub preload_kb: u32,
}

/// Pacote TS nulo (PID 0x1FFF): ocupa o buffer da TV sem conter mídia.
const NULL_PACKET: [u8; 188] = {
    let mut p = [0xFFu8; 188];
    p[0] = 0x47;
    p[1] = 0x1F;
    p[2] = 0xFF;
    p[3] = 0x10;
    p
};

/// Sobe o servidor; ele para (e libera a porta) quando `stop` vira true.
pub fn start(port: u16, hub: Arc<Hub>, cfg: Arc<ServerConfig>, stop: Arc<AtomicBool>) -> anyhow::Result<thread::JoinHandle<()>> {
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| anyhow::anyhow!("não consegui abrir a porta {port}: {e}"))?;
    listener.set_nonblocking(true)?;
    Ok(thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let hub = hub.clone();
                    let cfg = cfg.clone();
                    thread::spawn(move || {
                        let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
                        if let Err(e) = handle(stream, &hub, &cfg) {
                            eprintln!("  conexão {peer} encerrada: {e}");
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(40)),
                Err(e) => {
                    eprintln!("⚠ servidor HTTP: {e}");
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
    }))
}

fn handle(mut stream: TcpStream, hub: &Hub, cfg: &ServerConfig) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    stream.set_nodelay(true)?;
    let peer = stream.peer_addr()?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut user_agent = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("user-agent") {
                user_agent = v.trim().to_string();
            }
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    println!("→ {peer} {method} {path}  [{user_agent}]");

    let path_ok = path == STREAM_PATH || path.starts_with(&format!("{STREAM_PATH}?"));
    if !path_ok || !(method == "GET" || method == "HEAD") {
        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    }

    let mut headers = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {}\r\n\
         Server: Windows/11.0 UPnP/1.0 dlna-mirror/0.1\r\n\
         transferMode.dlna.org: Streaming\r\n\
         contentFeatures.dlna.org: {DLNA_FEATURES}\r\n\
         Cache-Control: no-cache\r\n\
         Accept-Ranges: none\r\n\
         Connection: close\r\n",
        cfg.mime
    );
    if cfg.preload_kb > 0 {
        headers.push_str("realTimeInfo.dlna.org: DLNA.ORG_TLAG=*\r\n");
    }
    match cfg.mode {
        HttpMode::Close => {}
        HttpMode::Chunked => headers.push_str("Transfer-Encoding: chunked\r\n"),
        HttpMode::Length => headers.push_str("Content-Length: 100000000000\r\n"),
    }
    headers.push_str("\r\n");
    stream.write_all(headers.as_bytes())?;
    if method == "HEAD" {
        return Ok(());
    }

    let (id, rx) = hub.subscribe();
    println!("▶ TV/cliente #{id} conectado ({peer}) — transmitindo");
    let mut sent: u64 = 0;
    let preload: Vec<u8> = NULL_PACKET.repeat((cfg.preload_kb as usize * 1024) / 188);
    let result = (|| -> std::io::Result<()> {
        let mut first = true;
        while let Ok(chunk) = rx.recv() {
            let mut send = |data: &[u8]| -> std::io::Result<()> {
                if cfg.mode == HttpMode::Chunked {
                    stream.write_all(format!("{:X}\r\n", data.len()).as_bytes())?;
                    stream.write_all(data)?;
                    stream.write_all(b"\r\n")
                } else {
                    stream.write_all(data)
                }
            };
            send(&chunk)?;
            sent += chunk.len() as u64;
            // depois do primeiro keyframe (a TV já reconheceu o formato), enche o buffer dela
            if first && !preload.is_empty() {
                send(&preload)?;
                sent += preload.len() as u64;
            }
            first = false;
        }
        Ok(())
    })();
    println!("■ cliente #{id} desconectou ({:.1} MB enviados)", sent as f64 / 1e6);
    result
}

/// Serve um arquivo comum (com Content-Length e Range) em `/video.<ext>`.
/// Devolve o nome publicado.
pub fn serve_file(port: u16, path: &std::path::Path, mime: &str, stop: Arc<AtomicBool>) -> anyhow::Result<String> {
    let len = std::fs::metadata(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?.len();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("ts").to_lowercase();
    let name = format!("video.{ext}");
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| anyhow::anyhow!("não consegui abrir a porta {port}: {e}"))?;
    listener.set_nonblocking(true)?;
    let (path, mime, route) = (path.to_path_buf(), mime.to_string(), format!("/{name}"));
    thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let (path, mime, route) = (path.clone(), mime.clone(), route.clone());
                    thread::spawn(move || {
                        if let Err(e) = handle_file(stream, &path, len, &mime, &route) {
                            eprintln!("  conexão encerrada: {e}");
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(40)),
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        }
    });
    Ok(name)
}

fn handle_file(mut stream: TcpStream, path: &std::path::Path, len: u64, mime: &str, route: &str) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let peer = stream.peer_addr()?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut range: Option<(u64, Option<u64>)> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("range") {
                if let Some(spec) = v.trim().strip_prefix("bytes=") {
                    let (a, b) = spec.split_once('-').unwrap_or((spec, ""));
                    if let Ok(a) = a.trim().parse::<u64>() {
                        range = Some((a, b.trim().parse::<u64>().ok()));
                    }
                }
            }
        }
    }
    let mut parts = request_line.split_whitespace();
    let (method, req_path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    println!("→ {peer} {method} {req_path}{}", range.map(|r| format!("  [Range {}-{}]", r.0, r.1.map(|b| b.to_string()).unwrap_or_default())).unwrap_or_default());
    if req_path != route || !(method == "GET" || method == "HEAD") {
        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    }
    let (start, end) = match range {
        Some((a, b)) if a < len => (a, b.unwrap_or(len - 1).min(len - 1)),
        _ => (0, len.saturating_sub(1)),
    };
    let partial = range.is_some_and(|(a, _)| a < len);
    let body_len = end + 1 - start;
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {mime}\r\nContent-Length: {body_len}\r\nAccept-Ranges: bytes\r\n\
         transferMode.dlna.org: Streaming\r\ncontentFeatures.dlna.org: {DLNA_FEATURES_FILE}\r\n\
         Server: Windows/11.0 UPnP/1.0 dlna-mirror/0.1\r\nConnection: close\r\n",
        if partial { "206 Partial Content" } else { "200 OK" }
    );
    if partial {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{len}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if method == "HEAD" {
        return Ok(());
    }
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut left = body_len;
    let mut buf = vec![0u8; 64 * 1024];
    while left > 0 {
        let want = left.min(buf.len() as u64) as usize;
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}
