//! Estado do app, preferências, registro e o "retrato" enviado para a interface.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_autostart::ManagerExt;

use crate::dlna::Renderer;
use crate::session::{Session, StreamConfig};
use crate::server::HttpMode;
use crate::ts::AudioCodec;
use crate::tv::{App as TvApp, Cmd, DeviceInfo, Status};
use crate::upnp::AudioCmd;

// ------------------------------------------------------------------ preferências

/// Tudo que muda o fluxo de vídeo. Se mudar durante a transmissão, ela reinicia.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StreamPrefs {
    pub monitor: Option<usize>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub gop_secs: u32,
    pub cursor: bool,
    /// "aac" | "ac3" | "none"
    pub audio: String,
    /// "close" | "chunked" | "length"
    pub http_mode: String,
    pub mime: String,
    pub port: u16,
    pub host_ip: Option<String>,
    pub preload_kb: u32,
    pub test_pattern: bool,
}

impl Default for StreamPrefs {
    fn default() -> Self {
        let d = StreamConfig::default();
        StreamPrefs {
            monitor: None,
            width: d.width,
            height: d.height,
            fps: d.fps,
            bitrate_kbps: d.bitrate_kbps,
            gop_secs: d.gop_secs,
            cursor: true,
            audio: "aac".into(),
            http_mode: "close".into(),
            mime: d.mime,
            port: d.port,
            host_ip: None,
            preload_kb: 0,
            test_pattern: false,
        }
    }
}

impl StreamPrefs {
    pub fn para_config(&self) -> StreamConfig {
        StreamConfig {
            width: self.width.clamp(320, 3840),
            height: self.height.clamp(240, 2160),
            fps: self.fps.clamp(1, 60),
            bitrate_kbps: self.bitrate_kbps.clamp(500, 40_000),
            gop_secs: self.gop_secs.clamp(1, 10),
            monitor: self.monitor,
            test_pattern: self.test_pattern,
            cursor: self.cursor,
            audio: match self.audio.as_str() {
                "ac3" => AudioCodec::Ac3,
                "none" => AudioCodec::None,
                _ => AudioCodec::Aac,
            },
            port: if self.port < 1024 { 8090 } else { self.port },
            host_ip: self.host_ip.as_deref().and_then(|s| s.trim().parse().ok()),
            mime: if self.mime.trim().is_empty() { "video/mpeg".into() } else { self.mime.trim().into() },
            http_mode: match self.http_mode.as_str() {
                "chunked" => HttpMode::Chunked,
                "length" => HttpMode::Length,
                _ => HttpMode::Close,
            },
            preload_kb: self.preload_kb.min(8192),
            record: None,
            preview: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// TV escolhida para espelhar (URL de descrição UPnP) — o IP/nome também vão para o controle.
    pub tv_location: Option<String>,
    pub tv_nome: Option<String>,
    pub tv_ip: Option<String>,
    pub stream: StreamPrefs,
    pub fechar_para_bandeja: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { tv_location: None, tv_nome: None, tv_ip: None, stream: StreamPrefs::default(), fechar_para_bandeja: true }
    }
}

/// %APPDATA%\tv-desktop (o token/MAC da TV continuam em %APPDATA%\tv-remote, compartilhados com o tv-remote).
pub fn pasta_dados() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("tv-desktop")
}

impl Prefs {
    fn arquivo() -> PathBuf {
        pasta_dados().join("config.json")
    }
    pub fn carregar() -> Self {
        std::fs::read_to_string(Self::arquivo()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn salvar(&self) {
        let _ = std::fs::create_dir_all(pasta_dados());
        let tmp = Self::arquivo().with_extension("tmp");
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, Self::arquivo());
            }
        }
    }
}

// ------------------------------------------------------------------ estado em memória

#[derive(Clone, Debug, Default, Serialize)]
pub struct EspelhoInfo {
    /// "parado" | "iniciando" | "espelhando" | "parando"
    pub status: String,
    pub erro: Option<String>,
    pub url: Option<String>,
    pub tv: Option<String>,
    pub fps: f64,
    pub clientes: usize,
    pub segundos: u64,
}

