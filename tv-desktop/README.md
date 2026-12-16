# tv-desktop

App desktop para Windows 11 que junta o **dlna-mirror** (espelhar a tela na TV) e o **tv-remote**
(controle remoto + automações) num só lugar, com a estrutura de app de bandeja do TeleDisco:
janela com menu lateral, ícone na bandeja, início com o Windows e registro.

Feito em **Tauri 2**: interface em HTML/CSS/JS (pasta `ui/`), motor em Rust.
O motor **não é copiado**: `src-tauri/src/main.rs` aponta via `#[path]` para os arquivos de
`../dlna-mirror/src` e `../tv-remote-claude-code/src`. Corrigiu lá, corrigiu aqui.

```
ui/ (HTML)  ──invoke──▶  src-tauri/src/{app,espelho,controle}.rs  ──▶  dlna-mirror: Session (captura → H.264 → TS → HTTP → TV)
            ◀─eventos──                                            ──▶  tv-remote:   tv::spawn (WebSocket), upnp::spawn_audio, automation
```

## Telas

| Tela | O que faz |
|---|---|
| **Espelhar** | escolhe a TV (procura SSDP ou IP manual), botão liga/desliga, miniatura ao vivo, FPS, tempo, monitor, resolução, FPS, qualidade, cursor, modo leve, atalho para o Miracast |
| **Controle** | D-pad, OK, Fonte/Menu/Início/Voltar, mídia, números, CH, botões coloridos, volume real (UPnP) e mudo, apps instalados, teclado para a busca da TV, atalhos do teclado do PC |
| **Automações** | ligar/desligar por dia e hora (Agendador de Tarefas do Windows, executa `tv-desktop.exe --power on/off`) |
| **Opções** | iniciar com o Windows, fechar para a bandeja, parear de novo, ajustes avançados do envio (HTTP, MIME, áudio, GOP, porta, IP do PC, pré-carga, padrão de teste) |
| **Registro** | histórico do que aconteceu (também em `%APPDATA%\tv-desktop\registro.log`) |

Bandeja: abrir, espelhar/parar, ligar/desligar a TV, sair. Sair sempre manda *Stop* para a TV.

## Rodar e gerar o instalador

Pré-requisitos: os mesmos do dlna-mirror (Rust MSVC + Build Tools C++) e **Node 20+** (só para a CLI do Tauri).
O WebView2 já vem no Windows 11.

```powershell
cd tv-desktop
npx @tauri-apps/cli@2 dev                     # abre em modo desenvolvimento
npx @tauri-apps/cli@2 build --bundles nsis    # gera src-tauri\target\release\bundle\nsis\TV Desktop_0.1.0_x64-setup.exe
```

Ou deixe o GitHub fazer: o workflow `.github/workflows/tv-desktop.yml` compila no `windows-latest` e
publica o instalador como artefato a cada push que mexer em `tv-desktop/`, `dlna-mirror/src` ou `tv-remote-claude-code/src`.

Para mexer só no visual sem compilar: `npx serve ui` e abra no navegador (usa dados de exemplo de `ui/ponte.js`;
`?esp=1` simula espelhando, `?tela=controle` abre direto numa tela).

## Dados

- `%APPDATA%\tv-desktop\config.json` — TV escolhida, ajustes de vídeo, opções do app.
- `%APPDATA%\tv-remote\config.json` — IP, MAC e **token de pareamento**, compartilhado com o `tv-remote.exe`
  (se você já pareou o tv-remote, o tv-desktop já entra conectado).

## Observações

- As automações usam os mesmos nomes de tarefa do tv-remote (`TV Remote - Ligar/Desligar`): salvar num app
  substitui o agendamento do outro (a tarefa passa a chamar o .exe de quem salvou por último).
- Firewall: na primeira transmissão, libere o app em **Redes privadas** (a TV busca o vídeo na porta 8090).
- As limitações do DLNA continuam as do dlna-mirror (alguns segundos de atraso do player da TV; para tempo real, Miracast).
