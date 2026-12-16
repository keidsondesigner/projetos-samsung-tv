//! Controle remoto: liga as threads do tv-remote (WebSocket da TV e volume UPnP)
//! à interface, e as Automações (Agendador de Tarefas do Windows).

use serde::Serialize;
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Manager};

use crate::app::{self, App};
use crate::automation;
use crate::config::Schedule;
use crate::tv::{self, Cmd, Event, Status, Target};
use crate::upnp::{self, AudioCmd, AudioEvent};

/// Teclas aceitas vindas da interface (lista fechada: a interface não manda texto livre como tecla).
const TECLAS: &[&str] = &[
    "KEY_0", "KEY_1", "KEY_2", "KEY_3", "KEY_4", "KEY_5", "KEY_6", "KEY_7", "KEY_8", "KEY_9",
    "KEY_CH", "KEY_CHDOWN", "KEY_CHUP", "KEY_PRECH", "KEY_GUIDE", "KEY_INFO", "KEY_TOOLS",
    "KEY_UP", "KEY_DOWN", "KEY_LEFT", "KEY_RIGHT", "KEY_ENTER", "KEY_RETURN", "KEY_EXIT",
    "KEY_HOME", "KEY_MENU", "KEY_SOURCE", "KEY_POWER",
    "KEY_PLAY", "KEY_PAUSE", "KEY_FF", "KEY_REWIND",
    "KEY_VOLUP", "KEY_VOLDOWN", "KEY_MUTE",
    "KEY_RED", "KEY_GREEN", "KEY_YELLOW", "KEY_CYAN",
];

fn alvo(cfg: &crate::config::Config) -> Option<Target> {
    cfg.ip.clone().map(|ip| Target { ip, mac: cfg.mac.clone(), token: cfg.token.clone() })
}

pub fn enviar(h: &AppHandle, cmd: Cmd) {
    if let Some(tx) = h.state::<App>().tv_tx.get() {
        let _ = tx.lock().unwrap().send(cmd);
    }
}

fn enviar_audio(h: &AppHandle, cmd: AudioCmd) {
    if let Some(tx) = h.state::<App>().audio_tx.get() {
        let _ = tx.lock().unwrap().send(cmd);
    }
}

/// Sobe as duas threads do tv-remote e as "bombas" que repassam os eventos para a interface.
pub fn iniciar(h: &AppHandle) {
    let st = h.state::<App>();
    let (target, ip) = {
        let mut cfg = st.tv_cfg.lock().unwrap();
        // primeira vez no TV Desktop mas a TV já escolhida no espelhamento: usa o mesmo IP
        let p = st.prefs.lock().unwrap();
        if cfg.ip.is_none() {
            if let Some(ip) = &p.tv_ip {
                cfg.ip = Some(ip.clone());
                cfg.name = p.tv_nome.clone();
                cfg.save();
            }
        }
        (alvo(&cfg), cfg.ip.clone())
    };

    let (cmd_tx, cmd_rx) = channel();
    let (ev_tx, ev_rx) = channel();
    let _ = st.tv_tx.set(Mutex::new(cmd_tx));
    tv::spawn(target, cmd_rx, ev_tx, || {});

    let (acmd_tx, acmd_rx) = channel();
    let (aev_tx, aev_rx) = channel();
    let _ = st.audio_tx.set(Mutex::new(acmd_tx));
    upnp::spawn_audio(acmd_rx, aev_tx, || {});
    enviar_audio(h, AudioCmd::SetTv(ip));

    // eventos da TV — mesma lógica de gui.rs::handle_msgs do tv-remote
    let h1 = h.clone();
    thread::spawn(move || {
        for ev in ev_rx {
            let st = h1.state::<App>();
            match ev {
                Event::Status(s) => {
                    let (_, txt) = app::status_texto(Some(&s));
                    let mut r = st.remoto.lock().unwrap();
                    if r.status.as_ref() != Some(&s) {
                        if s != Status::Connected {
                            r.ime = false;
                        }
                        r.status = Some(s);
                        drop(r);
                        app::registrar(&h1, &format!("Controle: {txt}"));
                    }
                }
                Event::Info(info) => {
                    {
                        let mut cfg = st.tv_cfg.lock().unwrap();
                        let mut sujo = false;
                        if info.mac.is_some() && info.mac != cfg.mac {
                            cfg.mac = info.mac.clone();
                            sujo = true;
                        }
                        if cfg.name.as_deref() != Some(info.name.as_str()) {
                            cfg.name = Some(info.name.clone());
                            sujo = true;
                        }
                        if sujo {
                            cfg.save();
                        }
                    }
                    st.remoto.lock().unwrap().info = Some(info);
                }
                Event::Token(t) => {
                    let mut cfg = st.tv_cfg.lock().unwrap();
                    cfg.token = Some(t);
                    cfg.save();
                    drop(cfg);
                    app::registrar(&h1, "Pareado com a TV (token salvo).");
                }
                Event::Apps(apps) => st.remoto.lock().unwrap().apps = apps,
                Event::Ime(on) => st.remoto.lock().unwrap().ime = on,
                Event::Notice(n) => {
                    st.remoto.lock().unwrap().aviso = Some(n.clone());
                    app::registrar(&h1, &format!("Controle: {n}"));
                }
            }
            app::emitir(&h1);
        }
    });

    let h2 = h.clone();
    thread::spawn(move || {
        for AudioEvent::State { volume, mute } in aev_rx {
            {
                let st = h2.state::<App>();
                let mut r = st.remoto.lock().unwrap();
                r.volume = volume;
                r.mudo = mute;
            }
            app::emitir(&h2);
        }
    });
}

