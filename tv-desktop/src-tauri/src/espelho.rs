//! Espelhamento: escolha da TV, início/parada da `Session` do dlna-mirror,
//! estatísticas e miniatura ao vivo.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::Serialize;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};

use crate::app::{self, App, StreamPrefs};
use crate::dlna::{self, Renderer};
use crate::session::Session;

// ------------------------------------------------------------------ TVs

#[tauri::command]
pub async fn procurar_tvs(h: AppHandle) -> Result<(), String> {
    let st = h.state::<App>();
    if st.procurando.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    app::emitir(&h);
    let h2 = h.clone();
    let achadas = tauri::async_runtime::spawn_blocking(move || dlna::discover(Duration::from_secs(3)))
        .await
        .map_err(|e| e.to_string())?;
    let st = h2.state::<App>();
    st.procurando.store(false, Ordering::SeqCst);
    app::registrar(&h2, &format!("Procura de TVs: {} encontrada(s)", achadas.len()));
    let escolhida = st.prefs.lock().unwrap().tv_location.clone();
    // se nada estava escolhido, já fica com a primeira Samsung
    let auto = if escolhida.is_none() { dlna::pick(&achadas, None) } else { None };
    *st.tvs.lock().unwrap() = achadas;
    if let Some(r) = auto {
        definir_tv(&h2, &r);
    }
    app::emitir(&h2);
    Ok(())
}

/// Grava a TV para o espelhamento e aponta o controle remoto para o mesmo IP.
fn definir_tv(h: &AppHandle, r: &Renderer) {
    let st = h.state::<App>();
    {
        let mut p = st.prefs.lock().unwrap();
        p.tv_location = Some(r.location.clone());
        p.tv_nome = Some(r.name.clone());
        p.tv_ip = Some(r.ip.to_string());
        p.salvar();
    }
    {
        let mut tvs = st.tvs.lock().unwrap();
        if !tvs.iter().any(|t| t.location == r.location) {
            tvs.push(r.clone());
        }
    }
    crate::controle::escolher_tv_remoto(h, r.ip.to_string(), Some(r.name.clone()));
    app::registrar(h, &format!("TV escolhida: {r}"));
}

#[tauri::command]
pub fn escolher_tv(h: AppHandle, location: String) -> Result<(), String> {
    let r = h
        .state::<App>()
        .tvs
        .lock()
        .unwrap()
        .iter()
        .find(|t| t.location == location)
        .cloned()
        .ok_or("TV não está na lista — procure de novo")?;
    definir_tv(&h, &r);
    app::emitir(&h);
    Ok(())
}

/// Quando a procura (multicast) não acha a TV: tenta direto http://IP:9197/dmr.
#[tauri::command]
pub async fn adicionar_tv_ip(h: AppHandle, ip: String) -> Result<(), String> {
    let ip = ip.trim().to_string();
    if ip.parse::<std::net::IpAddr>().is_err() {
        return Err("IP inválido (ex.: 192.168.0.20)".into());
    }
    let r = tauri::async_runtime::spawn_blocking(move || dlna::probe_samsung(&ip))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("a TV não respondeu nesse IP: {e:#}"))?;
    definir_tv(&h, &r);
    app::emitir(&h);
    Ok(())
}

#[derive(Serialize)]
pub struct MonitorDto {
    indice: usize,
    nome: String,
    largura: u32,
    altura: u32,
    principal: bool,
}

#[tauri::command]
pub fn monitores() -> Vec<MonitorDto> {
    crate::capture::list_monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| MonitorDto { indice: m.index, nome: m.name, largura: m.width, altura: m.height, principal: m.primary })
        .collect()
}

#[tauri::command]
pub fn miracast() {
    crate::win::open_cast_flyout();
}

// ------------------------------------------------------------------ início / parada

/// Acha a TV gravada: na lista da última procura, pela URL salva ou direto pelo IP.
fn resolver_tv(h: &AppHandle) -> Result<Renderer, String> {
    let st = h.state::<App>();
    let (loc, ip) = {
        let p = st.prefs.lock().unwrap();
        (p.tv_location.clone(), p.tv_ip.clone())
    };
    if let Some(loc) = &loc {
        if let Some(r) = st.tvs.lock().unwrap().iter().find(|t| &t.location == loc) {
            return Ok(r.clone());
        }
        if let Ok(Some(r)) = dlna::describe(loc) {
            return Ok(r);
        }
    }
    if let Some(ip) = &ip {
        if let Ok(r) = dlna::probe_samsung(ip) {
            return Ok(r);
        }
    }
    let achadas = dlna::discover(Duration::from_secs(3));
    let r = dlna::pick(&achadas, None);
    *st.tvs.lock().unwrap() = achadas;
    match r {
        Some(r) => {
            definir_tv(h, &r);
            Ok(r)
        }
        None => Err("nenhuma TV encontrada. Ligue a TV, confira a rede e libere o app no Firewall (rede Privada).".into()),
    }
}

fn mudar_status(h: &AppHandle, status: &str, erro: Option<String>) {
    {
        let st = h.state::<App>();
        let mut e = st.espelho.lock().unwrap();
        e.status = status.into();
        e.erro = erro;
        if status != "espelhando" {
            e.fps = 0.0;
            e.clientes = 0;
            e.segundos = 0;
        }
    }
    app::emitir(h);
}