#[derive(Clone, Debug, Default)]
pub struct RemotoInfo {
    pub status: Option<Status>,
    pub info: Option<DeviceInfo>,
    pub apps: Vec<TvApp>,
    pub volume: Option<u32>,
    pub mudo: Option<bool>,
    pub ime: bool,
    pub aviso: Option<String>,
}

pub struct App {
    pub prefs: Mutex<Prefs>,
    pub tvs: Mutex<Vec<Renderer>>,
    pub procurando: AtomicBool,
    pub sessao: Mutex<Option<Session>>,
    pub espelho: Mutex<EspelhoInfo>,
    pub remoto: Mutex<RemotoInfo>,
    pub tv_cfg: Mutex<crate::config::Config>,
    pub tv_tx: OnceLock<Mutex<Sender<Cmd>>>,
    pub audio_tx: OnceLock<Mutex<Sender<AudioCmd>>>,
    pub log: Mutex<VecDeque<String>>,
    pub item_espelhar: OnceLock<MenuItem<Wry>>,
}

impl App {
    pub fn novo() -> Self {
        App {
            prefs: Mutex::new(Prefs::carregar()),
            tvs: Mutex::new(Vec::new()),
            procurando: AtomicBool::new(false),
            sessao: Mutex::new(None),
            espelho: Mutex::new(EspelhoInfo { status: "parado".into(), ..Default::default() }),
            remoto: Mutex::new(RemotoInfo::default()),
            tv_cfg: Mutex::new(crate::config::Config::load()),
            tv_tx: OnceLock::new(),
            audio_tx: OnceLock::new(),
            log: Mutex::new(VecDeque::new()),
            item_espelhar: OnceLock::new(),
        }
    }
}

// ------------------------------------------------------------------ registro

