#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod util;

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::WebviewBuilder;
use tauri::window::WindowBuilder;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WindowEvent,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

/// Altura (px lógicos) da barra de abas da interface; o painel ocupa o resto.
const HEADER_H: f64 = 46.0;

// ---------------------------------------------------------------- config
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Config {
    distro: String,
    server_command: String,
    webapp_command: String,
    /// Endereço do painel quando o Webapp pede login e o comando não imprime o endereço.
    webapp_url: String,
    auto_start_server: bool,
    auto_start_webapp: bool,
    webapp_delay_ms: u64,
    /// Reinicia o servidor sozinho se ele cair (não reinicia quando você clica em Parar).
    auto_restart: bool,
    /// Espera inicial (s) antes de reiniciar; dobra a cada falha seguida (máx. 60 s).
    restart_delay_secs: u64,
    /// Falhas seguidas toleradas antes de desistir.
    max_restarts: u32,
    open_at_login: bool,
    start_minimized: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            distro: "Debian".into(),
            server_command: "hermes gateway".into(),
            webapp_command: "hermes webapp --no-open".into(),
            webapp_url: "http://127.0.0.1:9120/".into(),
            auto_start_server: true,
            auto_start_webapp: true,
            webapp_delay_ms: 4000,
            auto_restart: true,
            restart_delay_secs: 3,
            max_restarts: 5,
            open_at_login: true,
            start_minimized: false,
        }
    }
}

/// Lê `%APPDATA%\br.keidson.hermes-launcher\config.json`; cria com os padrões se não existir.
fn load_config(app: &AppHandle) -> Config {
    let Ok(dir) = app.path().app_config_dir() else {
        return Config::default();
    };
    let file = dir.join("config.json");
    if let Ok(txt) = std::fs::read_to_string(&file) {
        if let Ok(mut c) = serde_json::from_str::<Config>(&txt) {
            // `--no-open`: o WSL não tem navegador; sem ele o comando tenta abrir um (erro do gio)
            // e, com login, nem imprime o endereço.
            if c.webapp_command.trim() == "hermes webapp" {
                c.webapp_command = "hermes webapp --no-open".into();
            }
            // Regrava quando a versão nova acrescenta campos (webapp_url) ou ajusta o comando.
            let new_txt = serde_json::to_string_pretty(&c).unwrap_or_default();
            if !new_txt.is_empty() && new_txt != txt {
                let _ = std::fs::write(&file, new_txt);
            }
            return c;
        }
    }
    let c = Config::default();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&file, serde_json::to_string_pretty(&c).unwrap_or_default());
    c
}

// ---------------------------------------------------------------- estado
#[derive(Default)]
struct Procs {
    server_pid: Mutex<Option<u32>>,
    webapp_pid: Mutex<Option<u32>>,
    webapp_gen: AtomicU64,
    /// Sobe a cada Parar; um reinício agendado aborta se o número mudou.
    server_gen: AtomicU64,
    /// Falhas seguidas do servidor (zera quando ele roda estável por 60 s).
    restarts: AtomicU32,
}

struct AppState {
    cfg: Config,
    procs: Arc<Procs>,
}