pub fn encerrar(h: &AppHandle) {
    enviar(h, Cmd::Quit);
}

/// Chamado quando a TV do espelhamento muda: o controle passa a apontar para ela.
/// (Mesma regra do choose_tv do tv-remote: IP novo = esquece MAC e token.)
pub fn escolher_tv_remoto(h: &AppHandle, ip: String, nome: Option<String>) {
    let st = h.state::<App>();
    let t = {
        let mut cfg = st.tv_cfg.lock().unwrap();
        if cfg.ip.as_deref() != Some(ip.as_str()) {
            cfg.ip = Some(ip.clone());
            cfg.name = nome;
            cfg.mac = None;
            cfg.token = None;
            cfg.save();
            let mut r = st.remoto.lock().unwrap();
            r.info = None;
            r.apps.clear();
            r.volume = None;
            r.mudo = None;
        }
        alvo(&cfg)
    };
    if let Some(t) = t {
        enviar(h, Cmd::SetTarget(t));
    }
    enviar_audio(h, AudioCmd::SetTv(Some(ip)));
}

fn exigir_conexao(h: &AppHandle) -> Result<(), String> {
    let st = h.state::<App>();
    let r = st.remoto.lock().unwrap();
    match &r.status {
        Some(Status::Connected) => Ok(()),
        Some(Status::AwaitingApproval) => Err("Aceite o pedido de permissão na TV primeiro".into()),
        Some(Status::Denied) => Err("A TV recusou: use Opções › Parear de novo".into()),
        _ => Err("TV não conectada".into()),
    }
}

// ------------------------------------------------------------------ comandos

#[tauri::command]
pub fn tecla(h: AppHandle, tecla: String) -> Result<(), String> {
    let k: &'static str = TECLAS.iter().copied().find(|k| *k == tecla).ok_or("tecla desconhecida")?;
    exigir_conexao(&h)?;
    enviar(&h, Cmd::Key(k));
    if matches!(k, "KEY_VOLUP" | "KEY_VOLDOWN" | "KEY_MUTE") {
        let h = h.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(450));
            enviar_audio(&h, AudioCmd::Refresh);
        });
    }
    Ok(())
}

#[tauri::command]
pub fn texto(h: AppHandle, texto: String) -> Result<(), String> {
    exigir_conexao(&h)?;
    enviar(&h, Cmd::Text(texto.chars().take(500).collect()));
    Ok(())
}

#[tauri::command]
pub fn texto_fim(h: AppHandle) -> Result<(), String> {
    exigir_conexao(&h)?;
    enviar(&h, Cmd::TextEnd);
    Ok(())
}

#[tauri::command]
pub fn abrir_app(h: AppHandle, id: String, tipo: i64) -> Result<(), String> {
    exigir_conexao(&h)?;
    enviar(&h, Cmd::Launch { id, app_type: tipo });
    Ok(())
}

#[tauri::command]
pub fn atualizar_apps(h: AppHandle) {
    enviar(&h, Cmd::RefreshApps);
}

/// Liga (Wake-on-LAN) ou desliga — funciona mesmo desconectado (para ligar).
#[tauri::command]
pub fn energia(h: AppHandle) {
    enviar(&h, Cmd::Power);
}

#[tauri::command]
pub fn parear(h: AppHandle) {
    {
        let st = h.state::<App>();
        let mut cfg = st.tv_cfg.lock().unwrap();
        cfg.token = None;
        cfg.save();
    }
    app::registrar(&h, "Pareando de novo: aceite o pedido na TV.");
    enviar(&h, Cmd::Repair);
}

#[tauri::command]
pub fn volume(h: AppHandle, valor: u32) {
    enviar_audio(&h, AudioCmd::SetVolume(valor.min(100)));
}

#[tauri::command]
pub fn mudo(h: AppHandle, ligado: bool) {
    enviar_audio(&h, AudioCmd::SetMute(ligado));
}

// ------------------------------------------------------------------ automações

#[derive(Serialize)]
pub struct AutomacoesDto {
    ligar: Schedule,
    desligar: Schedule,
    ultima: Option<String>,
}

#[tauri::command]
pub fn automacoes(h: AppHandle) -> AutomacoesDto {
    let cfg = h.state::<App>().tv_cfg.lock().unwrap().clone();
    AutomacoesDto { ligar: cfg.power_on, desligar: cfg.power_off, ultima: automation::last_run() }
}

#[tauri::command]
pub async fn salvar_automacoes(h: AppHandle, ligar: Schedule, desligar: Schedule) -> Result<String, String> {
    let msg = tauri::async_runtime::spawn_blocking(move || automation::apply(&ligar, &desligar))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))?;
    {
        let st = h.state::<App>();
        let mut cfg = st.tv_cfg.lock().unwrap();
        cfg.power_on = ligar;
        cfg.power_off = desligar;
        cfg.save();
    }
    app::registrar(&h, &msg);
    Ok(msg)
}
