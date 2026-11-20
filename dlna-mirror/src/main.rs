//! dlna-mirror — espelha a tela do Windows numa TV (Samsung AU7700 e afins) via DLNA.
//!
//! Pipeline:  captura (xcap) → tiny-skia (escala/letterbox + cursor) → OpenH264
//!            → MPEG-TS → HTTP (DLNA headers) ← TV  /  SSDP + SOAP AVTransport → TV
//!
//! Sem argumentos abre a interface gráfica; `--cli` usa o modo terminal.

mod capture;
mod compose;
mod dlna;
mod encoder;
mod gui;
mod server;
mod session;
mod sps;
mod ts;
mod win;

use anyhow::{Context, Result, bail};
use clap::Parser;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use server::HttpMode;
use session::{Session, StreamConfig};
use ts::AudioCodec;

#[derive(Parser, Debug, Clone)]
#[command(name = "dlna-mirror", version, about = "Espelha a tela do Windows numa TV via DLNA (Rust + tiny-skia + OpenH264)")]
pub struct Args {
    /// Modo terminal (sem interface gráfica)
    #[arg(long)]
    pub cli: bool,
    /// TV alvo: IP (ex. 192.168.0.20) ou parte do nome/modelo (ex. "AU7700")
    #[arg(long)]
    pub tv: Option<String>,
    /// URL de descrição UPnP da TV, pulando a descoberta (ex. http://192.168.0.20:9197/dmr)
    #[arg(long)]
    pub location: Option<String>,
    /// Índice do monitor (veja --list). Padrão: monitor principal
    #[arg(long)]
    pub monitor: Option<usize>,
    /// Largura do vídeo enviado
    #[arg(long, default_value_t = 1920)]
    pub width: u32,
    /// Altura do vídeo enviado
    #[arg(long, default_value_t = 1080)]
    pub height: u32,
    /// Quadros por segundo
    #[arg(long, default_value_t = 30)]
    pub fps: u32,
    /// Bitrate do H.264 em kbps
    #[arg(long, default_value_t = 8000)]
    pub bitrate: u32,
    /// Intervalo entre keyframes em segundos (menor = TV conecta mais rápido)
    #[arg(long, default_value_t = 1)]
    pub gop: u32,
    /// Porta do servidor HTTP
    #[arg(long, default_value_t = 8090)]
    pub port: u16,
    /// IP deste PC que a TV deve acessar (detectado automaticamente)
    #[arg(long)]
    pub host_ip: Option<IpAddr>,
    /// MIME anunciado à TV (tente video/mp2t se a TV recusar)
    #[arg(long, default_value = "video/mpeg")]
    pub mime: String,
    /// Pré-carga experimental (KB de pacotes nulos) para tentar reduzir o atraso da TV
    #[arg(long, default_value_t = 0)]
    pub preload_kb: u32,
    /// Como o HTTP entrega o fluxo
    #[arg(long, value_enum, default_value_t = HttpMode::Close)]
    pub http_mode: HttpMode,
    /// Faixa de áudio silenciosa (a Samsung recusa vídeo sem áudio)
    #[arg(long, value_enum, default_value_t = AudioCodec::Aac)]
    pub audio: AudioCodec,
    /// Atalho para --audio none
    #[arg(long, hide = true)]
    pub no_audio: bool,
    /// Em vez de espelhar, manda um arquivo de vídeo comum para a TV (diagnóstico)
    #[arg(long)]
    pub play_file: Option<PathBuf>,
    /// Não desenhar o cursor do mouse
    #[arg(long)]
    pub no_cursor: bool,
    /// Enviar um padrão de teste animado em vez da tela
    #[arg(long)]
    pub test_pattern: bool,
    /// Só sobe o servidor (abra a URL no VLC para testar); não controla a TV
    #[arg(long)]
    pub serve_only: bool,
    /// Lista monitores e TVs/renderers DLNA encontrados e sai
    #[arg(long)]
    pub list: bool,
    /// Também grava o fluxo .ts em arquivo (diagnóstico)
    #[arg(long)]
    pub record: Option<PathBuf>,
    /// Encerra depois de N segundos
    #[arg(long)]
    pub duration: Option<u64>,
    /// Renderiza a interface num PNG e sai (diagnóstico do layout)
    #[arg(long, hide = true)]
    pub gui_snapshot: Option<PathBuf>,
    /// Estado da interface no snapshot: idle, streaming, menu, panel
    #[arg(long, hide = true, default_value = "streaming")]
    pub gui_state: String,
    /// Tempo de descoberta SSDP em segundos
    #[arg(long, default_value_t = 3)]
    pub discover_secs: u64,
}