// ---------------------------------------------------------------- processos (WSL)
fn wsl_command(cfg: &Config, command: &str) -> Command {
    // bash -lic => carrega ~/.bashrc/.profile (PATH do hermes); PYTHONUNBUFFERED => log em tempo real
    let script = format!(
        "export PYTHONUNBUFFERED=1; export PATH=\"$HOME/.local/bin:$HOME/.hermes/bin:$PATH\"; exec {command}"
    );
    let mut c = Command::new("wsl.exe");
    c.args(["-d", &cfg.distro, "--", "bash", "-lic", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(0x0800_0000)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
}

fn pkill_in_wsl(cfg: &Config, pattern: &str) {
    let mut c = Command::new("wsl.exe");
    c.args(["-d", &cfg.distro, "--", "pkill", "-f", pattern]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let _ = c.status();
}

/// Lê um pipe até o fim e entrega o texto limpo (sem ANSI) a `on_text`.
fn pump<R: Read + Send + 'static>(mut r: R, on_text: impl Fn(String) + Send + 'static) {
    std::thread::spawn(move || {
        let mut dec = util::Decoder::default();
        let mut buf = [0u8; 4096];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            let t = util::strip_ansi(&dec.push(&buf[..n]));
            if !t.is_empty() {
                on_text(t);
            }
        }
    });
}

fn start_server(app: &AppHandle) {
    let st = app.state::<AppState>();
    let procs = st.procs.clone();
    if procs.server_pid.lock().unwrap().is_some() {
        return;
    }
    let cfg = st.cfg.clone();
    let _ = app.emit(
        "log",
        format!("\n$ wsl -d {} -- {}\n", cfg.distro, cfg.server_command),
    );
    let mut child = match wsl_command(&cfg, &cfg.server_command).spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = app.emit("log", format!("[erro] não consegui iniciar o wsl.exe: {e}\n"));
            let _ = app.emit("server-status", "stopped");
            return;
        }
    };
    *procs.server_pid.lock().unwrap() = Some(child.id());
    let _ = app.emit("server-status", "running");
    for pipe in [
        child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let a = app.clone();
        pump(pipe, move |t| {
            let _ = a.emit("log", t);
        });
    }
    let a = app.clone();
    let gen = procs.server_gen.load(Ordering::SeqCst);
    let started = Instant::now();
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|s| s.code());
        // Se stop_server já tirou o pid, foi parada deliberada; senão o servidor caiu.
        let deliberate = procs.server_pid.lock().unwrap().take().is_none();
        let _ = a.emit("log", format!("\n[servidor encerrado, código {code:?}]\n"));
        if deliberate || !cfg.auto_restart {
            let _ = a.emit("server-status", "stopped");
            return;
        }
        if started.elapsed() > Duration::from_secs(60) {
            procs.restarts.store(0, Ordering::SeqCst);
        }
        let n = procs.restarts.fetch_add(1, Ordering::SeqCst);
        if n >= cfg.max_restarts {
            let _ = a.emit(
                "log",
                format!("[servidor] caiu {} vezes seguidas; desisti de reiniciar. Veja o log acima e clique em Iniciar.\n", n),
            );
            let _ = a.emit("server-status", "stopped");
            return;
        }
        let wait = (cfg.restart_delay_secs.max(1) << n.min(6)).min(60);
        let _ = a.emit(
            "log",
            format!("[servidor] reiniciando em {wait}s (tentativa {}/{})...\n", n + 1, cfg.max_restarts),
        );
        let _ = a.emit("server-status", "restarting");
        std::thread::sleep(Duration::from_secs(wait));
        if procs.server_gen.load(Ordering::SeqCst) != gen {
            return; // você clicou em Parar/Reiniciar enquanto esperava
        }
        start_server(&a);
    });
}

fn stop_server(app: &AppHandle) {
    let st = app.state::<AppState>();
    st.procs.server_gen.fetch_add(1, Ordering::SeqCst);
    st.procs.restarts.store(0, Ordering::SeqCst);
    let pid = st.procs.server_pid.lock().unwrap().take();
    if let Some(pid) = pid {
        kill_tree(pid);
        pkill_in_wsl(&st.cfg, st.cfg.server_command.replace('"', "").as_str());
    }
}

