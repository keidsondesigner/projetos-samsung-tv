//! Automações: ligar/desligar a TV em dias e horários escolhidos.
//!
//! As regras viram tarefas do Agendador de Tarefas do Windows (schtasks), que
//! executam `tv-remote.exe --power on|off` mesmo com o controle fechado.
//! O modo `--power` roda sem janela e registra o resultado em automacao.log.

use anyhow::{Context, Result, anyhow, bail};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{self, Config, Schedule};
use crate::tv::{self, Cmd, Event, Status, Target};

pub const TASK_ON: &str = "TV Remote - Ligar";
pub const TASK_OFF: &str = "TV Remote - Desligar";
const SCHTASKS_DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
pub const DAY_LETTERS: [&str; 7] = ["D", "S", "T", "Q", "Q", "S", "S"];
pub const DAY_NAMES: [&str; 7] = ["dom", "seg", "ter", "qua", "qui", "sex", "sáb"];

/// Descrição curta ("seg a sex", "todos os dias", "sáb, dom"...).
pub fn describe_days(days: &[bool; 7]) -> String {
    let n = days.iter().filter(|d| **d).count();
    if n == 7 {
        return "todos os dias".into();
    }
    if n == 0 {
        return "nenhum dia".into();
    }
    if *days == [false, true, true, true, true, true, false] {
        return "seg a sex".into();
    }
    if *days == [true, false, false, false, false, false, true] {
        return "fins de semana".into();
    }
    // segunda primeiro, domingo por último; dias seguidos viram "seg a qui"
    let order = [1usize, 2, 3, 4, 5, 6, 0];
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < order.len() {
        if !days[order[i]] {
            i += 1;
            continue;
        }
        let start = i;
        while i + 1 < order.len() && days[order[i + 1]] {
            i += 1;
        }
        let run = i - start + 1;
        match run {
            1 => parts.push(DAY_NAMES[order[start]].into()),
            2 => {
                parts.push(DAY_NAMES[order[start]].into());
                parts.push(DAY_NAMES[order[i]].into());
            }
            _ => parts.push(format!("{} a {}", DAY_NAMES[order[start]], DAY_NAMES[order[i]])),
        }
        i += 1;
    }
    parts.join(", ")
}

/// Argumentos do `schtasks /Create` para uma regra.
pub fn create_args(task: &str, sched: &Schedule, exe: &str, mode: &str) -> Result<Vec<String>> {
    let days: Vec<&str> = (0..7).filter(|&i| sched.days[i]).map(|i| SCHTASKS_DAYS[i]).collect();
    if days.is_empty() {
        bail!("escolha ao menos um dia");
    }
    if sched.hour > 23 || sched.minute > 59 {
        bail!("horário inválido");
    }
    Ok(vec![
        "/Create".into(),
        "/F".into(),
        "/TN".into(),
        task.into(),
        "/SC".into(),
        "WEEKLY".into(),
        "/D".into(),
        days.join(","),
        "/ST".into(),
        format!("{:02}:{:02}", sched.hour, sched.minute),
        "/TR".into(),
        format!("\"{exe}\" --power {mode}"),
    ])
}

#[cfg(windows)]
fn schtasks(args: &[String]) -> Result<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("schtasks")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("não consegui executar o schtasks")?;
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    if out.status.success() { Ok(text) } else { Err(anyhow!(text.trim().to_string())) }
}

#[cfg(not(windows))]
fn schtasks(_args: &[String]) -> Result<String> {
    bail!("o agendamento usa o Agendador de Tarefas do Windows")
}

/// Grava (ou remove) as duas tarefas no Agendador do Windows.
pub fn apply(on: &Schedule, off: &Schedule) -> Result<String> {
    let exe = std::env::current_exe().context("caminho do executável")?;
    let exe = exe.to_string_lossy().to_string();
    let mut done = Vec::new();
    for (task, sched, mode, label) in [(TASK_ON, on, "on", "Ligar"), (TASK_OFF, off, "off", "Desligar")] {
        if sched.enabled {
            let args = create_args(task, sched, &exe, mode).map_err(|e| anyhow!("{label}: {e}"))?;
            schtasks(&args).map_err(|e| anyhow!("{label}: {e}"))?;
            done.push(format!("{label} {} às {:02}:{:02}", describe_days(&sched.days), sched.hour, sched.minute));
        } else {
            // remover uma tarefa que não existe não é erro
            let _ = schtasks(&["/Delete".into(), "/F".into(), "/TN".into(), task.into()]);
        }
    }
    Ok(if done.is_empty() { "Automações desligadas".into() } else { format!("Agendado: {}", done.join(" · ")) })
}

// ------------------------------------------------------------------ execução

fn log_path() -> std::path::PathBuf {
    config::dir().join("automacao.log")
}

fn log(line: &str) {
    let _ = std::fs::create_dir_all(config::dir());
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%d/%m %H:%M"));
    }
}

