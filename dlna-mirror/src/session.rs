//! Uma transmissão completa (captura → H.264 → MPEG-TS → HTTP → TV) que pode
//! ser iniciada e parada — usada tanto pela interface quanto pelo modo terminal.

use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::Write;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::capture::{ScreenSource, Source};
use crate::compose::{Compositor, TestPattern, draw_cursor};
use crate::dlna::{self, Renderer};
use crate::encoder;
use crate::server::{self, HttpMode, Hub, STREAM_PATH, ServerConfig};
use crate::ts::{self, AudioCodec};

#[derive(Clone, Debug)]
pub struct StreamConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub gop_secs: u32,
    pub monitor: Option<usize>,
    pub test_pattern: bool,
    pub cursor: bool,
    pub audio: AudioCodec,
    pub port: u16,
    pub host_ip: Option<IpAddr>,
    pub mime: String,
    pub http_mode: HttpMode,
    /// Pré-carga experimental de pacotes nulos, em KB (0 = desligada).
    pub preload_kb: u32,
    pub record: Option<PathBuf>,
    /// Gera miniaturas para a interface.
    pub preview: bool,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate_kbps: 8000,
            gop_secs: 1,
            monitor: None,
            test_pattern: false,
            cursor: true,
            audio: AudioCodec::Aac,
            port: 8090,
            host_ip: None,
            mime: "video/mpeg".into(),
            http_mode: HttpMode::Close,
            preload_kb: 0,
            record: None,
            preview: false,
        }
    }
}

/// Miniatura do que está sendo enviado (RGBA pré-multiplicado).
pub struct Preview {
    pub pixmap: Pixmap,
    pub seq: u64,
}

#[derive(Default)]
pub struct Shared {
    pub encoded_frames: AtomicU64,
    pub preview: Mutex<Option<Preview>>,
}

pub struct Session {
    pub url: String,
    pub renderer: Option<Renderer>,
    pub shared: Arc<Shared>,
    pub started: Instant,
    hub: Arc<Hub>,
    stop: Arc<AtomicBool>,
    capture: Option<JoinHandle<()>>,
    server: Option<JoinHandle<()>>,
    encoder: Option<JoinHandle<Result<()>>>,
}

