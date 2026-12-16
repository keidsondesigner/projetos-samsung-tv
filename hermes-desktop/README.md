# hermes-desktop

App desktop para Windows 11 (Rust + Tauri 2) que, ao ligar o PC, abre uma janela com duas abas:

1. **Servidor** — roda `hermes gateway` no WSL (Debian) e mostra o log (Iniciar / Reiniciar / Parar).
2. **Painel** — roda `hermes webapp --no-open` e abre o painel dentro do próprio app:
   - Webapp só no `127.0.0.1` (padrão do Hermes): captura o link com ticket (vale 60 s, uso único).
   - Webapp aberto para a rede (`hermes webapp --host 0.0.0.0`, para o app do celular pelo Tailscale): o
     Hermes passa a exigir login e não imprime mais link; o app abre a tela de login em `webapp_url`.
     Entre com o usuário e a senha do `hermes webapp password`.

   O login fica salvo entre execuções.

Fechar a janela só esconde (bandeja). **Sair** na bandeja para o servidor.

## Baixar o .exe (GitHub Actions)
Cada push em `hermes-desktop/` gera o `hermes-desktop.exe` em *Actions › Build hermes-desktop (Windows) › Artifacts*,
igual ao `tv-remote`. Coloque o exe onde quiser e abra uma vez: ele se registra para iniciar com o Windows.

## Rodar local
```powershell
cd hermes-desktop\src-tauri
cargo run --release --features custom-protocol
```
Pré-requisitos: os mesmos do `tv-remote`/`dlna-mirror` (Rust + Visual Studio Build Tools com C++). WebView2 já vem no Windows 11.

## Configuração
Na primeira execução é criado `%APPDATA%\br.keidson.hermes-launcher\config.json`:

| Campo | Padrão |
|---|---|
| `distro` | `Debian` (`wsl -l` mostra o nome) |
| `server_command` | `hermes gateway` |
| `webapp_command` | `hermes webapp --no-open` (um `hermes webapp` antigo ganha o `--no-open` sozinho) |
| `webapp_url` | `http://127.0.0.1:9120/` (tela de login quando o comando não imprime o endereço) |
| `auto_start_server` / `auto_start_webapp` | `true` |
| `webapp_delay_ms` | `4000` (espera entre servidor e painel) |
| `open_at_login` | `true` |
| `start_minimized` | `false` (`true` = no boot abre direto na bandeja) |

## Observação sobre o WSL
O WSL desliga a distro quando não há sessão aberta. O processo do servidor mantém a distro viva;
se o servidor estiver parado, o `hermes webapp` pode cair junto.

## Reinício automático do servidor
Se o `hermes gateway` cair, o app reinicia sozinho (espera 3 s, depois 6 s, 12 s... até 60 s).
Zera a contagem quando o servidor fica no ar por 60 s. Depois de `max_restarts` falhas seguidas (padrão 5) ele
para e avisa no log. **Parar** e **Reiniciar** cancelam qualquer reinício agendado. Configurável em
`auto_restart`, `restart_delay_secs` e `max_restarts` no `config.json`.

## Ícone
Gerado por `python tools/make_icons.py [#COR]` a partir de `tools/logo-source.png`
(quadrado de cantos arredondados, traço branco sobre a cor de fundo; padrão azul `#2F6BFF`).
Precisa de Pillow (`pip install pillow`).
