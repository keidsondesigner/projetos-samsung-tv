//! Funções puras (testáveis em qualquer SO): limpar ANSI, decodificar saída do wsl.exe
//! e achar o endereço do painel impresso por `hermes webapp` (link com ticket ou, com login,
//! o endereço da tela de login).

/// Remove sequências de escape ANSI/OSC e normaliza `\r` solto.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            match it.peek() {
                Some('[') => {
                    it.next();
                    for n in it.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    it.next();
                    while let Some(n) = it.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            it.next(); // ESC \
                            break;
                        }
                    }
                }
                Some(_) => {
                    it.next();
                }
                None => {}
            }
        } else if c == '\r' {
            if it.peek() != Some(&'\n') {
                out.push('\n');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Decodifica pedaços de bytes de um processo. Mensagens do próprio `wsl.exe` vêm em
/// UTF-16LE; a saída do Linux vem em UTF-8 (com caracteres que podem cortar entre pedaços).
#[derive(Default)]
pub struct Decoder {
    carry: Vec<u8>,
}

impl Decoder {
    pub fn push(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.carry);
        bytes.extend_from_slice(chunk);
        if bytes.len() >= 2 && bytes[1] == 0 {
            // UTF-16LE
            let even = bytes.len() & !1;
            if even < bytes.len() {
                self.carry = bytes[even..].to_vec();
            }
            let units: Vec<u16> = bytes[..even]
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            return String::from_utf16_lossy(&units);
        }
        match std::str::from_utf8(&bytes) {
            Ok(s) => s.to_string(),
            Err(e) => {
                let valid = e.valid_up_to();
                if e.error_len().is_none() {
                    self.carry = bytes[valid..].to_vec();
                    String::from_utf8_lossy(&bytes[..valid]).into_owned()
                } else {
                    String::from_utf8_lossy(&bytes).into_owned()
                }
            }
        }
    }
}

fn url_safe(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c))
}

/// Acha `http://127.0.0.1:PORTA/...#ticket=...` no texto. Se o terminal quebrou a linha no
/// meio do link, junta a continuação (linha seguinte sem espaços).
pub fn extract_ticket_url(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_end();
        let Some(idx) = t.find("http://").or_else(|| t.find("https://")) else {
            continue;
        };
        let rest = &t[idx..];
        let mut token = rest.split_whitespace().next()?.to_string();
        let reaches_eol = rest.trim_end().len() == token.len();
        if reaches_eol {
            let mut j = i + 1;
            while j < lines.len() {
                let next = lines[j].trim();
                if next.is_empty() || next.contains(char::is_whitespace) || !url_safe(next) {
                    break;
                }
                if next.starts_with("http") {
                    break;
                }
                token.push_str(next);
                j += 1;
            }
        }
        if token.contains("ticket=") && url_safe(&token) {
            return Some(token);
        }
    }
    None
}

/// Frase que o `hermes webapp` imprime quando o Webapp está atrás do login (host além do
/// 127.0.0.1, como `0.0.0.0` para o celular pelo Tailscale): não existe link de uso único.
const SIGN_IN_PHRASE: &str = "sign in with your dashboard account";

/// Troca o host de um `http(s)://HOST:PORTA/...` por `127.0.0.1` quando ele não é local.
/// O Windows alcança o WSL por `localhost` (encaminhamento do WSL2); `0.0.0.0` não é um
/// destino e o IP do Tailscale do WSL não existe no Windows.
pub fn to_loopback(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let after = &url[scheme_end + 3..];
    let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..auth_end];
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        match rest.find(']') {
            Some(i) => (&authority[..i + 2], &rest[i + 1..]),
            None => (authority, ""),
        }
    } else {
        match authority.rfind(':') {
            Some(i) => (&authority[..i], &authority[i..]),
            None => (authority, ""),
        }
    };
    if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return url.to_string();
    }
    format!("{}127.0.0.1{}{}", &url[..scheme_end + 3], port, &after[auth_end..])
}

