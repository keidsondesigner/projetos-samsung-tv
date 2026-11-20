//! Interface do controle remoto (winit + softbuffer), toda desenhada com tiny-skia.
//! Mesmo visual do dlna-mirror: painel escuro, cards arredondados, destaque bege.

use anyhow::{Context, Result};
use std::num::NonZeroU32;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Theme, Window, WindowId};

use crate::automation;
use crate::config::{Config, Schedule};
use crate::draw::{Canvas, Fonts, Icon, Weight, rgb, rgba};
use crate::tv::{self, App as TvApp, Cmd, DeviceInfo, Event as TvEvent, Status, Target};
use crate::upnp::{self, AudioCmd, AudioEvent, FoundTv};

// ------------------------------------------------------------------ tema

const W: f32 = 480.0;
const H: f32 = 744.0;
const PAD: f32 = 20.0;

const BG: u32 = 0x0e0e0e;
const CARD: u32 = 0x1b1b1b;
const CARD_HOVER: u32 = 0x232323;
const CARD_PRESS: u32 = 0x2b2924;
const BORDER: u32 = 0x272727;
const TEXT: u32 = 0xf3f1ee;
const SOFT: u32 = 0xd8d2ca;
const MUTED: u32 = 0x8f8a84;
const ACCENT: u32 = 0xd9bf94;
const ACCENT_DEEP: u32 = 0xa88553;
const GOOD: u32 = 0x86c095;
const BAD: u32 = 0xe08070;

// D-pad
const DPAD_C: (f32, f32) = (W / 2.0, 206.0);
const DPAD_R: f32 = 108.0;
const OK_R: f32 = 42.0;
const DIRS: [(&str, Icon); 4] = [
    ("KEY_UP", Icon::ChevronUp),
    ("KEY_RIGHT", Icon::ChevronRight),
    ("KEY_DOWN", Icon::ChevronDown),
    ("KEY_LEFT", Icon::ChevronLeft),
];

const NUMPAD: [(&str, &str); 12] = [
    ("1", "KEY_1"),
    ("2", "KEY_2"),
    ("3", "KEY_3"),
    ("4", "KEY_4"),
    ("5", "KEY_5"),
    ("6", "KEY_6"),
    ("7", "KEY_7"),
    ("8", "KEY_8"),
    ("9", "KEY_9"),
    ("CH −", "KEY_CHDOWN"),
    ("0", "KEY_0"),
    ("CH +", "KEY_CHUP"),
];
const MORE_KEYS: [(&str, &str, Icon); 4] = [
    ("Informações", "KEY_INFO", Icon::Info),
    ("Ferramentas", "KEY_TOOLS", Icon::Sliders),
    ("Sair do app", "KEY_EXIT", Icon::Back),
    ("Guia de programação", "KEY_GUIDE", Icon::Apps),
];
const COLOR_KEYS: [(&str, u32); 4] =
    [("KEY_RED", 0xd9534f), ("KEY_GREEN", 0x5cb85c), ("KEY_YELLOW", 0xe8c547), ("KEY_CYAN", 0x4a8fd9)];

#[derive(Clone, Copy, PartialEq, Debug)]
enum TextMode {
    Tv,
    Ip,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Overlay {
    Apps,
    Numbers,
    More,
    Text(TextMode),
    Settings,
    TvPicker,
    Automations,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Power,
    Key(&'static str),
    VolDown,
    VolUp,
    Slider,
    Mute,
    Open(Overlay),
    Close,
    Backdrop,
    Noop,
    LaunchApp(usize),
    RefreshApps,
    PickTv(usize),
    Rescan,
    ManualIp,
    Repair,
    SendText,
    /// Automações: regra 0 = ligar, 1 = desligar.
    AutoToggle(usize),
    AutoDay(usize, usize),
    AutoHour(usize, bool),
    AutoMinute(usize, bool),
    AutoSave,
}

impl Action {
    /// Ações que repetem enquanto o botão do mouse fica pressionado.
    fn repeats(self) -> bool {
        matches!(self, Action::VolDown | Action::VolUp | Action::AutoHour(..) | Action::AutoMinute(..))
            || matches!(self, Action::Key(k) if k.starts_with("KEY_UP") || k == "KEY_DOWN" || k == "KEY_LEFT" || k == "KEY_RIGHT" || k.starts_with("KEY_CH"))
    }
}

#[derive(Clone, Copy)]
enum Shape {
    Rect { x: f32, y: f32, w: f32, h: f32 },
    Circle { cx: f32, cy: f32, r: f32 },
    /// Quadrante do D-pad: 0 = cima, 1 = direita, 2 = baixo, 3 = esquerda.
    Sector { dir: usize },
}

impl Shape {
    fn rect(x: f32, y: f32, w: f32, h: f32) -> Self {
        Shape::Rect { x, y, w, h }
    }

    fn contains(&self, p: (f32, f32)) -> bool {
        match *self {
            Shape::Rect { x, y, w, h } => p.0 >= x && p.0 < x + w && p.1 >= y && p.1 < y + h,
            Shape::Circle { cx, cy, r } => (p.0 - cx).powi(2) + (p.1 - cy).powi(2) <= r * r,
            Shape::Sector { dir } => {
                let (dx, dy) = (p.0 - DPAD_C.0, p.1 - DPAD_C.1);
                let d = (dx * dx + dy * dy).sqrt();
                if !(OK_R..=DPAD_R).contains(&d) {
                    return false;
                }
                let quadrant = if dx.abs() > dy.abs() {
                    if dx > 0.0 { 1 } else { 3 }
                } else if dy < 0.0 {
                    0
                } else {
                    2
                };
                quadrant == dir
            }
        }
    }
}

/// Mensagens das threads para a interface.
enum Msg {
    Tv(TvEvent),
    Audio(AudioEvent),
    Found(Vec<FoundTv>),
    AutoApplied(Result<String, String>),
}

pub struct App {
    cfg: Config,
    status: Status,
    info: Option<DeviceInfo>,
    apps: Vec<TvApp>,
    apps_from_tv: bool,
    apps_scroll: usize,
    found: Vec<FoundTv>,
    scanning: bool,
    volume: Option<u32>,
    mute: Option<bool>,
    ignore_audio_until: Instant,
    ime_active: bool,
    overlay: Option<Overlay>,
    text: String,
    notice: Option<(String, Instant)>,
    playing: bool,
    // automações (rascunho enquanto a tela está aberta)
    auto_draft: [Schedule; 2],
    auto_msg: Option<(String, bool)>,
    auto_busy: bool,
    auto_last: Option<String>,
    // canais
    tv_tx: Sender<Cmd>,
    audio_tx: Sender<AudioCmd>,
    msg_tx: Sender<Msg>,
    msg_rx: Receiver<Msg>,
    proxy: Option<EventLoopProxy<()>>,
    refresh_audio_at: Option<Instant>,
    // interação
    hits: Vec<(Shape, Action)>,
    mouse: (f32, f32),
    hover: Option<Action>,
    pressed: Option<Action>,
    repeat_at: Option<Instant>,
    dragging: bool,
    mods: ModifiersState,
    t0: Instant,
    // janela
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    canvas: Option<Canvas>,
    fonts: Option<Fonts>,
}

impl App {
    fn new(cfg: Config, tv_tx: Sender<Cmd>, audio_tx: Sender<AudioCmd>, msg_tx: Sender<Msg>, msg_rx: Receiver<Msg>) -> Self {
        Self {
            status: if cfg.ip.is_some() { Status::Connecting } else { Status::NoTarget },
            cfg,
            info: None,
            apps: Vec::new(),
            apps_from_tv: false,
            apps_scroll: 0,
            found: Vec::new(),
            scanning: false,
            volume: None,
            mute: None,
            ignore_audio_until: Instant::now(),
            ime_active: false,
            overlay: None,
            text: String::new(),
            notice: None,
            playing: true,
            auto_draft: [Schedule::default_on(), Schedule::default_off()],
            auto_msg: None,
            auto_busy: false,
            auto_last: None,
            tv_tx,
            audio_tx,
            msg_tx,
            msg_rx,
            proxy: None,
            refresh_audio_at: None,
            hits: Vec::new(),
            mouse: (-1.0, -1.0),
            hover: None,
            pressed: None,
            repeat_at: None,
            dragging: false,
            mods: ModifiersState::empty(),
            t0: Instant::now(),
            window: None,
            surface: None,
            canvas: None,
            fonts: None,
        }
    }

    fn wake_fn(&self) -> impl Fn() + Send + Clone + 'static {
        let proxy = self.proxy.clone();
        move || {
            if let Some(p) = &proxy {
                let _ = p.send_event(());
            }
        }
    }

    fn target(&self) -> Option<Target> {
        self.cfg.ip.clone().map(|ip| Target { ip, mac: self.cfg.mac.clone(), token: self.cfg.token.clone() })
    }

    fn connected(&self) -> bool {
        self.status == Status::Connected
    }

    fn notice(&mut self, s: impl Into<String>) {
        self.notice = Some((s.into(), Instant::now()));
    }

    // ------------------------------------------------------------- ações

    fn rescan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let tx = self.msg_tx.clone();
        let wake = self.wake_fn();
        thread::spawn(move || {
            let found = upnp::discover(Duration::from_secs(3));
            let _ = tx.send(Msg::Found(found));
            wake();
        });
    }