pub fn registrar(h: &AppHandle, msg: &str) {
    let linha = format!("[{}] {msg}", chrono::Local::now().format("%d/%m %H:%M:%S"));
    {
        let st = h.state::<App>();
        let mut log = st.log.lock().unwrap();
        log.push_back(linha.clone());
        while log.len() > 500 {
            log.pop_front();
        }
    }
    // arquivo (gira em 1 MB), igual ao registro.log do TeleDisco
    let arq = pasta_dados().join("registro.log");
    let _ = std::fs::create_dir_all(pasta_dados());
    if std::fs::metadata(&arq).map(|m| m.len() > 1024 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&arq, arq.with_extension("log.1"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&arq) {
        let _ = writeln!(f, "{linha}");
    }
    let _ = h.emit("log", linha);
}

// ------------------------------------------------------------------ retrato para a interface

#[derive(Serialize, Clone)]
struct TvDto {
    nome: String,
    modelo: String,
    fabricante: String,
    ip: String,
    location: String,
}

#[derive(Serialize, Clone)]
struct AppDto {
    id: String,
    nome: String,
    tipo: i64,
}

#[derive(Serialize, Clone)]
struct RemotoDto {
    status: &'static str,
    texto: String,
    conectado: bool,
    nome: Option<String>,
    modelo: Option<String>,
    mac: Option<String>,
    pareado: bool,
    volume: Option<u32>,
    mudo: Option<bool>,
    ime: bool,
    aviso: Option<String>,
    apps: Vec<AppDto>,
}

#[derive(Serialize, Clone)]
pub struct EstadoDto {
    prefs: Prefs,
    tvs: Vec<TvDto>,
    procurando: bool,
    espelho: EspelhoInfo,
    remoto: RemotoDto,
}

pub fn status_texto(s: Option<&Status>) -> (&'static str, String) {
    match s {
        None | Some(Status::NoTarget) => ("sem_tv", "Nenhuma TV escolhida".into()),
        Some(Status::Connecting) => ("conectando", "Conectando…".into()),
        Some(Status::AwaitingApproval) => ("aguardando", "Aceite o pedido de permissão na TV".into()),
        Some(Status::Connected) => ("conectado", "Conectado".into()),
        Some(Status::Denied) => ("recusado", "A TV recusou — use Opções › Parear de novo".into()),
        Some(Status::WakingUp) => ("ligando", "Ligando a TV…".into()),
        Some(Status::Offline(m)) => ("offline", m.clone()),
    }
}

pub fn retrato(h: &AppHandle) -> EstadoDto {
    let st = h.state::<App>();
    let prefs = st.prefs.lock().unwrap().clone();
    let tvs = st
        .tvs
        .lock()
        .unwrap()
        .iter()
        .map(|r| TvDto {
            nome: r.name.clone(),
            modelo: r.model.clone(),
            fabricante: r.manufacturer.clone(),
            ip: r.ip.to_string(),
            location: r.location.clone(),
        })
        .collect();
    let espelho = st.espelho.lock().unwrap().clone();
    let pareado = st.tv_cfg.lock().unwrap().token.is_some();
    let r = st.remoto.lock().unwrap();
    let (status, texto) = status_texto(r.status.as_ref());
    let remoto = RemotoDto {
        status,
        texto,
        conectado: r.status == Some(Status::Connected),
        nome: r.info.as_ref().map(|i| i.name.clone()).or_else(|| prefs.tv_nome.clone()),
        modelo: r.info.as_ref().map(|i| i.model.clone()),
        mac: r.info.as_ref().and_then(|i| i.mac.clone()),
        pareado,
        volume: r.volume,
        mudo: r.mudo,
        ime: r.ime,
        aviso: r.aviso.clone(),
        apps: r.apps.iter().map(|a| AppDto { id: a.id.clone(), nome: a.name.clone(), tipo: a.app_type }).collect(),
    };
    drop(r);
    EstadoDto { prefs, tvs, procurando: st.procurando.load(std::sync::atomic::Ordering::Relaxed), espelho, remoto }
}

/// Manda o estado inteiro para a interface e atualiza o menu da bandeja.
pub fn emitir(h: &AppHandle) {
    let st = h.state::<App>();
    let espelhando = matches!(st.espelho.lock().unwrap().status.as_str(), "espelhando" | "iniciando");
    if let Some(item) = st.item_espelhar.get() {
        let _ = item.set_text(if espelhando { "Parar espelhamento" } else { "Espelhar na TV" });
    }
    let _ = h.emit("estado", retrato(h));
}

pub fn mostrar_janela(h: &AppHandle) {
    if let Some(w) = h.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

// ------------------------------------------------------------------ comandos gerais

#[tauri::command]
pub fn estado(h: AppHandle) -> EstadoDto {
    retrato(&h)
}

#[tauri::command]
pub fn registro(h: AppHandle) -> Vec<String> {
    h.state::<App>().log.lock().unwrap().iter().cloned().collect()
}

#[derive(Serialize, Deserialize)]
pub struct OpcoesApp {
    iniciar_com_windows: bool,
    fechar_para_bandeja: bool,
}

#[tauri::command]
pub fn opcoes_app(h: AppHandle) -> OpcoesApp {
    OpcoesApp {
        iniciar_com_windows: h.autolaunch().is_enabled().unwrap_or(false),
        fechar_para_bandeja: h.state::<App>().prefs.lock().unwrap().fechar_para_bandeja,
    }
}

#[tauri::command]
pub fn salvar_opcoes_app(h: AppHandle, opcoes: OpcoesApp) -> Result<(), String> {
    let auto = h.autolaunch();
    let r = if opcoes.iniciar_com_windows { auto.enable() } else { auto.disable() };
    r.map_err(|e| format!("não consegui mudar o início com o Windows: {e}"))?;
    let st = h.state::<App>();
    let mut p = st.prefs.lock().unwrap();
    p.fechar_para_bandeja = opcoes.fechar_para_bandeja;
    p.salvar();
    Ok(())
}

#[tauri::command]
pub fn abrir_pasta_dados() {
    let p = pasta_dados();
    let _ = std::fs::create_dir_all(&p);
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(&p).spawn();
    }
}
