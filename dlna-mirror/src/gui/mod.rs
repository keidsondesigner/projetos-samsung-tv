//! Interface gráfica (winit + softbuffer), toda desenhada com tiny-skia.
//! Visual: painel escuro com cards arredondados e destaque bege/dourado.

mod draw;

use anyhow::{Context, Result};
use std::num::NonZeroU32;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, Theme, Window, WindowId};

use crate::Args;
use crate::capture::{self, MonitorInfo};
use crate::dlna::{self, Renderer};
use crate::server::HttpMode;
use crate::session::{Session, StreamConfig};
use crate::ts::AudioCodec;
use draw::{Canvas, Fonts, Icon, Weight, rgb, rgba};

// ------------------------------------------------------------------ tema

const W: f32 = 480.0;
const H: f32 = 552.0;
const PAD: f32 = 20.0;

const BG: u32 = 0x0e0e0e;
const CARD: u32 = 0x1b1b1b;
const CARD_HOVER: u32 = 0x232323;
const BORDER: u32 = 0x272727;
const TEXT: u32 = 0xf3f1ee;
const MUTED: u32 = 0x8f8a84;
const ACCENT: u32 = 0xd9bf94;
const ACCENT_DEEP: u32 = 0xa88553;
const GOOD: u32 = 0x86c095;
const BAD: u32 = 0xe08070;

const RESOLUTIONS: [(u32, u32, &str); 4] =
    [(1280, 720, "720p"), (1600, 900, "900p"), (1920, 1080, "1080p"), (2560, 1440, "1440p")];
const FPS_OPTIONS: [u32; 4] = [15, 24, 30, 60];
const MIMES: [&str; 2] = ["video/mpeg", "video/mp2t"];
const HTTP_MODES: [HttpMode; 3] = [HttpMode::Close, HttpMode::Chunked, HttpMode::Length];
const AUDIOS: [AudioCodec; 3] = [AudioCodec::Aac, AudioCodec::Ac3, AudioCodec::None];
const PRELOADS: [(u32, &str); 3] = [(0, "Desligada"), (1024, "1 MB"), (3072, "3 MB")];
const BITRATE_MIN: u32 = 2000;
const BITRATE_MAX: u32 = 20000;
const BITRATE_STEP: u32 = 500;
const ECO: (usize, usize, u32) = (0, 1, 4000); // 720p, 24 fps, 4 Mbps

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tile {
    Monitor,
    Resolution,
    Fps,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Power,
    Tv,
    Eco,
    Minus,
    Plus,
    Slider,
    Menu(Tile),
    Pick(Tile, usize),
    Cursor,
    Settings,
    Backdrop,
    PanelHttp,
    PanelMime,
    PanelTest,
    PanelAudio,
    PanelPreload,
    PanelMiracast,
    PanelRescan,
    PanelClose,
    /// Área que só bloqueia o clique (ex.: o próprio card do painel).
    Noop,
}

#[derive(Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn contains(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.0 < self.x + self.w && p.1 >= self.y && p.1 < self.y + self.h
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Idle,
    Starting,
    Streaming,
    Stopping,
}

enum Msg {
    Discovered(Vec<Renderer>),
    Started(Result<Session, String>),
    Stopped(Result<(), String>),
}

struct App {
    args: Args,
    // dados
    tvs: Vec<Renderer>,
    tv_idx: usize,
    scanning: bool,
    monitors: Vec<MonitorInfo>,
    monitor_idx: usize,
    // configuração escolhida
    res_idx: usize,
    fps_idx: usize,
    bitrate: u32,
    eco: Option<(usize, usize, u32)>, // valores anteriores ao modo leve
    cursor: bool,
    http_idx: usize,
    mime_idx: usize,
    test_pattern: bool,
    audio_idx: usize,
    preload_idx: usize,
    // estado
    phase: Phase,
    session: Option<Session>,
    restart_after_stop: bool,
    apply_at: Option<Instant>,
    error: Option<String>,
    menu: Option<Tile>,
    panel: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    // interação
    hits: Vec<(Rect, Action)>,
    mouse: (f32, f32),
    hover: Option<Action>,
    pressed: Option<Action>,
    dragging: bool,
    // métricas / prévia
    fps_value: f32,
    fps_last: (u64, Instant),
    preview: Option<Pixmap>,
    preview_seq: u64,
    t0: Instant,
    demo_status: Option<String>,
    // janela
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    canvas: Option<Canvas>,
    fonts: Option<Fonts>,
}

impl App {
    fn new(args: Args) -> Self {
        let (tx, rx) = channel();
        let res_idx = RESOLUTIONS
            .iter()
            .position(|r| r.0 == args.width && r.1 == args.height)
            .unwrap_or(2);
        let fps_idx = FPS_OPTIONS.iter().position(|&f| f == args.fps).unwrap_or(2);
        let http_idx = HTTP_MODES.iter().position(|&m| m == args.http_mode).unwrap_or(0);
        let mime_idx = MIMES.iter().position(|&m| m == args.mime).unwrap_or(0);
        let bitrate = (args.bitrate / BITRATE_STEP * BITRATE_STEP).clamp(BITRATE_MIN, BITRATE_MAX);
        let monitors = capture::list_monitors().unwrap_or_default();
        let monitor_idx = match args.monitor {
            Some(i) => i.min(monitors.len().saturating_sub(1)),
            None => monitors.iter().position(|m| m.primary).unwrap_or(0),
        };
        Self {
            tvs: Vec::new(),
            tv_idx: 0,
            scanning: false,
            monitors,
            monitor_idx,
            res_idx,
            fps_idx,
            bitrate,
            eco: None,
            cursor: !args.no_cursor,
            http_idx,
            mime_idx,
            test_pattern: args.test_pattern,
            preload_idx: PRELOADS.iter().position(|p| p.0 == args.preload_kb).unwrap_or(0),
            audio_idx: if args.no_audio { 2 } else { AUDIOS.iter().position(|&a| a == args.audio).unwrap_or(0) },
            phase: Phase::Idle,
            session: None,
            restart_after_stop: false,
            apply_at: None,
            error: None,
            menu: None,
            panel: false,
            tx,
            rx,
            hits: Vec::new(),
            mouse: (-1.0, -1.0),
            hover: None,
            pressed: None,
            dragging: false,
            fps_value: 0.0,
            fps_last: (0, Instant::now()),
            preview: None,
            preview_seq: u64::MAX,
            t0: Instant::now(),
            demo_status: None,
            window: None,
            surface: None,
            canvas: None,
            fonts: None,
            args,
        }
    }