/// Webapp com login: devolve o endereço do painel (o impresso pelo `hermes webapp --no-open`,
/// ou `fallback` quando ele só diz que abriu o navegador). `None` se a saída não fala em login.
pub fn extract_sign_in_url(text: &str, fallback: &str) -> Option<String> {
    let mut asked = false;
    for line in text.lines() {
        let lower = line.to_lowercase();
        let Some(at) = lower.find(SIGN_IN_PHRASE) else {
            continue;
        };
        asked = true;
        let tail = &line[at + SIGN_IN_PHRASE.len()..];
        let Some(idx) = tail.find("http://").or_else(|| tail.find("https://")) else {
            continue;
        };
        let token = tail[idx..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(['.', ',', ';', ')']);
        if url_safe(token) {
            return Some(to_loopback(token));
        }
    }
    asked.then(|| to_loopback(fallback))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi() {
        assert_eq!(strip_ansi("\u{1b}[31mErro\u{1b}[0m ok\r\n"), "Erro ok\r\n".replace('\r', ""));
        assert_eq!(strip_ansi("a\rb"), "a\nb");
        assert_eq!(strip_ansi("\u{1b}]0;titulo\u{7}x"), "x");
    }

    #[test]
    fn url_on_one_line() {
        let t = "warn\nOpen this link in your browser within 60 seconds.\n  http://127.0.0.1:9120/webapp/launch#ticket=HsQPas6jzr78zY5fhUJ39hfPee9YzJoHSMb2xc8ZRxI\n\n";
        assert_eq!(
            extract_ticket_url(t).unwrap(),
            "http://127.0.0.1:9120/webapp/launch#ticket=HsQPas6jzr78zY5fhUJ39hfPee9YzJoHSMb2xc8ZRxI"
        );
    }

    #[test]
    fn url_wrapped() {
        let t = "  http://127.0.0.1:9120/webapp/launch#ticket=HsQPas6jzr78zY5fhUJ39\nhfPee9YzJoHSMb2xc8ZRxI\n\n~ took 3s\n";
        assert_eq!(
            extract_ticket_url(t).unwrap(),
            "http://127.0.0.1:9120/webapp/launch#ticket=HsQPas6jzr78zY5fhUJ39hfPee9YzJoHSMb2xc8ZRxI"
        );
    }

    #[test]
    fn sign_in_with_address() {
        let t = "Plain HTTP on http://100.73.177.125:9120 turns off the microphone.\n\
                 Open the Webapp and sign in with your dashboard account: http://127.0.0.1:9120/\n";
        assert_eq!(
            extract_sign_in_url(t, "http://127.0.0.1:9999/").unwrap(),
            "http://127.0.0.1:9120/"
        );
        assert!(extract_ticket_url(t).is_none());
    }

    #[test]
    fn sign_in_address_goes_to_loopback() {
        let t = "Open the Webapp and sign in with your dashboard account: http://0.0.0.0:9120/webapp.\n";
        assert_eq!(extract_sign_in_url(t, "x").unwrap(), "http://127.0.0.1:9120/webapp");
    }

    #[test]
    fn sign_in_without_address_uses_fallback() {
        let t = "\u{2713} Hermes Webapp renderer is up to date\n\
                 Opened the Webapp in your browser. Sign in with your dashboard account.\n";
        assert_eq!(
            extract_sign_in_url(t, "http://127.0.0.1:9120/").unwrap(),
            "http://127.0.0.1:9120/"
        );
    }

    #[test]
    fn ticket_output_is_not_sign_in() {
        let t = "Open this link in your browser within 60 seconds. It works once and signs the browser in as you, so keep it private:\n  http://127.0.0.1:9120/webapp/launch#ticket=abc\n";
        assert!(extract_sign_in_url(t, "http://127.0.0.1:9120/").is_none());
        assert!(extract_ticket_url(t).is_some());
    }

    #[test]
    fn loopback_rewrite() {
        assert_eq!(to_loopback("http://127.0.0.1:9120/"), "http://127.0.0.1:9120/");
        assert_eq!(to_loopback("http://localhost:9120"), "http://localhost:9120");
        assert_eq!(to_loopback("http://100.73.177.125:9120/a?b#c"), "http://127.0.0.1:9120/a?b#c");
        assert_eq!(to_loopback("http://[::]:9120/"), "http://127.0.0.1:9120/");
        assert_eq!(to_loopback("https://hermes.example.com/"), "https://127.0.0.1/");
    }

    #[test]
    fn no_url() {
        assert!(extract_ticket_url("nada aqui\nhttp://example.com/x").is_none());
    }

    #[test]
    fn decodes_utf16_and_split_utf8() {
        let mut d = Decoder::default();
        let utf16: Vec<u8> = "oi\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(d.push(&utf16), "oi\n");
        let mut d = Decoder::default();
        let b = "ação".as_bytes();
        let a = d.push(&b[..2]); // corta no meio do 'ç'
        let c = d.push(&b[2..]);
        assert_eq!(format!("{a}{c}"), "ação");
    }
}