fn iniciar_bloqueando(h: &AppHandle) -> Result<(), String> {
    {
        let st = h.state::<App>();
        let mut e = st.espelho.lock().unwrap();
        if e.status != "parado" {
            return Ok(());
        }
        e.status = "iniciando".into();
        e.erro = None;
    }
    app::emitir(h);
    let res = (|| {
        let tv = resolver_tv(h)?;
        let cfg = h.state::<App>().prefs.lock().unwrap().stream.para_config();
        app::registrar(h, &format!("Espelhando {}x{} @ {} fps, {} kbps em {}", cfg.width, cfg.height, cfg.fps, cfg.bitrate_kbps, tv.name));
        Session::start(&cfg, Some(tv)).map_err(|e| format!("{e:#}"))
    })();
    match res {
        Ok(s) => {
            let st = h.state::<App>();
            {
                let mut e = st.espelho.lock().unwrap();
                e.url = Some(s.url.clone());
                e.tv = s.renderer.as_ref().map(|r| r.name.clone());
            }
            *st.sessao.lock().unwrap() = Some(s);
            app::registrar(h, "Play enviado. Se a TV pedir permissão para este PC, aceite no controle.");
            mudar_status(h, "espelhando", None);
            Ok(())
        }
        Err(e) => {
            app::registrar(h, &format!("Não consegui espelhar: {e}"));
            mudar_status(h, "parado", Some(e.clone()));
            Err(e)
        }
    }
}

fn parar_bloqueando(h: &AppHandle) {
    let sessao = h.state::<App>().sessao.lock().unwrap().take();
    if let Some(s) = sessao {
        mudar_status(h, "parando", None);
        if let Err(e) = s.stop() {
            app::registrar(h, &format!("Ao parar: {e:#}"));
        }
        app::registrar(h, "Espelhamento parado (Stop enviado à TV).");
    }
    mudar_status(h, "parado", None);
}

#[tauri::command]
pub async fn iniciar_espelho(h: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || iniciar_bloqueando(&h)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn parar_espelho(h: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || parar_bloqueando(&h)).await.map_err(|e| e.to_string())
}

/// Menu da bandeja.
pub fn alternar(h: &AppHandle) {
    let h = h.clone();
    thread::spawn(move || {
        let ativo = h.state::<App>().sessao.lock().unwrap().is_some();
        if ativo { parar_bloqueando(&h) } else { let _ = iniciar_bloqueando(&h); }
    });
}

/// Ao sair do app.
pub fn parar_agora(h: &AppHandle) {
    if let Some(s) = h.state::<App>().sessao.lock().unwrap().take() {
        let _ = s.stop();
    }
}

/// Salva os ajustes de vídeo; se estiver espelhando e algo mudou, reinicia o envio.
#[tauri::command]
pub async fn salvar_stream(h: AppHandle, stream: StreamPrefs) -> Result<bool, String> {
    let mudou = {
        let st = h.state::<App>();
        let mut p = st.prefs.lock().unwrap();
        let mudou = p.stream != stream;
        p.stream = stream;
        p.salvar();
        mudou
    };
    let ativo = h.state::<App>().sessao.lock().unwrap().is_some();
    app::emitir(&h);
    if mudou && ativo {
        app::registrar(&h, "Ajustes mudaram: reiniciando o envio (a TV leva alguns segundos para voltar).");
        tauri::async_runtime::spawn_blocking(move || {
            parar_bloqueando(&h);
            iniciar_bloqueando(&h)
        })
        .await
        .map_err(|e| e.to_string())??;
        return Ok(true);
    }
    Ok(false)
}

// ------------------------------------------------------------------ monitor (fps, clientes, miniatura)

pub fn iniciar_monitor(h: &AppHandle) {
    let h = h.clone();
    thread::spawn(move || {
        let mut ultimo_n = 0u64;
        let mut ultimo_t = Instant::now();
        let mut ultima_previa = u64::MAX;
        loop {
            thread::sleep(Duration::from_millis(500));
            let st = h.state::<App>();
            let (vivo, shared, clientes, desde) = {
                let s = st.sessao.lock().unwrap();
                match s.as_ref() {
                    Some(s) => (s.is_alive(), Some(s.shared.clone()), s.clients(), s.started),
                    None => (true, None, 0, Instant::now()),
                }
            };
            let Some(shared) = shared else {
                ultimo_n = 0;
                ultima_previa = u64::MAX;
                continue;
            };
            if !vivo {
                app::registrar(&h, "O codificador parou inesperadamente.");
                if let Some(s) = st.sessao.lock().unwrap().take() {
                    let erro = s.stop().err().map(|e| format!("{e:#}"));
                    mudar_status(&h, "parado", Some(erro.unwrap_or_else(|| "o envio parou".into())));
                }
                continue;
            }
            let n = shared.encoded_frames.load(Ordering::Relaxed);
            let dt = ultimo_t.elapsed().as_secs_f64().max(0.001);
            let fps = if ultimo_n == 0 { 0.0 } else { (n.saturating_sub(ultimo_n)) as f64 / dt };
            ultimo_n = n.max(1);
            ultimo_t = Instant::now();
            {
                let mut e = st.espelho.lock().unwrap();
                e.fps = (fps * 10.0).round() / 10.0;
                e.clientes = clientes;
                e.segundos = desde.elapsed().as_secs();
            }
            let _ = h.emit("espelho", st.espelho.lock().unwrap().clone());

            // miniatura só com a janela visível (economiza CPU na bandeja)
            let visivel = h.get_webview_window("main").and_then(|w| w.is_visible().ok()).unwrap_or(false);
            if visivel {
                let png = {
                    let p = shared.preview.lock().unwrap();
                    match p.as_ref() {
                        Some(p) if p.seq != ultima_previa => {
                            ultima_previa = p.seq;
                            p.pixmap.encode_png().ok()
                        }
                        _ => None,
                    }
                };
                if let Some(png) = png {
                    let _ = h.emit("previa", format!("data:image/png;base64,{}", B64.encode(png)));
                }
            }
        }
    });
}