/// Roda `hermes webapp` e carrega o painel: o link com ticket (Webapp só no 127.0.0.1) ou,
/// quando o Webapp pede login (aberto para a rede, ex. `0.0.0.0` para o celular), a tela de login.
fn start_webapp(app: &AppHandle) {
    let st = app.state::<AppState>();
    let procs = st.procs.clone();
    let cfg = st.cfg.clone();
    stop_webapp_proc(&procs);
    let gen = procs.webapp_gen.fetch_add(1, Ordering::SeqCst) + 1;

    let _ = app.emit("panel-status", "starting");
    let _ = app.emit(
        "log",
        format!("\n$ wsl -d {} -- {}\n", cfg.distro, cfg.webapp_command),
    );
    let mut child = match wsl_command(&cfg, &cfg.webapp_command).spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = app.emit("log", format!("[erro] não consegui iniciar o wsl.exe: {e}\n"));
            let _ = app.emit("panel-status", "failed");
            return;
        }
    };
    *procs.webapp_pid.lock().unwrap() = Some(child.id());

    let collected = Arc::new(Mutex::new(String::new()));
    for pipe in [
        child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let a = app.clone();
        let col = collected.clone();
        pump(pipe, move |t| {
            col.lock().unwrap().push_str(&t);
            let _ = a.emit("log", t);
        });
    }
    let p2 = procs.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        let mut g = p2.webapp_pid.lock().unwrap();
        if p2.webapp_gen.load(Ordering::SeqCst) == gen {
            *g = None;
        }
    });

    // Observa a saída até achar o endereço (estável por 2 leituras seguidas) ou estourar 90s.
    let a = app.clone();
    let fallback_url = cfg.webapp_url.clone();
    std::thread::spawn(move || {
        let mut last: Option<String> = None;
        for _ in 0..300 {
            std::thread::sleep(Duration::from_millis(300));
            if procs.webapp_gen.load(Ordering::SeqCst) != gen {
                return; // substituído por um reload
            }
            let (found, sign_in) = {
                let text = collected.lock().unwrap();
                match util::extract_ticket_url(&text) {
                    Some(u) => (Some(u), false),
                    None => match util::extract_sign_in_url(&text, &fallback_url) {
                        Some(u) => (Some(u), true),
                        None => (None, false),
                    },
                }
            };
            if found.is_some() && found == last {
                let url = found.unwrap();
                if sign_in {
                    let _ = a.emit(
                        "log",
                        format!(
                            "[painel] o Webapp pede login (está aberto para a rede): abrindo {url}. \
                             Entre com o usuário e a senha do Webapp; o login fica salvo no app.\n"
                        ),
                    );
                }
                if let Some(panel) = a.get_webview("panel") {
                    match url.parse::<tauri::Url>() {
                        Ok(u) => {
                            let _ = panel.navigate(u);
                            let _ = a.emit("panel-status", "ready");
                        }
                        Err(e) => {
                            let _ = a.emit("log", format!("[erro] link inválido: {e}\n"));
                            let _ = a.emit("panel-status", "failed");
                        }
                    }
                }
                return;
            }
            last = found;
        }
        let _ = a.emit(
            "log",
            format!(
                "[painel] não achei o endereço do painel na saída do comando. Confira se o servidor \
                 está no ar e clique em Recarregar painel (o painel fica em {}).\n",
                cfg.webapp_url
            ),
        );
        let _ = a.emit("panel-status", "failed");
    });
}

fn stop_webapp_proc(procs: &Procs) {
    if let Some(pid) = procs.webapp_pid.lock().unwrap().take() {
        kill_tree(pid);
    }
}

// ---------------------------------------------------------------- janela / layout
fn layout(app: &AppHandle) {
    let Some(win) = app.get_window("main") else { return };
    let (Ok(size), Ok(scale)) = (win.inner_size(), win.scale_factor()) else { return };
    let (w, h) = (size.width as f64 / scale, size.height as f64 / scale);
    if let Some(ui) = app.get_webview("ui") {
        let _ = ui.set_position(LogicalPosition::new(0.0, 0.0));
        let _ = ui.set_size(LogicalSize::new(w, h));
    }
    if let Some(p) = app.get_webview("panel") {
        let _ = p.set_position(LogicalPosition::new(0.0, HEADER_H));
        let _ = p.set_size(LogicalSize::new(w, (h - HEADER_H).max(1.0)));
    }
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn quit(app: &AppHandle) {
    stop_server(app);
    let st = app.state::<AppState>();
    stop_webapp_proc(&st.procs);
    app.exit(0);
}

// ---------------------------------------------------------------- comandos (UI -> Rust)
#[tauri::command]
fn server_start(app: AppHandle) {
    start_server(&app);
}
#[tauri::command]
fn server_stop(app: AppHandle) {
    stop_server(&app);
}
#[tauri::command]
fn server_restart(app: AppHandle) {
    stop_server(&app);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        start_server(&app);
    });
}
#[tauri::command]
fn panel_reload(app: AppHandle) {
    start_webapp(&app);
}
#[tauri::command]
fn select_tab(app: AppHandle, tab: String) {
    if let Some(p) = app.get_webview("panel") {
        if tab == "panel" {
            let _ = p.show();
        } else {
            let _ = p.hide();
        }
    }
}
#[tauri::command]
fn autostart_enabled(app: AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}
#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) {
    let m = app.autolaunch();
    let _ = if enabled { m.enable() } else { m.disable() };
}

