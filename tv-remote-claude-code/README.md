# tv-remote

Controle remoto da TV Samsung (Tizen 2016+, testado para a AU7700) para Windows 11, em Rust, com a interface desenhada em **tiny-skia** — mesmo design system do `dlna-mirror`.

Usa a mesma API do app SmartThings:

| O quê | Como |
|---|---|
| Teclas, apps, texto | WebSocket `wss://IP:8002/api/v2/channels/samsung.remote.control` (pareamento com token) |
| Nome, MAC, estado | REST `http://IP:8001/api/v2/` |
| Volume exato e mudo | UPnP RenderingControl em `http://IP:9197/dmr` |
| Ligar | Wake-on-LAN (pacote mágico para o MAC da TV) |
| Achar a TV | SSDP (UPnP) |

## Pré-requisitos

Os mesmos do `dlna-mirror` (você já tem): Rust + Visual Studio Build Tools com C++. Nada de OpenSSL: no Windows o TLS usa o SChannel do sistema.

## Rodar

```powershell
cargo run --release                       # abre o controle e acha a TV sozinho
cargo run --release -- --ip 192.168.15.5  # TV por IP
```

O executável fica em `target\release\tv-remote.exe` (sem janela de console). Pode criar um atalho dele na Área de Trabalho.

### Primeira vez

1. A TV mostra **"Permitir que Controle do PC se conecte?"** → aceite com o controle físico. O token fica salvo em `%APPDATA%\tv-remote\config.json` e a TV não pergunta mais.
2. Se recusou sem querer: ícone de **ajustes** (rodapé) › **Parear de novo**.
3. Para **ligar** a TV pelo PC: na TV, `Configurações › Geral › Rede › Configurações avançadas › Ligar com dispositivo móvel` = **Ativado**. O app aprende o MAC da TV na primeira conexão com ela ligada.

## Interface

- **Power** (topo): desliga (KEY_POWER) ou liga (Wake-on-LAN). Dourado = conectado.
- **D-pad + OK**, cantos **Fonte / Menu / Voltar / Início**. Segurar uma seta repete.
- **Mídia**: voltar, play, pausa, avançar.
- **Volume**: número grande e slider com o volume real da TV; − + mostram a barra de volume na TV; **Mudo**. A roda do mouse também muda o volume.
- **Apps**: lista os apps instalados na TV e abre com um clique.
- **Números**: 0–9, CH − / CH +, canal anterior, guia.
- **Teclado**: digite no PC e envie para a busca da TV. Abre sozinho quando a TV pede texto.
- **Mais**: Informações, Ferramentas, Sair do app, Guia, botões coloridos.
- **Relógio** (rodapé): **Automações**.
- **Ajustes** (rodapé): pareamento, MAC, modelo, atalhos, procurar TVs.

### Atalhos do teclado

Setas = navegar · Enter = OK · Backspace = voltar · H = início · + / − = volume · M = mudo · Espaço = play/pausa · 0–9 = números · PgUp/PgDn = canal · S = fonte · I = info · Esc = fechar painel

## Automações (ligar/desligar por dia e hora)

Ícone de **relógio** no rodapé:

- **Ligar a TV** e **Desligar a TV**, cada um com liga/desliga, dias da semana (D S T Q Q S S) e horário (hora e minutos de 5 em 5).
- **Salvar** grava duas tarefas no **Agendador de Tarefas do Windows** (`TV Remote - Ligar` e `TV Remote - Desligar`), que executam `tv-remote.exe --power on|off`. Funciona com o controle fechado.
- O resultado de cada execução fica em `%APPDATA%\tv-remote\automacao.log` e aparece como "Última execução" na tela.

Observações:

- O **PC precisa estar ligado** e com seu usuário logado no horário.
- A tarefa aponta para o caminho atual do `.exe`. Se mover a pasta do projeto, abra Automações e clique em **Salvar** de novo.
- Teste manual: `target\release\tv-remote.exe --power off` / `--power on`.
- Para conferir ou apagar: abra o "Agendador de Tarefas" do Windows e procure por "TV Remote".

## Estrutura

| Arquivo | Responsabilidade |
|---|---|
| `src/tv.rs` | WebSocket TLS da Samsung: pareamento/token, teclas, apps, texto, eventos, REST, Wake-on-LAN |
| `src/upnp.rs` | descoberta SSDP e volume/mudo via RenderingControl |
| `src/automation.rs` | Agendador do Windows (schtasks) e o modo `--power on/off` |
| `src/config.rs` | configuração salva (IP, MAC, token, automações) |
| `src/gui.rs` | interface: D-pad, mídia, volume, blocos, painéis, atalhos |
| `src/draw.rs` | design system em tiny-skia (o mesmo do dlna-mirror + ícones do controle) |