    fn choose_tv(&mut self, ip: String, name: Option<String>) {
        if self.cfg.ip.as_deref() != Some(ip.as_str()) {
            self.cfg.ip = Some(ip.clone());
            self.cfg.name = name;
            self.cfg.mac = None;
            self.cfg.token = None;
            self.cfg.save();
            self.info = None;
            self.apps.clear();
            self.apps_from_tv = false;
            self.volume = None;
            self.mute = None;
        }
        if let Some(t) = self.target() {
            let _ = self.tv_tx.send(Cmd::SetTarget(t));
        }
        let _ = self.audio_tx.send(AudioCmd::SetTv(Some(ip)));
    }

    fn key(&mut self, k: &'static str) {
        if !self.connected() {
            self.notice(match &self.status {
                Status::AwaitingApproval => "Aceite o pedido de permissão na TV primeiro",
                Status::Denied => "A TV recusou: abra Ajustes › Parear de novo",
                _ => "TV não conectada",
            });
            return;
        }
        let _ = self.tv_tx.send(Cmd::Key(k));
        if matches!(k, "KEY_VOLUP" | "KEY_VOLDOWN" | "KEY_MUTE") {
            self.refresh_audio_at = Some(Instant::now() + Duration::from_millis(450));
        }
    }

    fn vol_step(&mut self, up: bool) {
        // a tecla mostra a barra de volume na TV; o número é ajustado na hora
        if let Some(v) = self.volume.as_mut() {
            *v = if up { (*v + 1).min(100) } else { v.saturating_sub(1) };
            self.ignore_audio_until = Instant::now() + Duration::from_millis(900);
        }
        self.key(if up { "KEY_VOLUP" } else { "KEY_VOLDOWN" });
    }

    fn toggle_mute(&mut self) {
        match self.mute {
            Some(m) => {
                self.mute = Some(!m);
                self.ignore_audio_until = Instant::now() + Duration::from_millis(1200);
                let _ = self.audio_tx.send(AudioCmd::SetMute(!m));
            }
            None => self.key("KEY_MUTE"),
        }
    }

    fn slider_track(&self) -> (f32, f32, f32, f32) {
        (72.0, 500.0, W - 144.0, 44.0)
    }

    fn set_volume_from_x(&mut self, x: f32) {
        let (tx, _, tw, _) = self.slider_track();
        let t = ((x - tx - 16.0) / (tw - 32.0)).clamp(0.0, 1.0);
        let v = (t * 100.0).round() as u32;
        if self.volume != Some(v) {
            self.volume = Some(v);
            self.ignore_audio_until = Instant::now() + Duration::from_millis(1500);
            let _ = self.audio_tx.send(AudioCmd::SetVolume(v));
        }
    }

    fn open_text(&mut self, mode: TextMode) {
        self.text = match mode {
            TextMode::Ip => self.cfg.ip.clone().unwrap_or_default(),
            TextMode::Tv => String::new(),
        };
        self.overlay = Some(Overlay::Text(mode));
    }

    fn submit_text(&mut self) {
        match self.overlay {
            Some(Overlay::Text(TextMode::Tv)) => {
                if self.connected() {
                    let _ = self.tv_tx.send(Cmd::Text(self.text.clone()));
                    let _ = self.tv_tx.send(Cmd::TextEnd);
                    self.notice("Texto enviado para a TV");
                } else {
                    self.notice("TV não conectada");
                }
                self.overlay = None;
            }
            Some(Overlay::Text(TextMode::Ip)) => {
                let ip = self.text.trim().to_string();
                if ip.parse::<std::net::Ipv4Addr>().is_ok() {
                    self.overlay = None;
                    self.choose_tv(ip, None);
                } else {
                    self.notice("IP inválido (ex.: 192.168.15.5)");
                }
            }
            _ => {}
        }
    }

    fn click(&mut self, a: Action) {
        match a {
            Action::Power => {
                if self.cfg.ip.is_none() {
                    self.overlay = Some(Overlay::TvPicker);
                    self.rescan();
                } else {
                    let _ = self.tv_tx.send(Cmd::Power);
                }
            }
            Action::Key(k) => {
                if matches!(k, "KEY_PLAY") {
                    self.playing = true;
                } else if k == "KEY_PAUSE" {
                    self.playing = false;
                }
                self.key(k)
            }
            Action::VolDown => self.vol_step(false),
            Action::VolUp => self.vol_step(true),
            Action::Slider => {}
            Action::Mute => self.toggle_mute(),
            Action::Open(o) => {
                if self.overlay == Some(o) {
                    self.overlay = None;
                } else {
                    match o {
                        Overlay::Text(m) => self.open_text(m),
                        Overlay::TvPicker => {
                            self.overlay = Some(o);
                            if self.found.is_empty() {
                                self.rescan();
                            }
                        }
                        Overlay::Apps => {
                            self.overlay = Some(o);
                            self.apps_scroll = 0;
                            if !self.apps_from_tv && self.connected() {
                                let _ = self.tv_tx.send(Cmd::RefreshApps);
                            }
                        }
                        Overlay::Automations => {
                            self.auto_draft = [self.cfg.power_on, self.cfg.power_off];
                            self.auto_msg = None;
                            self.auto_last = automation::last_run();
                            self.overlay = Some(o);
                        }
                        _ => self.overlay = Some(o),
                    }
                }
            }
            Action::Close | Action::Backdrop => self.overlay = None,
            Action::Noop => {}
            Action::LaunchApp(i) => {
                let list = self.app_list();
                if let Some(app) = list.get(i) {
                    if self.connected() {
                        let _ = self.tv_tx.send(Cmd::Launch { id: app.id.clone(), app_type: app.app_type });
                        self.notice(format!("Abrindo {}…", app.name));
                        self.overlay = None;
                    } else {
                        self.notice("TV não conectada");
                    }
                }
            }
            Action::RefreshApps => {
                if self.connected() {
                    let _ = self.tv_tx.send(Cmd::RefreshApps);
                    self.notice("Pedindo a lista de apps à TV…");
                }
            }
            Action::PickTv(i) => {
                if let Some(tv) = self.found.get(i).cloned() {
                    self.overlay = None;
                    self.choose_tv(tv.ip, Some(tv.name));
                }
            }
            Action::Rescan => self.rescan(),
            Action::ManualIp => self.open_text(TextMode::Ip),
            Action::Repair => {
                self.cfg.token = None;
                self.cfg.save();
                let _ = self.tv_tx.send(Cmd::Repair);
                self.overlay = None;
                self.notice("Pedindo permissão de novo — aceite na TV");
            }
            Action::SendText => self.submit_text(),
            Action::AutoToggle(r) => {
                self.auto_draft[r].enabled = !self.auto_draft[r].enabled;
                self.auto_msg = None;
            }
            Action::AutoDay(r, d) => {
                self.auto_draft[r].days[d] = !self.auto_draft[r].days[d];
                self.auto_draft[r].enabled = true;
                self.auto_msg = None;
            }
            Action::AutoHour(r, up) => {
                let h = &mut self.auto_draft[r].hour;
                *h = if up { (*h + 1) % 24 } else { (*h + 23) % 24 };
                self.auto_draft[r].enabled = true;
            }
            Action::AutoMinute(r, up) => {
                let m = &mut self.auto_draft[r].minute;
                *m = if up { (*m / 5 * 5 + 5) % 60 } else { (*m / 5 * 5 + 55) % 60 };
                self.auto_draft[r].enabled = true;
            }
            Action::AutoSave => self.save_automations(),
        }
    }

