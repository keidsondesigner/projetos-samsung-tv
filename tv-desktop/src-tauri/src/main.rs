//! TV Desktop — espelhamento DLNA + controle remoto da TV Samsung num só app.
//!
//! O motor NÃO é copiado: os módulos abaixo apontam (via #[path]) para os arquivos
//! dos projetos `dlna-mirror` e `tv-remote-claude-code` deste mesmo repositório.
//! Corrigiu algo lá, corrigiu aqui.
//!
//!   tv-desktop                 abre o app (ou só a bandeja, com --oculto)
//!   tv-desktop --power on|off  liga/desliga a TV sem janela (usado pelas Automações)

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// ---------------------------------------------------------------- motor do dlna-mirror
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/capture.rs"]
mod capture;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/compose.rs"]
mod compose;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/dlna.rs"]
mod dlna;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/encoder.rs"]
mod encoder;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/server.rs"]
mod server;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/session.rs"]
mod session;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/sps.rs"]
mod sps;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/ts.rs"]
mod ts;
#[allow(dead_code)]
#[path = "../../../dlna-mirror/src/win.rs"]
mod win;

// ---------------------------------------------------------------- motor do tv-remote
#[allow(dead_code)]
#[path = "../../../tv-remote-claude-code/src/automation.rs"]
mod automation;
#[allow(dead_code)]
#[path = "../../../tv-remote-claude-code/src/config.rs"]
mod config;
#[allow(dead_code)]
#[path = "../../../tv-remote-claude-code/src/tv.rs"]
mod tv;
#[allow(dead_code)]
#[path = "../../../tv-remote-claude-code/src/upnp.rs"]
mod upnp;

// ---------------------------------------------------------------- app desktop
mod app;
mod controle;
mod espelho;

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, RunEvent, WindowEvent};

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Chamado pelo Agendador de Tarefas: liga/desliga e sai, sem abrir nada.
    if let Some(i) = args.iter().position(|a| a == "--power") {
        let modo = args.get(i + 1).cloned().unwrap_or_default();
        let code = if automation::run_power(&modo).is_ok() { 0 } else { 1 };
        std::process::exit(code);
    }

    win::init_dpi();
    let oculto = args.iter().any(|a| a == "--oculto");

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|h, _args, _cwd| app::mostrar_janela(h)))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--oculto"]),
        ))
        .manage(app::App::novo())
        .invoke_handler(tauri::generate_handler![
            app::estado,
            app::registro,
            app::opcoes_app,
            app::salvar_opcoes_app,
            app::abrir_pasta_dados,
            espelho::procurar_tvs,
            espelho::escolher_tv,
            espelho::adicionar_tv_ip,
            espelho::monitores,
            espelho::salvar_stream,
            espelho::iniciar_espelho,
            espelho::parar_espelho,
            espelho::miracast,
            controle::tecla,
            controle::texto,
            controle::texto_fim,
            controle::abrir_app,
            controle::atualizar_apps,
            controle::energia,
            controle::parear,
            controle::volume,
            controle::mudo,
            controle::automacoes,
            controle::salvar_automacoes,
        ])
        .setup(move |a| {
            let h = a.handle().clone();
            criar_bandeja(&h)?;
            app::registrar(&h, &format!("TV Desktop {} iniciado", env!("CARGO_PKG_VERSION")));
            controle::iniciar(&h);
            espelho::iniciar_monitor(&h);
            if !oculto {
                app::mostrar_janela(&h);
            }
            Ok(())
        })
        .on_window_event(|janela, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                let h = janela.app_handle();
                let bandeja = h.state::<app::App>().prefs.lock().unwrap().fechar_para_bandeja;
                if bandeja {
                    api.prevent_close();
                    let _ = janela.hide();
                } else {
                    h.exit(0);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("erro ao iniciar o TV Desktop");

    app.run(|h, ev| {
        if let RunEvent::Exit = ev {
            // Sair sempre manda Stop para a TV (senão ela fica tentando tocar o fluxo).
            espelho::parar_agora(h);
            controle::encerrar(h);
        }
    });
}

fn criar_bandeja(h: &tauri::AppHandle) -> tauri::Result<()> {
    let abrir = MenuItem::with_id(h, "abrir", "Abrir TV Desktop", true, None::<&str>)?;
    let espelhar = MenuItem::with_id(h, "espelhar", "Espelhar na TV", true, None::<&str>)?;
    let energia = MenuItem::with_id(h, "energia", "Ligar/desligar a TV", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(h)?;
    let sair = MenuItem::with_id(h, "sair", "Sair", true, None::<&str>)?;
    let menu = Menu::with_items(h, &[&abrir, &espelhar, &energia, &sep, &sair])?;
    let _ = h.state::<app::App>().item_espelhar.set(espelhar);

    let mut tray = TrayIconBuilder::with_id("principal")
        .tooltip("TV Desktop")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|h, ev| match ev.id().as_ref() {
            "abrir" => app::mostrar_janela(h),
            "espelhar" => espelho::alternar(h),
            "energia" => controle::enviar(h, tv::Cmd::Power),
            "sair" => h.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|t, ev| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                app::mostrar_janela(t.app_handle());
            }
        });
    if let Some(icone) = h.default_window_icon() {
        tray = tray.icon(icone.clone());
    }
    tray.build(h)?;
    Ok(())
}