/// Última linha do log (para mostrar na tela de Automações).
pub fn last_run() -> Option<String> {
    let text = std::fs::read_to_string(log_path()).ok()?;
    text.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string)
}

/// `tv-remote --power on|off`: chamado pelo Agendador, sem janela.
pub fn run_power(mode: &str) -> Result<()> {
    let on = match mode {
        "on" | "ligar" => true,
        "off" | "desligar" => false,
        _ => bail!("use --power on ou --power off"),
    };
    let label = if on { "ligar" } else { "desligar" };
    let result = power(on);
    match &result {
        Ok(msg) => log(&format!("{label}: {msg}")),
        Err(e) => log(&format!("{label}: ERRO — {e:#}")),
    }
    result.map(|_| ())
}

fn power(on: bool) -> Result<String> {
    let mut cfg = Config::load();
    let ip = cfg.ip.clone().ok_or_else(|| anyhow!("nenhuma TV configurada (abra o controle uma vez)"))?;
    let info = tv::rest_info(&ip).ok();
    let is_on = info.as_ref().is_some_and(|i| i.power_state.as_deref() != Some("standby"));

    if on {
        if is_on {
            return Ok("a TV já estava ligada".into());
        }
        if info.is_some() {
            // em espera com a rede ativa: o botão power acorda
            send_key(&mut cfg, "KEY_POWER")?;
            return Ok("ligada (tecla power)".into());
        }
        let mac = cfg.mac.clone().ok_or_else(|| anyhow!("MAC da TV desconhecido (conecte o controle com a TV ligada uma vez)"))?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut next_wol = Instant::now();
        while Instant::now() < deadline {
            if Instant::now() >= next_wol {
                tv::wake_on_lan(&mac, &ip)?;
                next_wol = Instant::now() + Duration::from_secs(10);
            }
            thread::sleep(Duration::from_secs(2));
            if tv::rest_info(&ip).is_ok() {
                return Ok("ligada (Wake-on-LAN)".into());
            }
        }
        bail!("a TV não respondeu ao Wake-on-LAN — confira \"Ligar com dispositivo móvel\" na TV")
    } else {
        if !is_on {
            return Ok("a TV já estava desligada".into());
        }
        send_key(&mut cfg, "KEY_POWER")?;
        Ok("desligada".into())
    }
}

/// Conecta (usando o token salvo), envia uma tecla e desconecta.
fn send_key(cfg: &mut Config, key: &'static str) -> Result<()> {
    let target = Target { ip: cfg.ip.clone().unwrap_or_default(), mac: cfg.mac.clone(), token: cfg.token.clone() };
    let (cmd_tx, cmd_rx) = channel();
    let (ev_tx, ev_rx) = channel();
    tv::spawn(Some(target), cmd_rx, ev_tx, || {});
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        match ev_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Status(Status::Connected)) => {
                let _ = cmd_tx.send(Cmd::Key(key));
                thread::sleep(Duration::from_millis(900)); // deixa a tecla sair antes de fechar
                let _ = cmd_tx.send(Cmd::Quit);
                return Ok(());
            }
            Ok(Event::Status(Status::Denied)) => {
                let _ = cmd_tx.send(Cmd::Quit);
                bail!("a TV recusou a conexão — pareie de novo pelo controle");
            }
            Ok(Event::Token(t)) => {
                cfg.token = Some(t);
                cfg.save();
            }
            _ => {}
        }
    }
    let _ = cmd_tx.send(Cmd::Quit);
    bail!("não consegui conectar na TV a tempo (pareamento pendente?)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schtasks_args() {
        let s = Schedule { enabled: true, days: [false, true, true, true, true, true, false], hour: 7, minute: 5 };
        let a = create_args(TASK_ON, &s, r"C:\Apps\tv-remote.exe", "on").unwrap();
        assert_eq!(a[7], "MON,TUE,WED,THU,FRI");
        assert_eq!(a[9], "07:05");
        assert_eq!(a[11], r#""C:\Apps\tv-remote.exe" --power on"#);
        let none = Schedule { days: [false; 7], ..s };
        assert!(create_args(TASK_ON, &none, "x", "on").is_err());
    }

    #[test]
    fn day_descriptions() {
        assert_eq!(describe_days(&[true; 7]), "todos os dias");
        assert_eq!(describe_days(&[false, true, true, true, true, true, false]), "seg a sex");
        assert_eq!(describe_days(&[true, false, false, false, false, false, true]), "fins de semana");
        assert_eq!(describe_days(&[true, true, false, true, false, false, false]), "seg, qua, dom");
        assert_eq!(describe_days(&[false, true, true, true, true, true, true]), "seg a sáb");
        assert_eq!(describe_days(&[true, false, true, true, true, false, true]), "ter a qui, sáb, dom");
    }
}
