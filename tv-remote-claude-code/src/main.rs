//! tv-remote — controle remoto da TV Samsung (Tizen) no Windows.
//!
//! Uso:
//!   tv-remote                 abre o controle (acha a TV sozinho)
//!   tv-remote --ip 192.168.15.5
//!   tv-remote --power on|off  liga/desliga sem janela (usado pelas Automações)
//!   tv-remote --snapshot ui.png [--state main|offline|apps|numbers|more|text|settings|picker|auto]

// Sem janela de console no Windows (só no build release).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod automation;
mod config;
#[allow(dead_code)] // design system compartilhado com o dlna-mirror
mod draw;
mod gui;
mod tv;
mod upnp;

use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();

    if let Some(mode) = value("--power") {
        return automation::run_power(&mode);
    }
    if let Some(path) = value("--snapshot") {
        let state = value("--state").unwrap_or_else(|| "main".into());
        return gui::snapshot(&PathBuf::from(path), &state);
    }
    gui::run(value("--ip"))
}