impl Session {
    /// Sobe servidor + pipeline e, se houver TV, manda ela tocar. Bloqueia alguns segundos.
    pub fn start(cfg: &StreamConfig, renderer: Option<Renderer>) -> Result<Self> {
        let width = cfg.width & !1;
        let height = cfg.height & !1;
        let fps = cfg.fps.clamp(1, 60);
        if width < 16 || height < 16 {
            bail!("resolução muito pequena");
        }

        let host_ip = cfg
            .host_ip
            .or_else(|| renderer.as_ref().and_then(|r| dlna::local_ip_towards(r.ip)))
            .or_else(|| dlna::local_ipv4s().first().map(|ip| IpAddr::V4(*ip)))
            .context("não achei um IP local; use --host-ip")?;
        let url = format!("http://{host_ip}:{}{STREAM_PATH}", cfg.port);

        let stop = Arc::new(AtomicBool::new(false));
        let hub = Arc::new(Hub::default());
        let server_cfg = Arc::new(ServerConfig { mime: cfg.mime.clone(), mode: cfg.http_mode, preload_kb: cfg.preload_kb });
        let server = server::start(cfg.port, hub.clone(), server_cfg, stop.clone())?;
        println!("🌐 Fluxo em {url}");

        let shared = Arc::new(Shared::default());
        let started = Instant::now();
        let recording = cfg.record.is_some();
        // fila de 1 quadro: nunca acumula imagens velhas entre captura e codificador
        let (frame_tx, frame_rx) = sync_channel::<(Vec<u8>, Duration)>(1);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String, String>>();

        let capture = {
            let (hub, stop, shared) = (hub.clone(), stop.clone(), shared.clone());
            let (monitor, test, cursor, preview) = (cfg.monitor, cfg.test_pattern, cfg.cursor, cfg.preview);
            thread::spawn(move || {
                let mut source: Box<dyn Source> = if test {
                    let _ = ready_tx.send(Ok("padrão de teste (tiny-skia)".into()));
                    Box::new(TestPattern::new(1920, 1080))
                } else {
                    match ScreenSource::open(monitor) {
                        Ok((s, desc)) => {
                            let _ = ready_tx.send(Ok(desc));
                            Box::new(s)
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("{e:#}")));
                            return;
                        }
                    }
                };
                let mut comp = Compositor::new(width, height);
                let interval = Duration::from_secs_f64(1.0 / fps as f64);
                let mut next = Instant::now();
                let mut n: u64 = 0;
                while !stop.load(Ordering::Relaxed) {
                    if !recording && hub.client_count() == 0 {
                        thread::sleep(Duration::from_millis(50));
                        next = Instant::now();
                        continue;
                    }
                    match source.grab() {
                        Ok(mut frame) => {
                            if cursor {
                                if let Some((x, y)) = frame.cursor {
                                    draw_cursor(&mut frame.pixmap, x, y);
                                }
                            }
                            comp.compose(&frame.pixmap);
                            if preview && n % 6 == 0 {
                                update_preview(&shared, comp.pixmap(), n);
                            }
                            n += 1;
                            if frame_tx.send((comp.data().to_vec(), started.elapsed())).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            eprintln!("⚠ {e:#}");
                            thread::sleep(Duration::from_millis(200));
                        }
                    }
                    next += interval;
                    let now = Instant::now();
                    if next > now {
                        thread::sleep(next - now);
                    } else if now - next > interval * 3 {
                        next = now; // atrasado demais: não tenta "recuperar" quadros
                    }
                }
            })
        };

        let source_desc = match ready_rx.recv() {
            Ok(Ok(desc)) => desc,
            Ok(Err(e)) => {
                stop.store(true, Ordering::SeqCst);
                bail!(e)
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                bail!("a thread de captura terminou inesperadamente")
            }
        };
        println!("🖥  Fonte: {source_desc}");

        let mut record = match &cfg.record {
            Some(p) => Some(File::create(p).with_context(|| format!("criando {}", p.display()))?),
            None => None,
        };
        let encoder = {
            let (hub, shared) = (hub.clone(), shared.clone());
            let params = (width, height, fps, cfg.bitrate_kbps, cfg.gop_secs);
            let audio = cfg.audio;
            thread::spawn(move || encode_loop(frame_rx, &hub, &mut record, params, audio, &shared.encoded_frames))
        };
        println!(
            "🎬 {width}x{height} @ {fps} fps, {} kbps H.264{} → MPEG-TS",
            cfg.bitrate_kbps,
            match cfg.audio {
                AudioCodec::None => String::new(),
                a => format!(" + {}", a.label()),
            }
        );

        let mut session = Session {
            url: url.clone(),
            renderer,
            shared,
            started,
            hub,
            stop,
            capture: Some(capture),
            server: Some(server),
            encoder: Some(encoder),
        };

        if let Some(r) = &session.renderer {
            let _ = dlna::stop(r); // Samsung às vezes recusa SetAVTransportURI enquanto toca algo
            let res = dlna::set_uri(r, &url, &cfg.mime, "Tela do PC")
                .context("a TV recusou a URL")
                .and_then(|_| dlna::play(r).context("a TV recusou o Play"));
            if let Err(e) = res {
                session.renderer = None; // não manda Stop de novo ao encerrar
                let _ = session.shutdown();
                return Err(e);
            }
            println!("✅ Play enviado. Se a TV pedir permissão para este PC, aceite no controle.");
        }
        Ok(session)
    }

    pub fn clients(&self) -> usize {
        self.hub.client_count()
    }

    /// false se o codificador parou (erro).
    pub fn is_alive(&self) -> bool {
        self.encoder.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// Para tudo e manda Stop para a TV.
    pub fn stop(mut self) -> Result<()> {
        if let Some(r) = self.renderer.take() {
            let _ = dlna::stop(&r);
        }
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        self.hub.close();
        if let Some(h) = self.capture.take() {
            let _ = h.join();
        }
        if let Some(h) = self.server.take() {
            let _ = h.join();
        }
        match self.encoder.take().map(|h| h.join()) {
            Some(Ok(Err(e))) => Err(e),
            Some(Err(_)) => bail!("o codificador entrou em pânico"),
            _ => Ok(()),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.encoder.is_some() {
            let _ = self.shutdown();
        }
    }
}

fn update_preview(shared: &Shared, frame: &Pixmap, seq: u64) {
    const PW: u32 = 384;
    let ph = (PW as f32 * frame.height() as f32 / frame.width() as f32).round().max(1.0) as u32;
    let Some(mut small) = Pixmap::new(PW, ph) else { return };
    let s = PW as f32 / frame.width() as f32;
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
    small.draw_pixmap(0, 0, frame.as_ref(), &paint, Transform::from_scale(s, s), None);
    *shared.preview.lock().unwrap() = Some(Preview { pixmap: small, seq });
}

fn encode_loop(
    rx: Receiver<(Vec<u8>, Duration)>,
    hub: &Hub,
    record: &mut Option<File>,
    (w, h, fps, bitrate, gop): (u32, u32, u32, u32, u32),
    audio: AudioCodec,
    encoded: &AtomicU64,
) -> Result<()> {
    let mut enc = encoder::H264::new(w, h, fps, bitrate, gop)?;
    let mut mux = ts::TsMuxer::new(audio);
    // Atraso de decodificação no relógio do TS: PTS fica 100 ms à frente do PCR.
    const DECODE_DELAY: u64 = 9_000; // 100 ms
    // PTS numa grade exata de quadros (o SPS declara taxa fixa); PCR segue o relógio real.
    let tick = 90_000 / fps.max(1) as u64;
    let mut last_pts = 0u64;
    for (rgba, t) in rx {
        let force = hub.take_idr_request();
        let Some(frame) = enc.encode(&rgba, force)? else { continue };
        let pcr = 90_000 + (t.as_secs_f64() * 90_000.0) as u64;
        let grid = ((pcr + DECODE_DELAY) as f64 / tick as f64).round() as u64 * tick;
        let pts = if last_pts == 0 { grid } else { grid.max(last_pts + tick) };
        last_pts = pts;

        let mut out = Vec::with_capacity(frame.annexb.len() + frame.annexb.len() / 20 + 1024);
        mux.write_frame(&mut out, &frame.annexb, pts, pcr, frame.keyframe);
        let chunk = Arc::new(out);
        hub.publish(&chunk, frame.keyframe);
        if let Some(f) = record {
            f.write_all(&chunk)?;
        }
        encoded.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}