fn main() -> Result<()> {
    let args = Args::parse();
    win::init_dpi();

    if args.list {
        println!("Monitores:");
        for m in capture::list_monitors()? {
            println!("  {m}");
        }
        println!("\nProcurando TVs/renderers DLNA ({}s)...", args.discover_secs);
        let found = dlna::discover(Duration::from_secs(args.discover_secs));
        if found.is_empty() {
            println!("  nenhum encontrado (TV ligada? mesma rede? firewall liberado?)");
        }
        for r in &found {
            println!("  • {r}\n      {}", r.location);
        }
        return Ok(());
    }
    if let Some(path) = &args.gui_snapshot {
        return gui::snapshot(&args, path);
    }
    if let Some(file) = &args.play_file {
        return play_file(&args, file);
    }
    if !args.cli {
        return gui::run(args);
    }
    run_cli(&args)
}

impl Args {
    pub fn stream_config(&self) -> StreamConfig {
        StreamConfig {
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate_kbps: self.bitrate,
            gop_secs: self.gop,
            monitor: self.monitor,
            test_pattern: self.test_pattern,
            cursor: !self.no_cursor,
            audio: if self.no_audio { AudioCodec::None } else { self.audio },
            port: self.port,
            host_ip: self.host_ip,
            mime: self.mime.clone(),
            http_mode: self.http_mode,
            preload_kb: self.preload_kb,
            record: self.record.clone(),
            preview: false,
        }
    }
}

fn run_cli(args: &Args) -> Result<()> {
    let renderer = if args.serve_only { None } else { Some(find_renderer(args)?) };
    if let Some(r) = &renderer {
        println!("📺 TV: {r}");
    }
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst)).ok();
    }

    let session = Session::start(&args.stream_config(), renderer)?;
    if session.renderer.is_none() {
        println!("ℹ Modo --serve-only: abra {} no VLC (Mídia › Abrir fluxo de rede).", session.url);
    }
    println!("   Ctrl+C para parar.\n");

    let recording = args.record.is_some();
    let mut last_report = Instant::now();
    let mut last_count = 0;
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(200));
        if args.duration.is_some_and(|d| session.started.elapsed() >= Duration::from_secs(d)) {
            break;
        }
        if !session.is_alive() {
            break;
        }
        if last_report.elapsed() >= Duration::from_secs(5) {
            let n = session.shared.encoded_frames.load(Ordering::Relaxed);
            let fps = (n - last_count) as f64 / last_report.elapsed().as_secs_f64();
            if session.clients() > 0 || recording {
                println!("   {fps:.1} fps codificados, {} cliente(s)", session.clients());
            }
            last_count = n;
            last_report = Instant::now();
        }
    }
    if session.renderer.is_some() {
        println!("\nParando a TV...");
    }
    session.stop()
}

fn find_renderer(args: &Args) -> Result<dlna::Renderer> {
    if let Some(loc) = &args.location {
        return dlna::describe(loc)?.context("essa URL não tem serviço AVTransport");
    }
    println!("🔎 Procurando a TV na rede ({}s)...", args.discover_secs);
    let found = dlna::discover(Duration::from_secs(args.discover_secs));
    if let Some(r) = dlna::pick(&found, args.tv.as_deref()) {
        if args.tv.is_none() && found.len() > 1 {
            println!("   {} renderers encontrados; usando o primeiro Samsung (use --tv para escolher):", found.len());
            for f in &found {
                println!("     • {f}");
            }
        }
        return Ok(r);
    }
    // SSDP falhou (multicast bloqueado, VPN, adaptador virtual...): tenta direto no IP.
    if let Some(tv) = &args.tv {
        if tv.parse::<IpAddr>().is_ok() {
            println!("   SSDP não achou; tentando http://{tv}:9197/dmr ...");
            return dlna::probe_samsung(tv);
        }
    }
    bail!(
        "nenhuma TV DLNA encontrada. Confira se a TV está ligada e na mesma rede, \
         libere o programa no Firewall (rede Privada) ou passe --tv <IP da TV>."
    )
}

/// Diagnóstico: entrega um arquivo comum (com tamanho e seek) para a TV, como um
/// servidor de mídia faria. Se o arquivo toca assim mas o espelhamento não, o
/// problema é a entrega ao vivo; se nem assim toca, é o formato.
fn play_file(args: &Args, file: &std::path::Path) -> Result<()> {
    let renderer = find_renderer(args)?;
    println!("📺 TV: {renderer}");
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let mime = match ext.as_str() {
        "mp4" | "m4v" => "video/mp4".to_string(),
        "mkv" => "video/x-matroska".to_string(),
        _ => args.mime.clone(),
    };
    let host_ip = args
        .host_ip
        .or_else(|| dlna::local_ip_towards(renderer.ip))
        .context("não achei um IP local; use --host-ip")?;
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst)).ok();
    }
    let name = server::serve_file(args.port, file, &mime, stop.clone())?;
    let url = format!("http://{host_ip}:{}/{name}", args.port);
    println!("🌐 Arquivo em {url} ({mime})");
    let _ = dlna::stop(&renderer);
    dlna::set_uri_with(&renderer, &url, &mime, server::DLNA_FEATURES_FILE, &name)
        .context("a TV recusou a URL")?;
    dlna::play(&renderer).context("a TV recusou o Play")?;
    println!("✅ Play enviado. Ctrl+C para parar.\n");
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(200));
    }
    let _ = dlna::stop(&renderer);
    Ok(())
}