    fn save_automations(&mut self) {
        if self.auto_busy {
            return;
        }
        for (i, s) in self.auto_draft.iter().enumerate() {
            if s.enabled && !s.days.iter().any(|d| *d) {
                let which = if i == 0 { "Ligar" } else { "Desligar" };
                self.auto_msg = Some((format!("{which}: escolha ao menos um dia"), false));
                return;
            }
        }
        if self.auto_draft[0].enabled && self.cfg.mac.is_none() {
            // não bloqueia: só avisa
            self.notice("Aviso: o MAC da TV ainda não é conhecido — conecte com a TV ligada uma vez");
        }
        self.auto_busy = true;
        self.auto_msg = Some(("Gravando no Agendador do Windows…".into(), true));
        let [on, off] = self.auto_draft;
        let (tx, wake) = (self.msg_tx.clone(), self.wake_fn());
        thread::spawn(move || {
            let r = automation::apply(&on, &off).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::AutoApplied(r));
            wake();
        });
    }

    fn app_list(&self) -> Vec<TvApp> {
        if self.apps.is_empty() { tv::fallback_apps() } else { self.apps.clone() }
    }

    fn handle_msgs(&mut self) {
        while let Ok(m) = self.msg_rx.try_recv() {
            match m {
                Msg::Tv(TvEvent::Status(s)) => {
                    if s != Status::Connected {
                        self.ime_active = false;
                    }
                    self.status = s;
                }
                Msg::Tv(TvEvent::Info(info)) => {
                    let mut dirty = false;
                    if info.mac.is_some() && info.mac != self.cfg.mac {
                        self.cfg.mac = info.mac.clone();
                        dirty = true;
                    }
                    if self.cfg.name.as_deref() != Some(info.name.as_str()) {
                        self.cfg.name = Some(info.name.clone());
                        dirty = true;
                    }
                    if dirty {
                        self.cfg.save();
                    }
                    self.info = Some(info);
                }
                Msg::Tv(TvEvent::Token(t)) => {
                    self.cfg.token = Some(t);
                    self.cfg.save();
                }
                Msg::Tv(TvEvent::Apps(apps)) => {
                    self.apps = apps;
                    self.apps_from_tv = true;
                }
                Msg::Tv(TvEvent::Ime(on)) => {
                    self.ime_active = on;
                    if on && self.overlay.is_none() {
                        self.open_text(TextMode::Tv);
                    } else if !on && self.overlay == Some(Overlay::Text(TextMode::Tv)) {
                        self.overlay = None;
                    }
                }
                Msg::Tv(TvEvent::Notice(n)) => self.notice(n),
                Msg::Audio(AudioEvent::State { volume, mute }) => {
                    if Instant::now() >= self.ignore_audio_until && !self.dragging {
                        self.volume = volume;
                        self.mute = mute;
                    } else if volume.is_none() {
                        self.volume = None;
                        self.mute = None;
                    }
                }
                Msg::AutoApplied(r) => {
                    self.auto_busy = false;
                    match r {
                        Ok(msg) => {
                            self.cfg.power_on = self.auto_draft[0];
                            self.cfg.power_off = self.auto_draft[1];
                            self.cfg.save();
                            self.auto_msg = Some((msg, true));
                        }
                        Err(e) => self.auto_msg = Some((e, false)),
                    }
                }
                Msg::Found(list) => {
                    self.scanning = false;
                    self.found = list;
                    if self.cfg.ip.is_none() {
                        if let Some(first) = self.found.first().cloned() {
                            self.choose_tv(first.ip, Some(first.name));
                        }
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        self.handle_msgs();
        if self.refresh_audio_at.is_some_and(|t| Instant::now() >= t) {
            self.refresh_audio_at = None;
            let _ = self.audio_tx.send(AudioCmd::Refresh);
        }
        // repetição enquanto o botão fica pressionado
        if let (Some(a), Some(at)) = (self.pressed, self.repeat_at) {
            if Instant::now() >= at && self.hover == Some(a) {
                self.click(a);
                self.repeat_at = Some(Instant::now() + Duration::from_millis(130));
            }
        }
        if self.notice.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(4)) {
            self.notice = None;
        }
    }

    fn animating(&self) -> bool {
        self.scanning
            || self.repeat_at.is_some()
            || self.notice.is_some()
            || self.refresh_audio_at.is_some()
            || matches!(self.status, Status::Connecting | Status::WakingUp | Status::AwaitingApproval)
            || self.auto_busy
            || matches!(self.overlay, Some(Overlay::Text(_)))
    }

    fn hit_test(&self, p: (f32, f32)) -> Option<Action> {
        self.hits.iter().rev().find(|(s, _)| s.contains(p)).map(|(_, a)| *a)
    }

    fn hit(&mut self, s: Shape, a: Action) {
        self.hits.push((s, a));
    }

    /// Cor de tecla dentro de painéis (mais clara que o fundo do painel).
    fn key_fill(&self, a: Action) -> u32 {
        if self.pressed == Some(a) && self.hover == Some(a) {
            CARD_PRESS
        } else if self.hover == Some(a) {
            0x2f2f2f
        } else {
            0x252525
        }
    }

    fn fill_for(&self, a: Action) -> u32 {
        if self.pressed == Some(a) && self.hover == Some(a) {
            CARD_PRESS
        } else if self.hover == Some(a) {
            CARD_HOVER
        } else {
            CARD
        }
    }

    // ------------------------------------------------------------- desenho

    fn status_line(&self) -> (String, u32, bool) {
        if let Some((n, _)) = &self.notice {
            return (n.clone(), SOFT, false);
        }
        let ip = self.cfg.ip.clone().unwrap_or_default();
        match &self.status {
            Status::NoTarget if self.scanning => ("Procurando TVs na rede…".into(), MUTED, false),
            Status::NoTarget => ("Nenhuma TV — clique no nome para escolher".into(), MUTED, false),
            Status::Connecting => ("Conectando…".into(), MUTED, false),
            Status::AwaitingApproval => ("Aceite o pedido na TV com o controle físico".into(), ACCENT, false),
            Status::Connected if self.info.as_ref().and_then(|i| i.power_state.as_deref()) == Some("standby") => {
                (format!("Conectado · tela em espera · {ip}"), GOOD, true)
            }
            Status::Connected => (format!("Conectado · {ip}"), GOOD, true),
            Status::Denied => ("Permissão negada na TV — Ajustes › Parear de novo".into(), BAD, false),
            Status::WakingUp => ("Ligando a TV…".into(), ACCENT, false),
            Status::Offline(m) => (m.clone(), MUTED, false),
        }
    }

    fn render(&mut self, c: &mut Canvas) {
        let t = self.t0.elapsed().as_secs_f32();
        self.hits.clear();
        c.clear(rgb(BG));
        let live = self.connected();

        // ---------------------------------------------------- cabeçalho
        c.icon(Icon::Tv, PAD, 27.0, 20.0, rgb(ACCENT));
        let label_w = c.text(PAD + 30.0, 42.0, 14.0, Weight::Regular, rgb(MUTED), "TV");
        let name_x = PAD + 30.0 + label_w + 8.0;
        let (name, color) = match (&self.info, &self.cfg.name, &self.cfg.ip) {
            (Some(i), _, _) => (i.name.clone(), TEXT),
            (None, Some(n), _) => (n.clone(), TEXT),
            (None, None, Some(ip)) => (ip.clone(), TEXT),
            _ if self.scanning => ("Procurando…".into(), MUTED),
            _ => ("Escolher TV".into(), MUTED),
        };
        let name = c.ellipsize(15.0, Weight::Semibold, &name, W - name_x - 110.0);
        let nw = c.text(name_x, 42.0, 15.0, Weight::Semibold, rgb(color), &name);
        c.icon(Icon::ChevronDown, name_x + nw + 4.0, 29.0, 14.0, rgb(MUTED));
        self.hit(Shape::rect(PAD - 6.0, 16.0, name_x + nw + 28.0 - PAD, 40.0), Action::Open(Overlay::TvPicker));

        // botão liga/desliga
        let (px, py, pr) = (W - PAD - 24.0, 37.0, 24.0);
        if live {
            for i in 0..4 {
                c.circle(px, py, pr + 2.0 + i as f32 * 3.0, rgba(ACCENT, 0.10 - i as f32 * 0.022));
            }
            c.rrect_gradient(px - pr, py - pr, 2.0 * pr, 2.0 * pr, pr, (px - pr, py - pr), (px + pr, py + pr),
                &[(0.0, rgb(0xf0dcb8)), (1.0, rgb(ACCENT_DEEP))]);
            c.icon(Icon::Power, px - 11.0, py - 12.0, 22.0, rgb(0x241a0c));
        } else {
            c.circle(px, py, pr, rgb(self.fill_for(Action::Power)));
            c.circle_stroke(px, py, pr - 0.5, rgb(0x343434), 1.0);
            c.icon(Icon::Power, px - 11.0, py - 12.0, 22.0, rgb(ACCENT));
            if matches!(self.status, Status::Connecting | Status::WakingUp | Status::AwaitingApproval) {
                let a0 = t * 5.0;
                c.arc_stroke(px, py, pr - 0.5, a0, a0 + 1.6, rgb(ACCENT), 2.0);
            }
        }
        self.hit(Shape::Circle { cx: px, cy: py, r: pr + 2.0 }, Action::Power);

        // ---------------------------------------------------- D-pad
        self.draw_dpad(c, live);

        // botões nos cantos do D-pad
        let corners = [
            (PAD + 30.0, 128.0, Icon::Source, "Fonte", "KEY_SOURCE"),
            (W - PAD - 30.0, 128.0, Icon::Menu, "Menu", "KEY_MENU"),
            (PAD + 30.0, 284.0, Icon::Back, "Voltar", "KEY_RETURN"),
            (W - PAD - 30.0, 284.0, Icon::Home, "Início", "KEY_HOME"),
        ];
        for (cx, cy, icon, label, key) in corners {
            let a = Action::Key(key);
            c.circle(cx, cy, 26.0, rgb(self.fill_for(a)));
            c.circle_stroke(cx, cy, 25.5, rgb(BORDER), 1.0);
            c.icon(icon, cx - 11.0, cy - 11.0, 22.0, rgb(if live { SOFT } else { 0x6a6560 }));
            c.text_center(cx, cy + 44.0, 11.5, Weight::Regular, rgb(MUTED), label);
            self.hit(Shape::Circle { cx, cy, r: 28.0 }, a);
        }

        // ---------------------------------------------------- mídia
        let my = 350.0;
        let mw = (W - 2.0 * PAD - 3.0 * 10.0) / 4.0;
        let media = [
            (Icon::Rewind, "KEY_REWIND"),
            (Icon::Play, "KEY_PLAY"),
            (Icon::Pause, "KEY_PAUSE"),
            (Icon::FastForward, "KEY_FF"),
        ];
        for (i, (icon, key)) in media.into_iter().enumerate() {
            let x = PAD + i as f32 * (mw + 10.0);
            let a = Action::Key(key);
            c.rrect(x, my, mw, 48.0, 16.0, rgb(self.fill_for(a)));
            let active = (key == "KEY_PLAY" && self.playing) || (key == "KEY_PAUSE" && !self.playing);
            let col = if !live { 0x6a6560 } else if active { ACCENT } else { SOFT };
            c.icon(icon, x + mw / 2.0 - 10.0, my + 14.0, 20.0, rgb(col));
            self.hit(Shape::rect(x, my, mw, 48.0), a);
        }

        // ---------------------------------------------------- volume
        // com a TV fora do ar o último volume lido não vale mais
        let volume = if live { self.volume } else { None };
        let big = volume.map(|v| v.to_string()).unwrap_or_else(|| "--".into());
        let bw = c.text(PAD - 2.0, 476.0, 64.0, Weight::Light, rgb(TEXT), &big);
        c.text(PAD + bw + 6.0, 476.0, 18.0, Weight::Regular, rgb(MUTED), "Volume");

        let mute_on = live && self.mute.unwrap_or(false);
        let mr = (W - PAD - 190.0, 424.0, 190.0, 54.0);
        c.rrect(mr.0, mr.1, mr.2, mr.3, 15.0, rgb(self.fill_for(Action::Mute)));
        c.icon(if mute_on { Icon::VolumeMute } else { Icon::Volume }, mr.0 + 16.0, mr.1 + 16.0, 22.0,
            rgb(if mute_on { ACCENT } else { MUTED }));
        c.text(mr.0 + 50.0, mr.1 + 33.0, 15.0, Weight::Regular, rgb(TEXT), "Mudo");
        self.draw_toggle(c, mr.0 + mr.2 - 16.0 - 46.0, mr.1 + 16.0, mute_on, !live || self.mute.is_none());
        self.hit(Shape::rect(mr.0, mr.1, mr.2, mr.3), Action::Mute);

        // slider
        let (tx, ty, tw, th) = self.slider_track();
        let cy = ty + th / 2.0;
        for (cx, act, icon) in [(PAD + 20.0, Action::VolDown, Icon::Minus), (W - PAD - 20.0, Action::VolUp, Icon::Plus)] {
            c.circle(cx, cy, 20.0, rgb(self.fill_for(act)));
            c.circle_stroke(cx, cy, 19.5, rgb(BORDER), 1.0);
            c.icon(icon, cx - 10.0, cy - 10.0, 20.0, rgb(TEXT));
            self.hit(Shape::Circle { cx, cy, r: 22.0 }, act);
        }
        c.rrect(tx, ty, tw, th, 14.0, rgb(0x141414));
        c.rrect_stroke(tx, ty, tw, th, 14.0, rgb(0x222222), 1.0);
        if let Some(v) = volume {
            let thumb_x = tx + 16.0 + v as f32 / 100.0 * (tw - 32.0);
            c.rrect_gradient(tx, ty, thumb_x - tx + 8.0, th, 14.0, (tx, 0.0), (thumb_x + 8.0, 0.0),
                &[(0.0, rgb(0x262320)), (1.0, rgb(0x7a6b59))]);
            let (kw, kh) = (28.0, 34.0);
            c.shadow(thumb_x - kw / 2.0, cy - kh / 2.0 + 2.0, kw, kh, 9.0, 5.0, rgba(0x000000, 0.45));
            c.rrect_gradient(thumb_x - kw / 2.0, cy - kh / 2.0, kw, kh, 9.0, (0.0, cy - kh / 2.0), (0.0, cy + kh / 2.0),
                &[(0.0, rgb(0xf2ede6)), (1.0, rgb(0xd8d0c4))]);
            self.hit(Shape::rect(tx, ty - 6.0, tw, th + 12.0), Action::Slider);
        } else if live {
            // TV conectada mas sem volume via UPnP: os botões − + mandam VOL−/VOL+
            c.text_center(tx + tw / 2.0, cy + 5.0, 12.5, Weight::Regular, rgb(0x5f5a55), "use − e + para o volume");
        }
        c.text(tx + 14.0, ty + th + 20.0, 12.0, Weight::Regular, rgb(MUTED), "0");
        c.text_right(tx + tw - 14.0, ty + th + 20.0, 12.0, Weight::Regular, rgb(MUTED), "100");

        // ---------------------------------------------------- blocos
        let tyy = 584.0;
        let tw4 = (W - 2.0 * PAD - 3.0 * 10.0) / 4.0;
        let apps_value = if self.apps_from_tv { format!("{} apps", self.apps.len()) } else { "Abrir".into() };
        let tiles = [
            (Icon::Apps, "Apps", apps_value, Action::Open(Overlay::Apps), true),
            (Icon::Hash, "Números", "Canais".to_string(), Action::Open(Overlay::Numbers), true),
            (Icon::Keyboard, "Teclado", "Digitar".to_string(), Action::Open(Overlay::Text(TextMode::Tv)), false),
            (Icon::More, "Mais", "Botões".to_string(), Action::Open(Overlay::More), true),
        ];
        for (i, (icon, label, value, act, chevron)) in tiles.into_iter().enumerate() {
            let x = PAD + i as f32 * (tw4 + 10.0);
            let open = matches!(act, Action::Open(o) if self.overlay == Some(o));
            c.rrect(x, tyy, tw4, 90.0, 15.0, rgb(if open { CARD_HOVER } else { self.fill_for(act) }));
            c.icon(icon, x + 14.0, tyy + 14.0, 22.0, rgb(SOFT));
            if chevron {
                c.icon(Icon::ChevronDown, x + tw4 - 26.0, tyy + 17.0, 15.0, rgb(MUTED));
            } else {
                c.circle(x + tw4 - 18.0, tyy + 24.0, 3.5, rgb(if self.ime_active { ACCENT } else { 0x4a4a4a }));
            }
            c.text(x + 14.0, tyy + 63.0, 13.0, Weight::Regular, rgb(MUTED), label);
            let value = c.ellipsize(15.0, Weight::Semibold, &value, tw4 - 24.0);
            c.text(x + 14.0, tyy + 82.0, 15.0, Weight::Semibold, rgb(TEXT), &value);
            self.hit(Shape::rect(x, tyy, tw4, 90.0), act);
        }

        // ---------------------------------------------------- rodapé
        let (status, color, ok) = self.status_line();
        c.icon(Icon::Shield, PAD - 1.0, 703.0, 17.0, rgb(if ok { GOOD } else { color }));
        let status = c.ellipsize(13.0, Weight::Regular, &status, W - 2.0 * PAD - 100.0);
        c.text(PAD + 24.0, 716.0, 13.0, Weight::Regular, rgb(if color == GOOD { 0xc9c5bf } else { color }), &status);
        let sh = self.hover == Some(Action::Open(Overlay::Settings));
        c.icon(Icon::Sliders, W - PAD - 21.0, 700.0, 21.0, rgb(if sh { TEXT } else { MUTED }));
        self.hit(Shape::rect(W - PAD - 30.0, 690.0, 36.0, 36.0), Action::Open(Overlay::Settings));
        let auto_on = self.cfg.power_on.enabled || self.cfg.power_off.enabled;
        let ah = self.hover == Some(Action::Open(Overlay::Automations));
        c.icon(Icon::Clock, W - PAD - 60.0, 699.0, 22.0, rgb(if ah { TEXT } else if auto_on { ACCENT } else { MUTED }));
        self.hit(Shape::rect(W - PAD - 66.0, 690.0, 34.0, 36.0), Action::Open(Overlay::Automations));

        // ---------------------------------------------------- camadas
        if let Some(o) = self.overlay {
            c.rrect(0.0, 0.0, W, H, 0.0, rgba(0x000000, 0.62));
            self.hit(Shape::rect(0.0, 0.0, W, H), Action::Backdrop);
            match o {
                Overlay::Apps => self.draw_apps(c),
                Overlay::Numbers => self.draw_numbers(c),
                Overlay::More => self.draw_more(c),
                Overlay::Text(m) => self.draw_text(c, m, t),
                Overlay::Settings => self.draw_settings(c),
                Overlay::TvPicker => self.draw_picker(c),
                Overlay::Automations => self.draw_automations(c),
            }
        }
    }

    fn draw_toggle(&self, c: &mut Canvas, x: f32, y: f32, on: bool, disabled: bool) {
        let (w, h) = (46.0, 22.0);
        if on {
            c.rrect_gradient(x, y, w, h, h / 2.0, (x, 0.0), (x + w, 0.0), &[(0.0, rgb(0x8a7458)), (1.0, rgb(ACCENT))]);
            c.circle(x + w - h / 2.0, y + h / 2.0, h / 2.0 - 3.0, rgb(0x1a140c));
        } else {
            c.rrect(x, y, w, h, h / 2.0, rgb(0x333333));
            c.rrect(x + 3.0, y + 3.0, 26.0, h - 6.0, (h - 6.0) / 2.0, rgb(if disabled { 0x777777 } else { 0xeeeeee }));
        }
    }

    fn draw_dpad(&mut self, c: &mut Canvas, live: bool) {
        let (cx, cy) = DPAD_C;
        c.shadow(cx - DPAD_R, cy - DPAD_R + 6.0, 2.0 * DPAD_R, 2.0 * DPAD_R, DPAD_R, 14.0, rgba(0x000000, 0.5));
        c.rrect_gradient(cx - DPAD_R, cy - DPAD_R, 2.0 * DPAD_R, 2.0 * DPAD_R, DPAD_R, (cx, cy - DPAD_R), (cx, cy + DPAD_R),
            &[(0.0, rgb(0x232323)), (1.0, rgb(0x161616))]);
        c.circle_stroke(cx, cy, DPAD_R - 0.5, rgb(BORDER), 1.0);

        let quarter = std::f32::consts::FRAC_PI_4;
        for (dir, (key, icon)) in DIRS.iter().enumerate() {
            let a = Action::Key(key);
            // ângulo central: cima = -90°, direita = 0°, baixo = 90°, esquerda = 180°
            let mid = -std::f32::consts::FRAC_PI_2 + dir as f32 * std::f32::consts::FRAC_PI_2;
            if self.hover == Some(a) || self.pressed == Some(a) {
                let col = if self.pressed == Some(a) && self.hover == Some(a) { rgba(ACCENT, 0.16) } else { rgba(0xffffff, 0.05) };
                c.ring_sector(cx, cy, OK_R + 4.0, DPAD_R - 3.0, mid - quarter + 0.03, mid + quarter - 0.03, col);
            }
            let (ix, iy) = (cx + mid.cos() * 76.0, cy + mid.sin() * 76.0);
            c.icon(*icon, ix - 13.0, iy - 13.0, 26.0, rgb(if live { TEXT } else { 0x6a6560 }));
            self.hit(Shape::Sector { dir }, a);
        }
        // divisórias sutis entre as setas
        for k in 0..4 {
            let ang = quarter + k as f32 * std::f32::consts::FRAC_PI_2;
            c.ring_sector(cx, cy, OK_R + 10.0, DPAD_R - 10.0, ang - 0.004, ang + 0.004, rgba(0xffffff, 0.06));
        }

        // OK
        let ok = Action::Key("KEY_ENTER");
        let pressed = self.pressed == Some(ok) && self.hover == Some(ok);
        c.shadow(cx - OK_R, cy - OK_R + 3.0, 2.0 * OK_R, 2.0 * OK_R, OK_R, 6.0, rgba(0x000000, 0.5));
        let (top, bottom) = if pressed { (0xd9d1c5, 0xbdb3a5) } else { (0xf2ede6, 0xd8d0c4) };
        c.rrect_gradient(cx - OK_R, cy - OK_R, 2.0 * OK_R, 2.0 * OK_R, OK_R, (cx, cy - OK_R), (cx, cy + OK_R),
            &[(0.0, rgb(top)), (1.0, rgb(bottom))]);
        c.text_center(cx, cy + 6.5, 18.0, Weight::Semibold, rgb(0x2a2420), "OK");
        self.hit(Shape::Circle { cx, cy, r: OK_R }, ok);
    }

    /// Card de painel modal com título e botão de fechar.
    fn panel(&mut self, c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, icon: Icon, title: &str) {
        c.shadow(x, y + 8.0, w, h, 20.0, 18.0, rgba(0x000000, 0.6));
        c.rrect(x, y, w, h, 20.0, rgb(0x1a1a1a));
        c.rrect_stroke(x, y, w, h, 20.0, rgb(0x2a2a2a), 1.0);
        self.hit(Shape::rect(x, y, w, h), Action::Noop);
        c.icon(icon, x + 22.0, y + 22.0, 20.0, rgb(ACCENT));
        c.text(x + 52.0, y + 38.0, 17.0, Weight::Semibold, rgb(TEXT), title);
        // fechar
        let (bx, by) = (x + w - 40.0, y + 18.0);
        let a = Action::Close;
        if self.hover == Some(a) {
            c.circle(bx + 12.0, by + 12.0, 15.0, rgb(0x2a2a2a));
        }
        c.text_center(bx + 12.0, by + 19.0, 22.0, Weight::Regular, rgb(MUTED), "×");
        self.hit(Shape::rect(bx - 4.0, by - 4.0, 32.0, 32.0), a);
    }

    fn button(&mut self, c: &mut Canvas, x: f32, y: f32, w: f32, label: &str, a: Action, primary: bool) {
        let h = 42.0;
        let hov = self.hover == Some(a);
        if primary {
            c.rrect_gradient(x, y, w, h, 13.0, (x, 0.0), (x + w, 0.0),
                &[(0.0, rgb(if hov { 0xf3e2c4 } else { 0xe6cfa6 })), (1.0, rgb(if hov { 0xc49d66 } else { ACCENT_DEEP }))]);
            c.text_center(x + w / 2.0, y + 26.5, 14.0, Weight::Semibold, rgb(0x241a0c), label);
        } else {
            c.rrect(x, y, w, h, 13.0, rgb(if hov { 0x2e2e2e } else { 0x262626 }));
            c.text_center(x + w / 2.0, y + 26.5, 14.0, Weight::Semibold, rgb(TEXT), label);
        }
        self.hit(Shape::rect(x, y, w, h), a);
    }

    fn draw_apps(&mut self, c: &mut Canvas) {
        let list = self.app_list();
        let (cols, gap, card_h) = (2usize, 10.0, 56.0);
        // altura se ajusta à quantidade de apps (com rolagem quando não cabe)
        let needed = 80.0 + list.len().div_ceil(cols) as f32 * (card_h + gap) + 70.0;
        let ph = needed.clamp(300.0, H - 128.0);
        let (px, py, pw) = (24.0, ((H - ph) / 2.0 - 20.0).max(48.0), W - 48.0);
        self.panel(c, px, py, pw, ph, Icon::Apps, "Apps da TV");
        let sub = if self.apps_from_tv { "Clique para abrir na TV" } else { "Lista padrão — conecte para ver os apps da TV" };
        c.text(px + 22.0, py + 62.0, 12.5, Weight::Regular, rgb(MUTED), sub);

        let cw = (pw - 2.0 * 18.0 - gap) / cols as f32;
        let top = py + 80.0;
        let view_h = ph - 80.0 - 70.0;
        let rows_visible = ((view_h + gap) / (card_h + gap)).floor() as usize;
        let total_rows = list.len().div_ceil(cols);
        let max_scroll = total_rows.saturating_sub(rows_visible);
        self.apps_scroll = self.apps_scroll.min(max_scroll);
        for row in 0..rows_visible {
            for col in 0..cols {
                let i = (self.apps_scroll + row) * cols + col;
                let Some(app) = list.get(i) else { continue };
                let x = px + 18.0 + col as f32 * (cw + gap);
                let y = top + row as f32 * (card_h + gap);
                let a = Action::LaunchApp(i);
                c.rrect(x, y, cw, card_h, 14.0, rgb(self.key_fill(a)));
                let hue = app.name.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
                let palette = [0x7a6b59, 0x5b6f8a, 0x6e5b8a, 0x5b8a74, 0x8a5b5b, 0x8a7d5b];
                c.circle(x + 28.0, y + card_h / 2.0, 17.0, rgb(palette[(hue % palette.len() as u32) as usize]));
                let initial: String = app.name.chars().next().map(|ch| ch.to_uppercase().collect()).unwrap_or_default();
                c.text_center(x + 28.0, y + card_h / 2.0 + 6.0, 16.0, Weight::Semibold, rgb(TEXT), &initial);
                let name = c.ellipsize(14.0, Weight::Regular, &app.name, cw - 62.0);
                c.text(x + 54.0, y + card_h / 2.0 + 5.0, 14.0, Weight::Regular, rgb(TEXT), &name);
                self.hit(Shape::rect(x, y, cw, card_h), a);
            }
        }
        let by = py + ph - 60.0;
        if max_scroll > 0 {
            let info = format!("{}–{} de {} · role para ver mais", self.apps_scroll * cols + 1,
                ((self.apps_scroll + rows_visible) * cols).min(list.len()), list.len());
            c.text(px + 22.0, by + 26.0, 12.0, Weight::Regular, rgb(MUTED), &info);
        }
        self.button(c, px + pw - 20.0 - 130.0, by, 130.0, "Atualizar", Action::RefreshApps, false);
    }

    fn draw_numbers(&mut self, c: &mut Canvas) {
        let (px, py, pw, ph) = (40.0, 160.0, W - 80.0, 400.0);
        self.panel(c, px, py, pw, ph, Icon::Hash, "Números e canais");
        let (gap, kh) = (10.0, 56.0);
        let kw = (pw - 2.0 * 20.0 - 2.0 * gap) / 3.0;
        for (i, (label, key)) in NUMPAD.iter().enumerate() {
            let (row, col) = (i / 3, i % 3);
            let x = px + 20.0 + col as f32 * (kw + gap);
            let y = py + 68.0 + row as f32 * (kh + gap);
            let a = Action::Key(key);
            c.rrect(x, y, kw, kh, 14.0, rgb(self.key_fill(a)));
            let size = if label.len() > 1 { 15.0 } else { 22.0 };
            let col_txt = if label.starts_with("CH") { ACCENT } else { TEXT };
            c.text_center(x + kw / 2.0, y + kh / 2.0 + size * 0.36, size, Weight::Regular, rgb(col_txt), label);
            self.hit(Shape::rect(x, y, kw, kh), a);
        }
        let y = py + 68.0 + 4.0 * (kh + gap) + 4.0;
        let hw = (pw - 2.0 * 20.0 - gap) / 2.0;
        self.button(c, px + 20.0, y, hw, "Canal anterior", Action::Key("KEY_PRECH"), false);
        self.button(c, px + 20.0 + hw + gap, y, hw, "Guia", Action::Key("KEY_GUIDE"), false);
    }

    fn draw_more(&mut self, c: &mut Canvas) {
        let (px, py, pw, ph) = (40.0, 168.0, W - 80.0, 392.0);
        self.panel(c, px, py, pw, ph, Icon::More, "Mais botões");
        for (i, (label, key, icon)) in MORE_KEYS.iter().enumerate() {
            let (x, y, w, h) = (px + 12.0, py + 66.0 + i as f32 * 52.0, pw - 24.0, 48.0);
            let a = Action::Key(key);
            if self.hover == Some(a) {
                c.rrect(x, y, w, h, 12.0, rgb(if self.pressed == Some(a) { CARD_PRESS } else { 0x242424 }));
            }
            c.icon(*icon, x + 12.0, y + 13.0, 22.0, rgb(SOFT));
            c.text(x + 46.0, y + 29.5, 14.5, Weight::Regular, rgb(TEXT), label);
            self.hit(Shape::rect(x, y, w, h), a);
        }
        let y = py + 66.0 + 4.0 * 52.0 + 18.0;
        c.text(px + 24.0, y + 4.0, 12.5, Weight::Regular, rgb(MUTED), "Botões coloridos");
        let n = COLOR_KEYS.len() as f32;
        let cw = (pw - 48.0 - (n - 1.0) * 12.0) / n;
        for (i, (key, color)) in COLOR_KEYS.iter().enumerate() {
            let x = px + 24.0 + i as f32 * (cw + 12.0);
            let a = Action::Key(key);
            let alpha = if self.hover == Some(a) { 1.0 } else { 0.82 };
            c.rrect(x, y + 16.0, cw, 40.0, 12.0, rgba(*color, alpha));
            self.hit(Shape::rect(x, y + 16.0, cw, 40.0), a);
        }
    }

    fn draw_text(&mut self, c: &mut Canvas, mode: TextMode, t: f32) {
        let (px, py, pw, ph) = (32.0, 228.0, W - 64.0, 236.0);
        let (title, sub) = match mode {
            TextMode::Tv => ("Digitar na TV", if self.ime_active { "A TV está pedindo texto — digite e tecle Enter" } else { "Abra uma busca na TV, digite aqui e tecle Enter" }),
            TextMode::Ip => ("IP da TV", "Ex.: 192.168.15.5 — veja em Configurações › Rede na TV"),
        };
        self.panel(c, px, py, pw, ph, Icon::Keyboard, title);
        c.text(px + 22.0, py + 62.0, 12.5, Weight::Regular, rgb(MUTED), sub);
        let (fx, fy, fw, fh) = (px + 20.0, py + 84.0, pw - 40.0, 52.0);
        c.rrect(fx, fy, fw, fh, 14.0, rgb(0x121212));
        c.rrect_stroke(fx, fy, fw, fh, 14.0, rgba(ACCENT, 0.55), 1.0);
        // mostra o final do texto se for maior que o campo
        let mut shown = self.text.clone();
        while c.text_width(17.0, Weight::Regular, &shown) > fw - 36.0 && !shown.is_empty() {
            shown.remove(0);
        }
        let tw = c.text(fx + 16.0, fy + 33.0, 17.0, Weight::Regular, rgb(TEXT), &shown);
        if (t * 2.0) as i64 % 2 == 0 {
            c.rrect(fx + 17.0 + tw, fy + 15.0, 2.0, 22.0, 1.0, rgb(ACCENT));
        }
        if self.text.is_empty() {
            c.text(fx + 22.0, fy + 33.0, 15.0, Weight::Regular, rgb(0x5f5a55),
                if mode == TextMode::Tv { "Digite aqui…" } else { "192.168.x.x" });
        }
        let by = py + ph - 64.0;
        self.button(c, px + 20.0, by, 130.0, "Cancelar", Action::Close, false);
        let label = if mode == TextMode::Tv { "Enviar" } else { "Conectar" };
        self.button(c, px + pw - 20.0 - 130.0, by, 130.0, label, Action::SendText, true);
    }

    fn draw_picker(&mut self, c: &mut Canvas) {
        let rows = self.found.len().max(1) as f32;
        let ph = 150.0 + rows * 56.0 + 10.0;
        let (px, py, pw) = (32.0, (H - ph) / 2.0 - 40.0, W - 64.0);
        self.panel(c, px, py, pw, ph, Icon::Tv, "Escolher TV");
        let sub = if self.scanning { "Procurando TVs Samsung na rede…" } else { "TVs Samsung encontradas na rede" };
        c.text(px + 22.0, py + 62.0, 12.5, Weight::Regular, rgb(MUTED), sub);
        if self.found.is_empty() && !self.scanning {
            c.text(px + 22.0, py + 104.0, 14.0, Weight::Regular, rgb(SOFT), "Nenhuma encontrada. Tente “Digitar IP”.");
        }
        for (i, tv) in self.found.clone().iter().enumerate() {
            let (x, y, w, h) = (px + 12.0, py + 78.0 + i as f32 * 56.0, pw - 24.0, 52.0);
            let a = Action::PickTv(i);
            if self.hover == Some(a) {
                c.rrect(x, y, w, h, 12.0, rgb(0x242424));
            }
            c.icon(Icon::Tv, x + 12.0, y + 14.0, 22.0, rgb(SOFT));
            let name = c.ellipsize(14.5, Weight::Semibold, &tv.name, w - 110.0);
            c.text(x + 46.0, y + 23.0, 14.5, Weight::Semibold, rgb(TEXT), &name);
            c.text(x + 46.0, y + 41.0, 12.0, Weight::Regular, rgb(MUTED), &tv.ip);
            if self.cfg.ip.as_deref() == Some(tv.ip.as_str()) {
                c.icon(Icon::Check, x + w - 34.0, y + 15.0, 20.0, rgb(ACCENT));
            }
            self.hit(Shape::rect(x, y, w, h), a);
        }
        let by = py + ph - 62.0;
        let label = if self.scanning { "Procurando…" } else { "Procurar de novo" };
        self.button(c, px + 20.0, by, 170.0, label, Action::Rescan, false);
        self.button(c, px + pw - 20.0 - 140.0, by, 140.0, "Digitar IP", Action::ManualIp, true);
    }

    fn draw_automations(&mut self, c: &mut Canvas) {
        let (px, py, pw, ph) = (22.0, 56.0, W - 44.0, 600.0);
        self.panel(c, px, py, pw, ph, Icon::Clock, "Automações");
        c.text(px + 22.0, py + 62.0, 12.5, Weight::Regular, rgb(MUTED), "Roda mesmo com o controle fechado (o PC precisa estar ligado)");

        let titles = [("Ligar a TV", Icon::Power), ("Desligar a TV", Icon::Power)];
        for r in 0..2 {
            let s = self.auto_draft[r];
            let (cx, cy, cw, ch) = (px + 14.0, py + 80.0 + r as f32 * 196.0, pw - 28.0, 184.0);
            c.rrect(cx, cy, cw, ch, 16.0, rgb(0x212121));
            if s.enabled {
                c.rrect_stroke(cx, cy, cw, ch, 16.0, rgba(ACCENT, 0.28), 1.0);
            }
            let dim = |col: u32| if s.enabled { rgb(col) } else { rgba(col, 0.55) };

            // cabeçalho do card
            let (title, icon) = titles[r];
            c.circle(cx + 30.0, cy + 30.0, 16.0, if s.enabled { rgba(ACCENT, 0.16) } else { rgb(0x2a2a2a) });
            c.icon(icon, cx + 21.0, cy + 21.0, 18.0, rgb(if s.enabled { ACCENT } else { MUTED }));
            c.text(cx + 56.0, cy + 26.0, 15.0, Weight::Semibold, dim(TEXT), title);
            let summary = if s.enabled {
                format!("{} às {:02}:{:02}", automation::describe_days(&s.days), s.hour, s.minute)
            } else {
                "Desativado".to_string()
            };
            let summary = c.ellipsize(12.5, Weight::Regular, &summary, cw - 140.0);
            c.text(cx + 56.0, cy + 44.0, 12.5, Weight::Regular, rgb(MUTED), &summary);
            self.draw_toggle(c, cx + cw - 16.0 - 46.0, cy + 19.0, s.enabled, false);
            self.hit(Shape::rect(cx + cw - 80.0, cy + 8.0, 80.0, 44.0), Action::AutoToggle(r));

            // dias da semana
            let dy = cy + 86.0;
            let n = 7.0;
            let gap = (cw - 32.0 - n * 36.0) / (n - 1.0);
            for d in 0..7 {
                let x = cx + 16.0 + d as f32 * (36.0 + gap) + 18.0;
                let a = Action::AutoDay(r, d);
                let on = s.days[d];
                if on {
                    c.rrect_gradient(x - 18.0, dy - 18.0, 36.0, 36.0, 18.0, (x, dy - 18.0), (x, dy + 18.0),
                        &[(0.0, rgb(if s.enabled { 0xf0dcb8 } else { 0x8a7d68 })), (1.0, rgb(if s.enabled { ACCENT_DEEP } else { 0x5f5341 }))]);
                } else {
                    c.circle(x, dy, 18.0, rgb(if self.hover == Some(a) { 0x333333 } else { 0x2a2a2a }));
                }
                let letter_col = if on { 0x241a0c } else { MUTED };
                c.text_center(x, dy + 5.0, 13.5, Weight::Semibold, rgb(letter_col), automation::DAY_LETTERS[d]);
                self.hit(Shape::Circle { cx: x, cy: dy, r: 19.0 }, a);
            }

            // horário: [−] HH [+] : [−] MM [+]
            let ty = cy + 128.0;
            c.text(cx + 16.0, ty + 27.0, 13.0, Weight::Regular, rgb(MUTED), "Horário");
            let groups = [
                (cx + cw - 16.0 - 2.0 * 112.0 - 18.0, format!("{:02}", s.hour), Action::AutoHour(r, false), Action::AutoHour(r, true)),
                (cx + cw - 16.0 - 112.0, format!("{:02}", s.minute), Action::AutoMinute(r, false), Action::AutoMinute(r, true)),
            ];
            for (gi, (gx, value, minus, plus)) in groups.into_iter().enumerate() {
                c.rrect(gx, ty, 112.0, 40.0, 12.0, rgb(0x171717));
                for (bx, a, icon) in [(gx + 4.0, minus, Icon::Minus), (gx + 112.0 - 36.0, plus, Icon::Plus)] {
                    if self.hover == Some(a) {
                        c.rrect(bx, ty + 4.0, 32.0, 32.0, 10.0, rgb(if self.pressed == Some(a) { CARD_PRESS } else { 0x2c2c2c }));
                    }
                    c.icon(icon, bx + 8.0, ty + 12.0, 16.0, rgb(SOFT));
                    self.hit(Shape::rect(bx, ty + 2.0, 32.0, 36.0), a);
                }
                c.text_center(gx + 56.0, ty + 28.0, 20.0, Weight::Semibold, dim(TEXT), &value);
                if gi == 0 {
                    c.text_center(gx + 112.0 + 9.0, ty + 27.0, 20.0, Weight::Semibold, rgb(MUTED), ":");
                }
            }
        }

        // rodapé da tela
        let mut y = py + 80.0 + 2.0 * 196.0 + 8.0;
        if let Some(last) = self.auto_last.clone() {
            let t = c.ellipsize(12.0, Weight::Regular, &format!("Última execução: {last}"), pw - 44.0);
            c.text(px + 22.0, y + 12.0, 12.0, Weight::Regular, rgb(MUTED), &t);
            y += 20.0;
        }
        if let Some((msg, ok)) = self.auto_msg.clone() {
            let t = c.ellipsize(12.5, Weight::Semibold, &msg, pw - 44.0);
            c.text(px + 22.0, y + 14.0, 12.5, Weight::Semibold, rgb(if ok { GOOD } else { BAD }), &t);
        }
        let by = py + ph - 62.0;
        self.button(c, px + 20.0, by, 130.0, "Fechar", Action::Close, false);
        let label = if self.auto_busy { "Salvando…" } else { "Salvar" };
        self.button(c, px + pw - 20.0 - 150.0, by, 150.0, label, Action::AutoSave, true);
    }

    fn draw_settings(&mut self, c: &mut Canvas) {
        let (px, py, pw, ph) = (28.0, 80.0, W - 56.0, 572.0);
        self.panel(c, px, py, pw, ph, Icon::Sliders, "Ajustes");
        let token_auth = self.info.as_ref().map(|i| i.token_auth).unwrap_or(true);
        let pairing = match (&self.cfg.token, &self.status) {
            (_, Status::Denied) => "Negado",
            (Some(_), _) => "Feito",
            (None, Status::Connected) if !token_auth => "Não exigido",
            (None, Status::Connected) => "Feito",
            (None, _) => "Pendente",
        };
        let rows: [(&str, String, Action); 3] = [
            ("Parear de novo", pairing.to_string(), Action::Repair),
            ("MAC (para ligar pela rede)", self.cfg.mac.clone().unwrap_or_else(|| "—".into()), Action::Noop),
            ("Modelo", self.info.as_ref().map(|i| i.model.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| "—".into()), Action::Noop),
        ];
        for (i, (label, value, act)) in rows.into_iter().enumerate() {
            let (x, y, w, h) = (px + 12.0, py + 62.0 + i as f32 * 50.0, pw - 24.0, 46.0);
            if act != Action::Noop && self.hover == Some(act) {
                c.rrect(x, y, w, h, 12.0, rgb(0x222222));
            }
            c.text(x + 12.0, y + 28.5, 14.5, Weight::Regular, rgb(TEXT), label);
            let vw = c.text_width(13.0, Weight::Semibold, &value);
            let (bx, bw) = (x + w - 12.0 - vw - 24.0, vw + 24.0);
            c.rrect(bx, y + 9.0, bw, 28.0, 14.0, rgb(0x2a2a2a));
            c.text(bx + 12.0, y + 27.5, 13.0, Weight::Semibold, rgb(ACCENT), &value);
            if act != Action::Noop {
                self.hit(Shape::rect(x, y, w, h), act);
            }
        }

        // atalhos
        let mut y = py + 62.0 + 3.0 * 50.0 + 22.0;
        c.text(px + 24.0, y, 13.0, Weight::Semibold, rgb(SOFT), "Atalhos do teclado");
        let shortcuts = [
            ("Setas", "navegar"),
            ("Enter", "OK"),
            ("Backspace", "voltar"),
            ("H", "início"),
            ("+  /  −", "volume"),
            ("M", "mudo"),
            ("Espaço", "play / pausa"),
            ("0 – 9", "números"),
            ("S", "fonte"),
            ("Esc", "fechar painel"),
        ];
        y += 10.0;
        for (i, (k, d)) in shortcuts.iter().enumerate() {
            let col = (i % 2) as f32;
            let row = (i / 2) as f32;
            let x = px + 24.0 + col * (pw - 48.0) / 2.0;
            let yy = y + 22.0 + row * 24.0;
            let kw = c.text_width(12.0, Weight::Semibold, k) + 14.0;
            c.rrect(x, yy - 14.0, kw, 20.0, 6.0, rgb(0x2a2a2a));
            c.text(x + 7.0, yy, 12.0, Weight::Semibold, rgb(TEXT), k);
            c.text(x + kw + 8.0, yy, 12.5, Weight::Regular, rgb(MUTED), d);
        }

        // dica Wake-on-LAN
        y += 22.0 + 5.0 * 24.0 + 6.0;
        let (bx, bw, bh) = (px + 16.0, pw - 32.0, 92.0);
        c.rrect(bx, y, bw, bh, 12.0, rgb(0x221f1a));
        c.rrect_stroke(bx, y, bw, bh, 12.0, rgba(ACCENT, 0.35), 1.0);
        c.icon(Icon::Power, bx + 12.0, y + 12.0, 18.0, rgb(ACCENT));
        c.text(bx + 38.0, y + 26.0, 13.0, Weight::Semibold, rgb(TEXT), "Ligar a TV pelo PC");
        for (i, line) in [
            "Na TV: Configurações › Geral › Rede ›",
            "Configurações avançadas › “Ligar com",
            "dispositivo móvel” = Ativado",
        ]
        .iter()
        .enumerate()
        {
            c.text(bx + 38.0, y + 46.0 + i as f32 * 17.0, 12.0, Weight::Regular, rgb(MUTED), line);
        }

        let by = py + ph - 62.0;
        let label = if self.scanning { "Procurando…" } else { "Procurar TVs" };
        self.button(c, px + 20.0, by, 150.0, label, Action::Open(Overlay::TvPicker), false);
        self.button(c, px + pw - 20.0 - 120.0, by, 120.0, "Pronto", Action::Close, true);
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

    fn request_redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn update_hover(&mut self) {
        let h = if self.dragging { Some(Action::Slider) } else { self.hit_test(self.mouse) };
        if h != self.hover {
            self.hover = h;
            if let Some(w) = &self.window {
                let clickable = h.is_some_and(|a| !matches!(a, Action::Backdrop | Action::Noop));
                w.set_cursor(if clickable { CursorIcon::Pointer } else { CursorIcon::Default });
            }
            self.request_redraw();
        }
    }

    fn on_key(&mut self, key: &Key, text: Option<&str>) {
        let ctrl = self.mods.control_key() || self.mods.super_key() || self.mods.alt_key();
        // campo de texto aberto: o teclado escreve nele
        if let Some(Overlay::Text(_)) = self.overlay {
            match key {
                Key::Named(NamedKey::Enter) => self.submit_text(),
                Key::Named(NamedKey::Escape) => self.overlay = None,
                Key::Named(NamedKey::Backspace) => {
                    self.text.pop();
                }
                _ if !ctrl => {
                    if let Some(t) = text {
                        self.text.extend(t.chars().filter(|c| !c.is_control()));
                    }
                }
                _ => {}
            }
            return;
        }
        if ctrl {
            return;
        }
        if matches!(key, Key::Named(NamedKey::Escape)) {
            if self.overlay.is_some() {
                self.overlay = None;
            } else {
                self.key("KEY_RETURN");
            }
            return;
        }
        let k: Option<&'static str> = match key {
            Key::Named(NamedKey::ArrowUp) => Some("KEY_UP"),
            Key::Named(NamedKey::ArrowDown) => Some("KEY_DOWN"),
            Key::Named(NamedKey::ArrowLeft) => Some("KEY_LEFT"),
            Key::Named(NamedKey::ArrowRight) => Some("KEY_RIGHT"),
            Key::Named(NamedKey::Enter) => Some("KEY_ENTER"),
            Key::Named(NamedKey::Backspace) => Some("KEY_RETURN"),
            Key::Named(NamedKey::Home) => Some("KEY_HOME"),
            Key::Named(NamedKey::PageUp) => Some("KEY_CHUP"),
            Key::Named(NamedKey::PageDown) => Some("KEY_CHDOWN"),
            Key::Named(NamedKey::Space) => {
                self.playing = !self.playing;
                Some(if self.playing { "KEY_PLAY" } else { "KEY_PAUSE" })
            }
            Key::Character(s) => match s.to_lowercase().as_str() {
                "h" => Some("KEY_HOME"),
                "s" => Some("KEY_SOURCE"),
                "i" => Some("KEY_INFO"),
                "m" => {
                    self.toggle_mute();
                    None
                }
                "+" | "=" => {
                    self.vol_step(true);
                    None
                }
                "-" | "_" => {
                    self.vol_step(false);
                    None
                }
                d if d.len() == 1 && d.chars().all(|c| c.is_ascii_digit()) => {
                    NUMPAD.iter().find(|(label, _)| *label == d).map(|(_, key)| *key)
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(k) = k {
            self.key(k);
        }
    }
}

impl ApplicationHandler<()> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Controle da TV")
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

    fn user_event(&mut self, _el: &ActiveEventLoop, _e: ()) {
        self.handle_msgs();
        self.request_redraw();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let scale = self.window.as_ref().map(|w| w.scale_factor() as f32).unwrap_or(1.0);
        match event {
            WindowEvent::CloseRequested => {
                let _ = self.tv_tx.send(Cmd::Quit);
                el.exit();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.request_redraw(),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = (position.x as f32 / scale, position.y as f32 / scale);
                if self.dragging {
                    self.set_volume_from_x(self.mouse.0);
                    self.request_redraw();
                }
                self.update_hover();
            }
            WindowEvent::CursorLeft { .. } => {
                self.mouse = (-1.0, -1.0);
                self.update_hover();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as f32,
                };
                if self.overlay == Some(Overlay::Apps) {
                    if dy < 0.0 {
                        self.apps_scroll += 1;
                    } else if dy > 0.0 {
                        self.apps_scroll = self.apps_scroll.saturating_sub(1);
                    }
                } else if self.overlay.is_none() && self.volume.is_some() {
                    // roda do mouse sobre a janela = volume
                    self.vol_step(dy > 0.0);
                }
                self.request_redraw();
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let hit = self.hit_test(self.mouse);
                match state {
                    ElementState::Pressed => {
                        self.pressed = hit;
                        if hit == Some(Action::Slider) && self.overlay.is_none() {
                            self.dragging = true;
                            self.set_volume_from_x(self.mouse.0);
                        } else if let Some(a) = hit.filter(|a| a.repeats() && self.overlay.is_none()) {
                            // repete enquanto segura (setas, volume, canal)
                            self.click(a);
                            self.repeat_at = Some(Instant::now() + Duration::from_millis(420));
                        }
                    }
                    ElementState::Released => {
                        if self.dragging {
                            self.dragging = false;
                            self.ignore_audio_until = Instant::now() + Duration::from_millis(1500);
                        } else if self.repeat_at.is_some() {
                            // já disparou no Pressed
                        } else if let Some(a) = hit.filter(|a| Some(*a) == self.pressed) {
                            self.click(a);
                        }
                        self.pressed = None;
                        self.repeat_at = None;
                    }
                }
                self.request_redraw();
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let text = event.text.as_ref().map(|t| t.to_string());
                self.on_key(&event.logical_key, text.as_deref());
                self.request_redraw();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.tick();
        if self.animating() {
            el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(50)));
            self.request_redraw();
        } else {
            el.set_control_flow(ControlFlow::Wait);
        }
    }
}

/// Abre a janela do controle.
pub fn run(ip_override: Option<String>) -> Result<()> {
    let fonts = Fonts::load_system()?;
    let event_loop = EventLoop::<()>::with_user_event().build().context("não consegui iniciar o loop de eventos")?;
    let proxy = event_loop.create_proxy();

    let mut cfg = Config::load();
    if let Some(ip) = ip_override {
        if cfg.ip.as_deref() != Some(ip.as_str()) {
            cfg = Config { ip: Some(ip), ..Default::default() };
            cfg.save();
        }
    }

    let (tv_tx, tv_rx) = channel::<Cmd>();
    let (audio_tx, audio_rx) = channel::<AudioCmd>();
    let (msg_tx, msg_rx) = channel::<Msg>();
    let mut app = App::new(cfg, tv_tx, audio_tx, msg_tx.clone(), msg_rx);
    app.proxy = Some(proxy);
    app.fonts = Some(fonts);

    // thread da TV: repassa eventos para a fila da interface
    let (ev_tx, ev_rx) = channel::<TvEvent>();
    {
        let (msg_tx, wake) = (msg_tx.clone(), app.wake_fn());
        thread::spawn(move || {
            for e in ev_rx {
                let _ = msg_tx.send(Msg::Tv(e));
                wake();
            }
        });
    }
    tv::spawn(app.target(), tv_rx, ev_tx, || {});

    let (aev_tx, aev_rx) = channel::<AudioEvent>();
    {
        let (msg_tx, wake) = (msg_tx.clone(), app.wake_fn());
        thread::spawn(move || {
            for e in aev_rx {
                let _ = msg_tx.send(Msg::Audio(e));
                wake();
            }
        });
    }
    upnp::spawn_audio(audio_rx, aev_tx, || {});
    let _ = app.audio_tx.send(AudioCmd::SetTv(app.cfg.ip.clone()));
    app.rescan();

    event_loop.run_app(&mut app).context("erro na janela")?;
    let _ = app.tv_tx.send(Cmd::Quit);
    Ok(())
}

/// Renderiza a interface com dados de demonstração num PNG (para conferir o layout).
pub fn snapshot(path: &Path, state: &str) -> Result<()> {
    let fonts = Fonts::load_system()?;
    let (tv_tx, _tv_rx) = channel();
    let (audio_tx, _audio_rx) = channel();
    let (msg_tx, msg_rx) = channel();
    let cfg = Config {
        ip: Some("192.168.15.5".into()),
        name: Some("Samsung AU7700 70 TV".into()),
        mac: Some("28:af:42:1c:9e:07".into()),
        token: Some("12345678".into()),
        ..Default::default()
    };
    let mut app = App::new(cfg, tv_tx, audio_tx, msg_tx, msg_rx);
    app.status = Status::Connected;
    app.info = Some(DeviceInfo {
        name: "Samsung AU7700 70 TV".into(),
        model: "UN70AU7700GXZD".into(),
        mac: None,
        power_state: Some("on".into()),
        token_auth: true,
    });
    app.volume = Some(18);
    app.mute = Some(false);
    app.apps = ["YouTube", "Netflix", "Prime Video", "Disney+", "Globoplay", "Max", "Spotify", "Twitch",
        "Apple TV", "Pluto TV", "Internet", "Galeria", "Samsung TV Plus", "Deezer", "Crunchyroll", "Paramount+"]
        .iter()
        .enumerate()
        .map(|(i, n)| TvApp { id: i.to_string(), name: n.to_string(), app_type: 2 })
        .collect();
    app.apps_from_tv = true;
    app.found = vec![FoundTv { name: "Samsung AU7700 70 TV".into(), ip: "192.168.15.5".into(), location: String::new() }];
    app.t0 = Instant::now() - Duration::from_millis(200);
    match state {
        "offline" => {
            app.status = Status::Offline("TV desligada ou fora da rede".into());
            app.volume = None;
            app.mute = None;
        }
        "approval" => app.status = Status::AwaitingApproval,
        "apps" => app.overlay = Some(Overlay::Apps),
        "numbers" => app.overlay = Some(Overlay::Numbers),
        "more" => app.overlay = Some(Overlay::More),
        "text" => {
            app.overlay = Some(Overlay::Text(TextMode::Tv));
            app.ime_active = true;
            app.text = "stranger things".into();
        }
        "settings" => app.overlay = Some(Overlay::Settings),
        "picker" => app.overlay = Some(Overlay::TvPicker),
        "auto" => {
            app.overlay = Some(Overlay::Automations);
            app.auto_draft[0] = Schedule { enabled: true, ..Schedule::default_on() };
            app.auto_draft[1] = Schedule { enabled: false, ..Schedule::default_off() };
            app.auto_last = Some("22/10 07:00 ligar: ligada (Wake-on-LAN)".into());
            app.auto_msg = Some(("Agendado: Ligar seg a sex às 07:00".into(), true));
        }
        _ => {}
    }
    let scale = 2.0;
    let mut canvas = Canvas::new((W * scale) as u32, (H * scale) as u32, scale, fonts);
    app.render(&mut canvas); // 1ª passada registra as áreas clicáveis
    if state == "main" || state == "hover" {
        app.hover = Some(Action::Key("KEY_RIGHT"));
        app.pressed = Some(Action::Key("KEY_RIGHT"));
    }
    app.render(&mut canvas);
    canvas.pix.save_png(path).context("salvando PNG")?;
    println!("snapshot salvo em {}", path.display());
    Ok(())
}