    // ------------------------------------------------------------- ações

    fn rescan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let tx = self.tx.clone();
        let (location, tv, secs) = (self.args.location.clone(), self.args.tv.clone(), self.args.discover_secs);
        thread::spawn(move || {
            let mut found = match location {
                Some(loc) => dlna::describe(&loc).ok().flatten().into_iter().collect(),
                None => dlna::discover(Duration::from_secs(secs)),
            };
            if found.is_empty() {
                if let Some(ip) = tv.as_deref().filter(|t| t.parse::<std::net::IpAddr>().is_ok()) {
                    found.extend(dlna::probe_samsung(ip).ok());
                }
            }
            // Samsung primeiro; a escolhida por --tv vai para o topo
            found.sort_by_key(|r| !r.manufacturer.to_lowercase().contains("samsung"));
            if let Some(pick) = dlna::pick(&found, tv.as_deref()) {
                found.retain(|r| r.control_url != pick.control_url);
                found.insert(0, pick);
            }
            let _ = tx.send(Msg::Discovered(found));
        });
    }

    fn stream_config(&self) -> StreamConfig {
        let (width, height, _) = RESOLUTIONS[self.res_idx];
        StreamConfig {
            width,
            height,
            fps: FPS_OPTIONS[self.fps_idx],
            bitrate_kbps: self.bitrate,
            gop_secs: self.args.gop,
            monitor: self.monitors.get(self.monitor_idx).map(|m| m.index),
            test_pattern: self.test_pattern || self.monitors.is_empty(),
            cursor: self.cursor,
            audio: AUDIOS[self.audio_idx],
            port: self.args.port,
            host_ip: self.args.host_ip,
            mime: MIMES[self.mime_idx].into(),
            http_mode: HTTP_MODES[self.http_idx],
            preload_kb: PRELOADS[self.preload_idx].0,
            record: None,
            preview: true,
        }
    }

    fn start(&mut self) {
        let Some(tv) = self.tvs.get(self.tv_idx).cloned() else {
            self.error = Some("Nenhuma TV encontrada — procurando de novo…".into());
            self.rescan();
            return;
        };
        self.phase = Phase::Starting;
        self.error = None;
        self.restart_after_stop = false;
        let cfg = self.stream_config();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = Session::start(&cfg, Some(tv)).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Started(r));
        });
    }

    fn stop(&mut self) {
        let Some(session) = self.session.take() else {
            self.phase = Phase::Idle;
            return;
        };
        self.phase = Phase::Stopping;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = session.stop().map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Stopped(r));
        });
    }

    /// Algo que exige reiniciar a transmissão mudou.
    fn config_changed(&mut self) {
        match self.phase {
            Phase::Streaming => {
                self.restart_after_stop = true;
                self.stop();
            }
            Phase::Starting | Phase::Stopping => self.restart_after_stop = true,
            Phase::Idle => {}
        }
    }

    fn schedule_apply(&mut self) {
        self.apply_at = Some(Instant::now() + Duration::from_millis(900));
    }

    fn handle_msgs(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Discovered(list) => {
                    self.scanning = false;
                    let current = self.tvs.get(self.tv_idx).map(|t| t.control_url.clone());
                    self.tvs = list;
                    self.tv_idx = current
                        .and_then(|c| self.tvs.iter().position(|t| t.control_url == c))
                        .unwrap_or(0);
                    if self.tvs.is_empty() && self.error.is_none() {
                        self.error = Some("Nenhuma TV encontrada na rede".into());
                    } else if !self.tvs.is_empty() && self.error.as_deref().is_some_and(|e| e.contains("TV")) {
                        self.error = None;
                    }
                }
                Msg::Started(Ok(session)) => {
                    self.session = Some(session);
                    self.phase = Phase::Streaming;
                    self.fps_last = (0, Instant::now());
                    self.fps_value = 0.0;
                    if self.restart_after_stop {
                        self.stop();
                    }
                }
                Msg::Started(Err(e)) => {
                    self.phase = Phase::Idle;
                    self.restart_after_stop = false;
                    self.error = Some(e);
                }
                Msg::Stopped(r) => {
                    self.phase = Phase::Idle;
                    self.preview = None;
                    if let Err(e) = r {
                        self.error = Some(e);
                    }
                    if self.restart_after_stop {
                        self.start();
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        self.handle_msgs();
        if self.apply_at.is_some_and(|t| Instant::now() >= t) {
            self.apply_at = None;
            self.config_changed();
        }
        if let Some(s) = &self.session {
            if !s.is_alive() && self.phase == Phase::Streaming {
                self.error = Some("A transmissão parou inesperadamente".into());
                self.stop();
                return;
            }
            let n = s.shared.encoded_frames.load(Ordering::Relaxed);
            let dt = self.fps_last.1.elapsed().as_secs_f32();
            if dt >= 1.0 {
                self.fps_value = (n - self.fps_last.0) as f32 / dt;
                self.fps_last = (n, Instant::now());
            }
            if let Ok(guard) = s.shared.preview.lock() {
                if let Some(p) = guard.as_ref().filter(|p| p.seq != self.preview_seq) {
                    self.preview_seq = p.seq;
                    self.preview = Some(p.pixmap.clone());
                }
            }
        }
    }

    fn animating(&self) -> bool {
        self.scanning || self.phase != Phase::Idle || self.apply_at.is_some()
    }

    fn click(&mut self, a: Action) {
        if !matches!(a, Action::Power | Action::Tv | Action::Noop | Action::Backdrop) {
            self.error = None;
        }
        match a {
            Action::Power => match self.phase {
                Phase::Idle => self.start(),
                Phase::Streaming => {
                    self.restart_after_stop = false;
                    self.stop();
                }
                Phase::Starting | Phase::Stopping => {}
            },
            Action::Tv => {
                if self.tvs.len() > 1 {
                    self.tv_idx = (self.tv_idx + 1) % self.tvs.len();
                    self.config_changed();
                } else if self.tvs.is_empty() {
                    self.error = None;
                    self.rescan();
                }
            }
            Action::Eco => {
                match self.eco.take() {
                    Some((r, f, b)) => (self.res_idx, self.fps_idx, self.bitrate) = (r, f, b),
                    None => {
                        self.eco = Some((self.res_idx, self.fps_idx, self.bitrate));
                        (self.res_idx, self.fps_idx, self.bitrate) = ECO;
                    }
                }
                self.config_changed();
            }
            Action::Minus | Action::Plus => {
                self.bitrate = if a == Action::Minus {
                    self.bitrate.saturating_sub(BITRATE_STEP).max(BITRATE_MIN)
                } else {
                    (self.bitrate + BITRATE_STEP).min(BITRATE_MAX)
                };
                self.schedule_apply();
            }
            Action::Slider => {}
            Action::Menu(t) => self.menu = if self.menu == Some(t) { None } else { Some(t) },
            Action::Pick(t, i) => {
                self.menu = None;
                let changed = match t {
                    Tile::Monitor => std::mem::replace(&mut self.monitor_idx, i) != i,
                    Tile::Resolution => std::mem::replace(&mut self.res_idx, i) != i,
                    Tile::Fps => std::mem::replace(&mut self.fps_idx, i) != i,
                };
                if changed {
                    if t != Tile::Monitor {
                        self.eco = None;
                    }
                    self.config_changed();
                }
            }
            Action::Cursor => {
                self.cursor = !self.cursor;
                self.config_changed();
            }
            Action::Settings => {
                self.menu = None;
                self.panel = true;
            }
            Action::Backdrop => {
                self.menu = None;
                self.panel = false;
            }
            Action::PanelHttp => {
                self.http_idx = (self.http_idx + 1) % HTTP_MODES.len();
                self.config_changed();
            }
            Action::PanelMime => {
                self.mime_idx = (self.mime_idx + 1) % MIMES.len();
                self.config_changed();
            }
            Action::PanelTest => {
                self.test_pattern = !self.test_pattern;
                self.config_changed();
            }
            Action::PanelAudio => {
                self.audio_idx = (self.audio_idx + 1) % AUDIOS.len();
                self.config_changed();
            }
            Action::PanelPreload => {
                self.preload_idx = (self.preload_idx + 1) % PRELOADS.len();
                self.config_changed();
            }
            Action::PanelMiracast => {
                self.panel = false;
                if self.phase == Phase::Streaming {
                    self.restart_after_stop = false;
                    self.stop(); // libera a TV para o Miracast
                }
                crate::win::open_cast_flyout();
            }
            Action::PanelRescan => self.rescan(),
            Action::PanelClose => self.panel = false,
            Action::Noop => {}
        }
    }

    fn hit_test(&self, p: (f32, f32)) -> Option<Action> {
        self.hits.iter().rev().find(|(r, _)| r.contains(p)).map(|(_, a)| *a)
    }

    fn slider_track(&self) -> Rect {
        Rect { x: 72.0, y: 330.0, w: W - 144.0, h: 44.0 }
    }

    fn set_bitrate_from_x(&mut self, x: f32) {
        let r = self.slider_track();
        let t = ((x - r.x - 16.0) / (r.w - 32.0)).clamp(0.0, 1.0);
        let raw = BITRATE_MIN as f32 + t * (BITRATE_MAX - BITRATE_MIN) as f32;
        let snapped = ((raw / BITRATE_STEP as f32).round() as u32 * BITRATE_STEP).clamp(BITRATE_MIN, BITRATE_MAX);
        if snapped != self.bitrate {
            self.bitrate = snapped;
            self.eco = None;
        }
    }

    // ------------------------------------------------------------- desenho

    fn status(&self) -> (String, u32, bool) {
        if let Some(s) = &self.demo_status {
            return (s.clone(), GOOD, true);
        }
        if let Some(e) = &self.error {
            return (e.lines().next().unwrap_or("").to_string(), BAD, false);
        }
        match self.phase {
            Phase::Starting => ("Conectando à TV…".into(), MUTED, false),
            Phase::Stopping if self.restart_after_stop => ("Aplicando mudanças…".into(), MUTED, false),
            Phase::Stopping => ("Parando…".into(), MUTED, false),
            Phase::Streaming => {
                let clients = self.session.as_ref().map(|s| s.clients()).unwrap_or(0);
                if clients == 0 {
                    ("Aguardando a TV abrir o vídeo…".into(), MUTED, false)
                } else {
                    (format!("Transmitindo · {:.0} fps", self.fps_value), GOOD, true)
                }
            }
            Phase::Idle if self.scanning => ("Procurando TVs na rede…".into(), MUTED, false),
            Phase::Idle if self.tvs.is_empty() => ("Nenhuma TV encontrada".into(), MUTED, false),
            Phase::Idle => (format!("Pronto · {}", self.tvs[self.tv_idx].ip), MUTED, false),
        }
    }

    fn render(&mut self, c: &mut Canvas) {
        let t = self.t0.elapsed().as_secs_f32();
        self.hits.clear();
        c.clear(rgb(BG));

        // ---------------------------------------------------- cabeçalho
        c.icon(Icon::Tv, PAD, 27.0, 20.0, rgb(ACCENT));
        let label_w = c.text(PAD + 30.0, 42.0, 14.0, Weight::Regular, rgb(MUTED), "TV");
        let name_x = PAD + 30.0 + label_w + 8.0;
        let power = (W - PAD - 24.0, 37.0, 24.0);
        let max_name = power.0 - power.2 - 16.0 - name_x - 22.0;
        let (name, name_color) = if let Some(tv) = self.tvs.get(self.tv_idx) {
            (tv.name.clone(), TEXT)
        } else if self.scanning {
            ("Procurando…".into(), MUTED)
        } else {
            ("Nenhuma — clique para procurar".into(), MUTED)
        };
        let name = c.ellipsize(15.0, Weight::Semibold, &name, max_name);
        let nw = c.text(name_x, 42.0, 15.0, Weight::Semibold, rgb(name_color), &name);
        if self.tvs.len() > 1 {
            c.icon(Icon::ChevronDown, name_x + nw + 4.0, 29.0, 14.0, rgb(MUTED));
        }
        self.hits.push((Rect { x: PAD - 6.0, y: 16.0, w: name_x + nw + 28.0 - PAD, h: 40.0 }, Action::Tv));

        // botão liga/desliga
        let (px, py, pr) = power;
        let hover_power = self.hover == Some(Action::Power);
        match self.phase {
            Phase::Streaming => {
                for i in 0..4 {
                    let a = 0.10 - i as f32 * 0.022;
                    c.circle(px, py, pr + 2.0 + i as f32 * 3.0, rgba(ACCENT, a));
                }
                c.rrect_gradient(px - pr, py - pr, 2.0 * pr, 2.0 * pr, pr, (px - pr, py - pr), (px + pr, py + pr),
                    &[(0.0, rgb(0xf0dcb8)), (1.0, rgb(ACCENT_DEEP))]);
                c.icon(Icon::Power, px - 11.0, py - 12.0, 22.0, rgb(0x241a0c));
            }
            _ => {
                c.circle(px, py, pr, rgb(if hover_power { CARD_HOVER } else { CARD }));
                c.circle_stroke(px, py, pr - 0.5, rgb(0x343434), 1.0);
                c.icon(Icon::Power, px - 11.0, py - 12.0, 22.0, rgb(ACCENT));
                if matches!(self.phase, Phase::Starting | Phase::Stopping) {
                    let a0 = t * 5.0;
                    c.arc_stroke(px, py, pr - 0.5, a0, a0 + 1.6, rgb(ACCENT), 2.0);
                }
            }
        }
        self.hits.push((Rect { x: px - pr, y: py - pr, w: 2.0 * pr, h: 2.0 * pr }, Action::Power));

        // ---------------------------------------------------- ilustração da TV
        self.draw_hero(c, t);

        // ---------------------------------------------------- valor grande (bitrate)
        let mbps = self.bitrate as f32 / 1000.0;
        let big = if self.bitrate % 1000 == 0 { format!("{mbps:.0}") } else { format!("{mbps:.1}").replace('.', ",") };
        let bw = c.text(PAD - 2.0, 306.0, 64.0, Weight::Light, rgb(TEXT), &big);
        c.text(PAD + bw + 4.0, 306.0, 22.0, Weight::Regular, rgb(MUTED), "Mbps");

        // card "Modo leve"
        let eco = Rect { x: W - PAD - 200.0, y: 254.0, w: 200.0, h: 54.0 };
        let eh = self.hover == Some(Action::Eco);
        c.rrect(eco.x, eco.y, eco.w, eco.h, 15.0, rgb(if eh { CARD_HOVER } else { CARD }));
        c.icon(Icon::Leaf, eco.x + 16.0, eco.y + 16.0, 22.0, rgb(if self.eco.is_some() { ACCENT } else { MUTED }));
        c.text(eco.x + 50.0, eco.y + 33.0, 15.0, Weight::Regular, rgb(TEXT), "Modo leve");
        self.draw_toggle(c, eco.x + eco.w - 16.0 - 46.0, eco.y + 16.0, self.eco.is_some());
        self.hits.push((eco, Action::Eco));

        // ---------------------------------------------------- slider de bitrate
        let tr = self.slider_track();
        let cy = tr.y + tr.h / 2.0;
        for (cx, act, icon) in [(PAD + 20.0, Action::Minus, Icon::Minus), (W - PAD - 20.0, Action::Plus, Icon::Plus)] {
            let h = self.hover == Some(act);
            c.circle(cx, cy, 20.0, rgb(if h { CARD_HOVER } else { CARD }));
            c.circle_stroke(cx, cy, 19.5, rgb(BORDER), 1.0);
            c.icon(icon, cx - 10.0, cy - 10.0, 20.0, rgb(TEXT));
            self.hits.push((Rect { x: cx - 20.0, y: cy - 20.0, w: 40.0, h: 40.0 }, act));
        }
        c.rrect(tr.x, tr.y, tr.w, tr.h, 14.0, rgb(0x141414));
        c.rrect_stroke(tr.x, tr.y, tr.w, tr.h, 14.0, rgb(0x222222), 1.0);
        let frac = (self.bitrate - BITRATE_MIN) as f32 / (BITRATE_MAX - BITRATE_MIN) as f32;
        let thumb_x = tr.x + 16.0 + frac * (tr.w - 32.0);
        c.rrect_gradient(tr.x, tr.y, thumb_x - tr.x + 8.0, tr.h, 14.0, (tr.x, 0.0), (thumb_x + 8.0, 0.0),
            &[(0.0, rgb(0x262320)), (1.0, rgb(0x7a6b59))]);
        let (tw, th) = (28.0, 34.0);
        c.shadow(thumb_x - tw / 2.0, cy - th / 2.0 + 2.0, tw, th, 9.0, 5.0, rgba(0x000000, 0.45));
        c.rrect_gradient(thumb_x - tw / 2.0, cy - th / 2.0, tw, th, 9.0, (0.0, cy - th / 2.0), (0.0, cy + th / 2.0),
            &[(0.0, rgb(0xf2ede6)), (1.0, rgb(0xd8d0c4))]);
        self.hits.push((Rect { x: tr.x, y: tr.y - 6.0, w: tr.w, h: tr.h + 12.0 }, Action::Slider));
        c.text(tr.x + 14.0, tr.y + tr.h + 20.0, 12.0, Weight::Regular, rgb(MUTED), "2 Mbps");
        c.text_right(tr.x + tr.w - 14.0, tr.y + tr.h + 20.0, 12.0, Weight::Regular, rgb(MUTED), "20 Mbps");

        // ---------------------------------------------------- blocos
        let ty = 412.0;
        let tw = (W - 2.0 * PAD - 3.0 * 10.0) / 4.0;
        let monitor_value = match self.monitors.get(self.monitor_idx) {
            _ if self.test_pattern || self.monitors.is_empty() => "Teste".to_string(),
            Some(m) => format!("Tela {}", m.index + 1),
            None => "—".into(),
        };
        let tiles = [
            (Icon::Monitor, "Monitor", monitor_value, Action::Menu(Tile::Monitor)),
            (Icon::Resolution, "Resolução", RESOLUTIONS[self.res_idx].2.to_string(), Action::Menu(Tile::Resolution)),
            (Icon::Gauge, "FPS", FPS_OPTIONS[self.fps_idx].to_string(), Action::Menu(Tile::Fps)),
            (Icon::Pointer, "Cursor", if self.cursor { "Visível" } else { "Oculto" }.to_string(), Action::Cursor),
        ];
        let mut tile_rects = Vec::new();
        for (i, (icon, label, value, act)) in tiles.into_iter().enumerate() {
            let r = Rect { x: PAD + i as f32 * (tw + 10.0), y: ty, w: tw, h: 90.0 };
            let active = self.hover == Some(act) || matches!(act, Action::Menu(t) if self.menu == Some(t));
            c.rrect(r.x, r.y, r.w, r.h, 15.0, rgb(if active { CARD_HOVER } else { CARD }));
            c.icon(icon, r.x + 14.0, r.y + 14.0, 22.0, rgb(0xd8d2ca));
            if act == Action::Cursor {
                c.circle(r.x + r.w - 18.0, r.y + 24.0, 3.5, rgb(if self.cursor { ACCENT } else { 0x4a4a4a }));
            } else {
                c.icon(Icon::ChevronDown, r.x + r.w - 26.0, r.y + 17.0, 15.0, rgb(MUTED));
            }
            c.text(r.x + 14.0, r.y + 63.0, 13.0, Weight::Regular, rgb(MUTED), label);
            let value = c.ellipsize(15.0, Weight::Semibold, &value, r.w - 24.0);
            c.text(r.x + 14.0, r.y + 82.0, 15.0, Weight::Semibold, rgb(TEXT), &value);
            self.hits.push((r, act));
            tile_rects.push(r);
        }

        // ---------------------------------------------------- rodapé
        let (status, color, ok) = self.status();
        c.icon(Icon::Shield, PAD - 1.0, 523.0, 17.0, rgb(if ok { GOOD } else { color }));
        let status = c.ellipsize(13.0, Weight::Regular, &status, W - 2.0 * PAD - 70.0);
        c.text(PAD + 24.0, 536.0, 13.0, Weight::Regular, rgb(if color == GOOD { 0xc9c5bf } else { color }), &status);
        let sh = self.hover == Some(Action::Settings);
        c.icon(Icon::Sliders, W - PAD - 21.0, 520.0, 21.0, rgb(if sh { TEXT } else { MUTED }));
        self.hits.push((Rect { x: W - PAD - 30.0, y: 510.0, w: 36.0, h: 36.0 }, Action::Settings));

        // ---------------------------------------------------- camadas
        if let Some(tile) = self.menu {
            let idx = match tile {
                Tile::Monitor => 0,
                Tile::Resolution => 1,
                Tile::Fps => 2,
            };
            self.draw_menu(c, tile, tile_rects[idx]);
        }
        if self.panel {
            self.draw_panel(c);
        }
    }

    fn draw_toggle(&self, c: &mut Canvas, x: f32, y: f32, on: bool) {
        let (w, h) = (46.0, 22.0);
        if on {
            c.rrect_gradient(x, y, w, h, h / 2.0, (x, 0.0), (x + w, 0.0), &[(0.0, rgb(0x8a7458)), (1.0, rgb(ACCENT))]);
            c.circle(x + w - h / 2.0, y + h / 2.0, h / 2.0 - 3.0, rgb(0x1a140c));
        } else {
            c.rrect(x, y, w, h, h / 2.0, rgb(0x333333));
            c.rrect(x + 3.0, y + 3.0, 26.0, h - 6.0, (h - 6.0) / 2.0, rgb(0xeeeeee));
        }
    }

    fn draw_hero(&self, c: &mut Canvas, t: f32) {
        let streaming = self.phase == Phase::Streaming;
        let cx = W / 2.0;
        let (fw, fh) = (236.0, 140.0);
        let (fx, fy) = (cx - fw / 2.0, 80.0);

        // ondas de transmissão dos dois lados
        if streaming {
            for i in 0..3 {
                let phase = ((t * 0.9 - i as f32 * 0.33).rem_euclid(1.0) * std::f32::consts::PI).sin();
                let alpha = 0.10 + 0.45 * phase;
                let r = 138.0 + i as f32 * 16.0;
                for side in [0.0f32, std::f32::consts::PI] {
                    c.arc_stroke(cx, fy + fh / 2.0, r, side - 0.32, side + 0.32, rgba(ACCENT, alpha), 2.0);
                }
            }
            // brilho suave atrás
            c.shadow(fx + 10.0, fy + 10.0, fw - 20.0, fh - 20.0, 12.0, 18.0, rgba(ACCENT, 0.10));
        }

        // pé e moldura
        c.rrect(cx - 10.0, fy + fh - 2.0, 20.0, 12.0, 2.0, rgb(0x2e2e2e));
        c.rrect_gradient(cx - 52.0, fy + fh + 8.0, 104.0, 6.0, 3.0, (cx - 52.0, 0.0), (cx + 52.0, 0.0),
            &[(0.0, rgb(0x262626)), (0.5, rgb(0x4a4a4a)), (1.0, rgb(0x262626))]);
        c.shadow(fx, fy + 4.0, fw, fh, 10.0, 8.0, rgba(0x000000, 0.5));
        c.rrect_gradient(fx, fy, fw, fh, 10.0, (fx, fy), (fx, fy + fh), &[(0.0, rgb(0x3a3a3a)), (1.0, rgb(0x1f1f1f))]);
        let (sx, sy, sw, sh) = (fx + 6.0, fy + 6.0, fw - 12.0, fh - 12.0);
        match (&self.preview, streaming) {
            (Some(img), true) => c.image(img, sx, sy, sw, sh, 5.0),
            _ => {
                c.rrect_gradient(sx, sy, sw, sh, 5.0, (sx, sy), (sx + sw, sy + sh),
                    &[(0.0, rgb(0x15171b)), (0.55, rgb(0x0b0c0e)), (1.0, rgb(0x14130f))]);
                let col = if self.phase == Phase::Starting { rgba(ACCENT, 0.5 + 0.4 * (t * 4.0).sin()) } else { rgb(0x3d3d3d) };
                c.icon(Icon::Cast, cx - 16.0, sy + sh / 2.0 - 16.0, 32.0, col);
            }
        }
        // reflexo: some suavemente antes da borda
        c.rrect_gradient(sx, sy, sw, sh, 5.0, (sx, sy), (sx + sw * 0.35, sy + sh * 0.75),
            &[(0.0, rgba(0xffffff, 0.07)), (0.6, rgba(0xffffff, 0.0)), (1.0, rgba(0xffffff, 0.0))]);
    }

    fn draw_menu(&mut self, c: &mut Canvas, tile: Tile, anchor: Rect) {
        let options: Vec<String> = match tile {
            Tile::Monitor if self.monitors.is_empty() => vec!["Padrão de teste".into()],
            Tile::Monitor => self
                .monitors
                .iter()
                .map(|m| format!("Tela {} · {}×{}{}", m.index + 1, m.width, m.height, if m.primary { " ★" } else { "" }))
                .collect(),
            Tile::Resolution => RESOLUTIONS.iter().map(|r| format!("{} · {}×{}", r.2, r.0, r.1)).collect(),
            Tile::Fps => FPS_OPTIONS.iter().map(|f| format!("{f} fps")).collect(),
        };
        let selected = match tile {
            Tile::Monitor => self.monitor_idx,
            Tile::Resolution => self.res_idx,
            Tile::Fps => self.fps_idx,
        };
        self.hits.push((Rect { x: 0.0, y: 0.0, w: W, h: H }, Action::Backdrop));
        let row = 38.0;
        let mw = 210.0f32;
        let mh = options.len() as f32 * row + 12.0;
        let mx = anchor.x.clamp(PAD, W - PAD - mw);
        let my = anchor.y - 10.0 - mh;
        c.shadow(mx, my + 6.0, mw, mh, 14.0, 14.0, rgba(0x000000, 0.55));
        c.rrect(mx, my, mw, mh, 14.0, rgb(0x202020));
        c.rrect_stroke(mx, my, mw, mh, 14.0, rgb(0x2e2e2e), 1.0);
        for (i, opt) in options.iter().enumerate() {
            let r = Rect { x: mx + 6.0, y: my + 6.0 + i as f32 * row, w: mw - 12.0, h: row };
            let act = Action::Pick(tile, i);
            if self.hover == Some(act) {
                c.rrect(r.x, r.y, r.w, r.h, 9.0, rgb(0x2c2c2c));
            }
            let sel = i == selected && !(tile == Tile::Monitor && self.monitors.is_empty());
            c.text(r.x + 12.0, r.y + 24.5, 14.0, Weight::Regular, rgb(if sel { TEXT } else { 0xbdb8b1 }), opt);
            if sel || (tile == Tile::Monitor && self.monitors.is_empty()) {
                c.icon(Icon::Check, r.x + r.w - 28.0, r.y + 10.0, 18.0, rgb(ACCENT));
            }
            self.hits.push((r, act));
        }
    }

    fn draw_panel(&mut self, c: &mut Canvas) {
        c.rrect(0.0, 0.0, W, H, 0.0, rgba(0x000000, 0.62));
        self.hits.push((Rect { x: 0.0, y: 0.0, w: W, h: H }, Action::Backdrop));
        let (px, py, pw, ph) = (32.0, 52.0, W - 64.0, 470.0);
        c.shadow(px, py + 8.0, pw, ph, 20.0, 18.0, rgba(0x000000, 0.6));
        c.rrect(px, py, pw, ph, 20.0, rgb(0x1a1a1a));
        c.rrect_stroke(px, py, pw, ph, 20.0, rgb(0x2a2a2a), 1.0);
        self.hits.push((Rect { x: px, y: py, w: pw, h: ph }, Action::Noop)); // clicar no card não fecha

        c.icon(Icon::Sliders, px + 22.0, py + 22.0, 20.0, rgb(ACCENT));
        c.text(px + 52.0, py + 38.0, 17.0, Weight::Semibold, rgb(TEXT), "Avançado");
        c.text(px + 22.0, py + 62.0, 12.5, Weight::Regular, rgb(MUTED), "Mudanças reiniciam a transmissão.");

        let http = match HTTP_MODES[self.http_idx] {
            HttpMode::Close => "Padrão",
            HttpMode::Chunked => "Chunked",
            HttpMode::Length => "Tamanho fixo",
        };
        let rows: [(&str, Option<String>, Option<bool>, Action); 5] = [
            ("Entrega HTTP", Some(http.into()), None, Action::PanelHttp),
            ("Tipo MIME", Some(MIMES[self.mime_idx].into()), None, Action::PanelMime),
            ("Padrão de teste", None, Some(self.test_pattern), Action::PanelTest),
            ("Áudio silencioso", Some(match AUDIOS[self.audio_idx] {
                AudioCodec::Ac3 => "AC-3",
                AudioCodec::Aac => "AAC",
                AudioCodec::None => "Sem áudio",
            }.into()), None, Action::PanelAudio),
            ("Pré-carga (experimental)", Some(PRELOADS[self.preload_idx].1.into()), None, Action::PanelPreload),
        ];
        for (i, (label, value, toggle, act)) in rows.into_iter().enumerate() {
            let r = Rect { x: px + 12.0, y: py + 80.0 + i as f32 * 50.0, w: pw - 24.0, h: 46.0 };
            if self.hover == Some(act) {
                c.rrect(r.x, r.y, r.w, r.h, 12.0, rgb(0x222222));
            }
            c.text(r.x + 12.0, r.y + 28.5, 14.5, Weight::Regular, rgb(TEXT), label);
            if let Some(v) = value {
                let vw = c.text_width(13.0, Weight::Semibold, &v);
                let (bx, bw) = (r.x + r.w - 12.0 - vw - 24.0, vw + 24.0);
                c.rrect(bx, r.y + 9.0, bw, 28.0, 14.0, rgb(0x2a2a2a));
                c.text(bx + 12.0, r.y + 27.5, 13.0, Weight::Semibold, rgb(ACCENT), &v);
            }
            if let Some(on) = toggle {
                self.draw_toggle(c, r.x + r.w - 12.0 - 46.0, r.y + 12.0, on);
            }
            self.hits.push((r, act));
        }

        // Miracast: o caminho de baixa latência de verdade
        let mr = Rect { x: px + 12.0, y: py + 80.0 + 5.0 * 50.0 + 6.0, w: pw - 24.0, h: 52.0 };
        let hm = self.hover == Some(Action::PanelMiracast);
        c.rrect(mr.x, mr.y, mr.w, mr.h, 12.0, rgb(if hm { 0x2a261f } else { 0x221f1a }));
        c.rrect_stroke(mr.x, mr.y, mr.w, mr.h, 12.0, rgba(ACCENT, 0.35), 1.0);
        c.icon(Icon::Cast, mr.x + 14.0, mr.y + 15.0, 22.0, rgb(ACCENT));
        c.text(mr.x + 46.0, mr.y + 23.0, 14.5, Weight::Semibold, rgb(TEXT), "Baixa latência: Miracast (Win+K)");
        c.text(mr.x + 46.0, mr.y + 41.0, 12.0, Weight::Regular, rgb(MUTED), "Espelhamento nativo do Windows, quase sem atraso");
        self.hits.push((mr, Action::PanelMiracast));

        // botões
        let by = py + ph - 62.0;
        let b1 = Rect { x: px + 20.0, y: by, w: 150.0, h: 42.0 };
        let b2 = Rect { x: px + pw - 20.0 - 120.0, y: by, w: 120.0, h: 42.0 };
        let h1 = self.hover == Some(Action::PanelRescan);
        c.rrect(b1.x, b1.y, b1.w, b1.h, 13.0, rgb(if h1 { 0x2e2e2e } else { 0x262626 }));
        let label = if self.scanning { "Procurando…" } else { "Procurar TVs" };
        c.text_center(b1.x + b1.w / 2.0, b1.y + 26.5, 14.0, Weight::Semibold, rgb(TEXT), label);
        let h2 = self.hover == Some(Action::PanelClose);
        c.rrect_gradient(b2.x, b2.y, b2.w, b2.h, 13.0, (b2.x, 0.0), (b2.x + b2.w, 0.0),
            &[(0.0, rgb(if h2 { 0xf3e2c4 } else { 0xe6cfa6 })), (1.0, rgb(if h2 { 0xc49d66 } else { ACCENT_DEEP }))]);
        c.text_center(b2.x + b2.w / 2.0, b2.y + 26.5, 14.0, Weight::Semibold, rgb(0x241a0c), "Pronto");
        self.hits.push((b1, Action::PanelRescan));
        self.hits.push((b2, Action::PanelClose));
    }
}

// ------------------------------------------------------------------ janela

impl App {
    fn redraw(&mut self) {
        let Some(window) = self.window.clone() else { return };
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
        let Some(mut c) = self.canvas.take() else { return };
        c.resize(size.width, size.height, window.scale_factor() as f32);
        self.render(&mut c);
        if let Some(surface) = self.surface.as_mut() {
            if surface.resize(w, h).is_ok() {
                if let Ok(mut buf) = surface.buffer_mut() {
                    for (dst, px) in buf.iter_mut().zip(c.pix.data().chunks_exact(4)) {
                        *dst = (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
                    }
                    let _ = buf.present();
                }
            }
        }
        self.canvas = Some(c);
    }

    fn update_hover(&mut self) {
        let h = if self.dragging { Some(Action::Slider) } else { self.hit_test(self.mouse) };
        if h != self.hover {
            self.hover = h;
            if let Some(w) = &self.window {
                let clickable = h.is_some_and(|a| !matches!(a, Action::Backdrop | Action::Noop));
                w.set_cursor(if clickable { CursorIcon::Pointer } else { CursorIcon::Default });
                w.request_redraw();
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("DLNA Mirror")
            .with_inner_size(LogicalSize::new(W as f64, H as f64))
            .with_resizable(false)
            .with_theme(Some(Theme::Dark));
        let window = match el.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("não consegui abrir a janela: {e}");
                el.exit();
                return;
            }
        };
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer: contexto");
        let surface = softbuffer::Surface::new(&context, window.clone()).expect("softbuffer: superfície");
        let size = window.inner_size();
        let fonts = self.fonts.take().expect("fontes carregadas");
        self.canvas = Some(Canvas::new(size.width, size.height, window.scale_factor() as f32, fonts));
        self.surface = Some(surface);
        self.window = Some(window.clone());
        window.request_redraw();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let scale = self.window.as_ref().map(|w| w.scale_factor() as f32).unwrap_or(1.0);
        match event {
            WindowEvent::CloseRequested => {
                if let Some(s) = self.session.take() {
                    let _ = s.stop(); // manda Stop para a TV antes de sair
                }
                el.exit();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = (position.x as f32 / scale, position.y as f32 / scale);
                if self.dragging {
                    self.set_bitrate_from_x(self.mouse.0);
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
                self.update_hover();
            }
            WindowEvent::CursorLeft { .. } => {
                self.mouse = (-1.0, -1.0);
                self.update_hover();
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let hit = self.hit_test(self.mouse);
                match state {
                    ElementState::Pressed => {
                        self.pressed = hit;
                        if hit == Some(Action::Slider) && self.menu.is_none() && !self.panel {
                            self.dragging = true;
                            self.set_bitrate_from_x(self.mouse.0);
                        }
                    }
                    ElementState::Released => {
                        if self.dragging {
                            self.dragging = false;
                            self.schedule_apply();
                        } else if let Some(a) = hit.filter(|a| Some(*a) == self.pressed) {
                            self.click(a);
                        }
                        self.pressed = None;
                    }
                }
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if event.logical_key == Key::Named(NamedKey::Escape) {
                    self.menu = None;
                    self.panel = false;
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let before = (self.phase, self.scanning, self.tvs.len(), self.error.clone());
        self.tick();
        let changed = before != (self.phase, self.scanning, self.tvs.len(), self.error.clone());
        if self.animating() {
            el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(50)));
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        } else {
            el.set_control_flow(ControlFlow::Wait);
            if changed {
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
        }
    }
}

/// Abre a janela principal.
pub fn run(args: Args) -> Result<()> {
    let fonts = Fonts::load_system()?;
    let event_loop = EventLoop::new().context("não consegui iniciar o loop de eventos")?;
    let mut app = App::new(args);
    app.fonts = Some(fonts);
    app.rescan();
    event_loop.run_app(&mut app).context("erro na janela")?;
    if let Some(s) = app.session.take() {
        let _ = s.stop();
    }
    Ok(())
}

/// Renderiza a interface com dados de demonstração num PNG (para conferir o layout).
pub fn snapshot(args: &Args, path: &Path) -> Result<()> {
    let fonts = Fonts::load_system()?;
    let mut app = App::new(args.clone());
    app.tvs = vec![Renderer {
        name: "Samsung AU7700 70 TV".into(),
        manufacturer: "Samsung Electronics".into(),
        model: "UN70AU7700GXZD".into(),
        location: "http://192.168.15.5:9197/dmr".into(),
        ip: "192.168.15.5".parse().unwrap(),
        control_url: String::new(),
        service_type: String::new(),
    }];
    app.monitors = vec![MonitorInfo { index: 0, name: "\\\\.\\DISPLAY1".into(), width: 2560, height: 1080, primary: true }];
    app.monitor_idx = 0;
    app.t0 = Instant::now() - Duration::from_millis(1300);
    match args.gui_state.as_str() {
        "idle" => {}
        "menu" => app.menu = Some(Tile::Resolution),
        "panel" => app.panel = true,
        _ => {
            app.phase = Phase::Streaming;
            let mut tp = crate::compose::TestPattern::new(1920, 1080);
            for _ in 0..40 {
                tp.render();
            }
            let (frame, _) = tp.render();
            let mut small = Pixmap::new(384, 216).unwrap();
            small.draw_pixmap(0, 0, frame.as_ref(), &tiny_skia::PixmapPaint {
                quality: tiny_skia::FilterQuality::Bilinear, ..Default::default()
            }, tiny_skia::Transform::from_scale(0.2, 0.2), None);
            app.preview = Some(small);
            app.demo_status = Some("Transmitindo · 30 fps".into());
        }
    }
    let scale = 2.0;
    let mut canvas = Canvas::new((W * scale) as u32, (H * scale) as u32, scale, fonts);
    app.mouse = (-1.0, -1.0);
    app.render(&mut canvas); // 1ª passada registra as áreas clicáveis
    if args.gui_state == "menu" {
        app.hover = Some(Action::Pick(Tile::Resolution, 1));
    }
    app.render(&mut canvas);
    canvas.pix.save_png(path).context("salvando PNG")?;
    println!("snapshot salvo em {}", path.display());
    Ok(())
}