// ---------------------------------------------------------------- main
fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .invoke_handler(tauri::generate_handler![
            server_start,
            server_stop,
            server_restart,
            panel_reload,
            select_tab,
            autostart_enabled,
            set_autostart
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let cfg = load_config(&handle);
            app.manage(AppState {
                cfg: cfg.clone(),
                procs: Arc::new(Procs::default()),
            });

            // Iniciar com o Windows (liga na primeira execução se open_at_login = true)
            if cfg.open_at_login && !handle.autolaunch().is_enabled().unwrap_or(false) {
                let _ = handle.autolaunch().enable();
            }

            let hidden = cfg.start_minimized && std::env::args().any(|a| a == "--hidden");
            let window = WindowBuilder::new(app, "main")
                .title("Hermes Launcher")
                .inner_size(1280.0, 800.0)
                .min_inner_size(800.0, 500.0)
                .visible(!hidden)
                .build()?;

            window.add_child(
                WebviewBuilder::new("ui", WebviewUrl::App("index.html".into())),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(1280.0, 800.0),
            )?;
            // O painel é uma página remota (127.0.0.1): fica por cima da UI, sem permissões do Tauri.
            let panel = window.add_child(
                WebviewBuilder::new("panel", WebviewUrl::App("panel.html".into())),
                LogicalPosition::new(0.0, HEADER_H),
                LogicalSize::new(1280.0, 800.0 - HEADER_H),
            )?;
            let _ = panel.hide();
            layout(&handle);

            let h2 = handle.clone();
            window.on_window_event(move |ev| match ev {
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => layout(&h2),
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    if let Some(w) = h2.get_window("main") {
                        let _ = w.hide();
                    }
                }
                _ => {}
            });

            // Bandeja do sistema
            let m_open = MenuItem::with_id(app, "open", "Abrir", true, None::<&str>)?;
            let m_srv = MenuItem::with_id(app, "restart", "Reiniciar servidor", true, None::<&str>)?;
            let m_pnl = MenuItem::with_id(app, "reload", "Recarregar painel", true, None::<&str>)?;
            let m_auto = CheckMenuItem::with_id(
                app,
                "autostart",
                "Iniciar com o Windows",
                true,
                handle.autolaunch().is_enabled().unwrap_or(false),
                None::<&str>,
            )?;
            let m_quit = MenuItem::with_id(app, "quit", "Sair (para o servidor)", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&m_open, &m_srv, &m_pnl, &sep, &m_auto, &sep, &m_quit])?;
            let auto_item = m_auto.clone();
            TrayIconBuilder::new()
                .icon(app.default_window_icon().cloned().ok_or("sem ícone")?)
                .tooltip("Hermes Launcher")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, ev| match ev.id().as_ref() {
                    "open" => show_window(app),
                    "restart" => server_restart(app.clone()),
                    "reload" => start_webapp(app),
                    "autostart" => {
                        let on = auto_item.is_checked().unwrap_or(false);
                        set_autostart(app.clone(), on);
                    }
                    "quit" => quit(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        show_window(tray.app_handle());
                    }
                })
                .build(app)?;

            // Início automático: servidor primeiro, painel depois
            let (srv, pnl, delay) = (cfg.auto_start_server, cfg.auto_start_webapp, cfg.webapp_delay_ms);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1200)); // deixa a UI carregar
                if srv {
                    start_server(&handle);
                }
                if pnl {
                    std::thread::sleep(Duration::from_millis(if srv { delay } else { 0 }));
                    start_webapp(&handle);
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("erro ao iniciar o Hermes Launcher");
}
