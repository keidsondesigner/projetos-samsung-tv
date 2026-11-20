//! Configuração persistida em %APPDATA%\tv-remote\config.json
//! (IP da TV, MAC para ligar pela rede e o token de pareamento).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Config {
    /// IP da TV escolhida.
    pub ip: Option<String>,
    /// Nome amigável (só para exibir antes de conectar).
    pub name: Option<String>,
    /// MAC da TV, usado no Wake-on-LAN para ligar.
    pub mac: Option<String>,
    /// Token de pareamento devolvido pela TV após o "Permitir".
    pub token: Option<String>,
    /// Automação: ligar a TV.
    #[serde(default = "Schedule::default_on")]
    pub power_on: Schedule,
    /// Automação: desligar a TV.
    #[serde(default = "Schedule::default_off")]
    pub power_off: Schedule,
}

/// Dias da semana + horário de uma automação.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Schedule {
    pub enabled: bool,
    /// Domingo..Sábado
    pub days: [bool; 7],
    pub hour: u8,
    pub minute: u8,
}

impl Schedule {
    pub fn default_on() -> Self {
        // seg–sex às 07:00
        Schedule { enabled: false, days: [false, true, true, true, true, true, false], hour: 7, minute: 0 }
    }

    pub fn default_off() -> Self {
        // todos os dias às 23:30
        Schedule { enabled: false, days: [true; 7], hour: 23, minute: 30 }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            ip: None,
            name: None,
            mac: None,
            token: None,
            power_on: Schedule::default_on(),
            power_off: Schedule::default_off(),
        }
    }
}

/// Pasta de dados do app (%APPDATA%\tv-remote).
pub fn dir() -> PathBuf {
    path().parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("tv-remote").join("config.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if let Err(e) = std::fs::write(&p, json) {
                eprintln!("não consegui salvar {}: {e}", p.display());
            }
        }
    }
}
