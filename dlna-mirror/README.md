# dlna-mirror

Espelha a tela do Windows 11 numa TV Samsung (testado para a linha AU7700) via **DLNA/UPnP**, 100% em Rust.

```
xcap (captura) → tiny-skia (escala/letterbox + cursor) → OpenH264 (H.264)
   → MPEG-TS (muxer próprio) → HTTP com cabeçalhos DLNA  ←── TV busca o vídeo
SSDP (descobre a TV) + SOAP AVTransport (SetAVTransportURI / Play / Stop) ──→ TV
```

## Pré-requisitos (Windows)

1. **Rust** com toolchain MSVC: <https://rustup.rs> (padrão do instalador).
2. **Visual Studio Build Tools** com a carga *"Desenvolvimento para desktop com C++"* — o OpenH264 é compilado a partir do fonte C++ na primeira build (leva 1–2 min).
3. PC e TV na **mesma rede** (o PC pode estar no cabo e a TV no Wi-Fi do mesmo roteador).

## Uso

```powershell
cargo run --release                             # abre a interface
cargo run --release -- --list                   # lista monitores e TVs encontradas
cargo run --release -- --cli                    # modo terminal (acha a Samsung e começa a espelhar)
cargo run --release -- --cli --tv 192.168.0.20  # terminal, TV por IP (ou --tv AU7700, por nome)
```

### Interface

Desenhada inteira com tiny-skia (janela via winit + softbuffer, texto com fontdue usando a Segoe UI do Windows):

- **Botão liga/desliga** (canto superior): começa/para de espelhar. Ao parar, a TV recebe *Stop*.
- **Nome da TV**: clique para alternar entre TVs (ou procurar de novo, se nenhuma foi achada).
- **Ilustração da TV**: mostra uma miniatura ao vivo do que está sendo enviado.
- **Mbps + slider / − +**: qualidade (bitrate). **Modo leve**: 720p, 24 fps, 4 Mbps.
- **Blocos**: Monitor, Resolução, FPS (menus) e Cursor (liga/desliga).
- **Ícone de ajustes** (rodapé): entrega HTTP, tipo MIME, padrão de teste, áudio silencioso, procurar TVs.

Mudar qualquer ajuste durante a transmissão reinicia o envio automaticamente (a TV leva alguns segundos para voltar).

Na primeira vez:

- O **Firewall do Windows** vai perguntar: libere em **Redes privadas** (a TV precisa acessar a porta 8090 do PC).
- A **TV pode mostrar um aviso** pedindo para permitir o dispositivo: aceite no controle. Se nada aparecer, veja em *Configurações › Geral › Gerenciador de Dispositivos Externos › Gerenciador de Conexão de Dispositivos* (Notificação de acesso / Lista de dispositivos).

No modo terminal, Ctrl+C para parar (o programa manda *Stop* para a TV).

## Opções principais

| Opção | Padrão | Para quê |
|---|---|---|
| `--tv <IP ou nome>` | primeira Samsung | escolher a TV |
| `--monitor <n>` | principal | qual monitor capturar (`--list`) |
| `--width / --height` | 1920×1080 | resolução enviada (letterbox automático) |
| `--fps` | 30 | quadros por segundo |
| `--bitrate` | 8000 | kbps; no Wi-Fi fraco use 4000 |
| `--gop` | 1 | segundos entre keyframes |
| `--no-cursor` | — | não desenhar o mouse |
| `--test-pattern` | — | envia um padrão animado (testa a TV sem capturar a tela) |
| `--serve-only` | — | só o servidor; abra a URL no VLC |
| `--record arquivo.ts` | — | grava o que está sendo enviado |
| `--mime` / `--http-mode` | `video/mpeg` / `close` | ajustes de compatibilidade |

## Se a TV não tocar

1. Teste no PC: `cargo run --release -- --cli --serve-only --test-pattern` e abra a URL mostrada no VLC. Se tocar no VLC, o vídeo está bom e o problema é aceitação da TV.
2. Ligue o padrão de teste (ícone de ajustes, ou `--cli --test-pattern`) contra a TV para isolar a captura.
3. Teste combinações: `--mime video/mp2t`, `--http-mode chunked` ou `--http-mode length`.
4. A TV não aparece no `--list`? Adaptadores virtuais (WSL/Hyper-V/VPN) podem "engolir" o multicast; use `--tv <IP da TV>` (cai direto em `http://IP:9197/dmr`) e, se o IP do PC for detectado errado, `--host-ip <IP do PC>`.
5. `--cli --test-pattern --serve-only --record teste.ts --duration 10` e copie o arquivo para um pendrive: se a TV abrir pelo USB, o formato está aceito.
6. `--play-file teste.ts` manda um arquivo comum (com tamanho e seek) para a TV: se tocar assim mas o espelhamento não, o problema é a entrega ao vivo.

## Limitações honestas

- **Latência.** DLNA foi feito para tocar mídia, não para espelhar: o player da TV sempre monta um buffer próprio (alguns segundos) que o programa não controla. Do lado do PC o atraso já é mínimo (fila de 1 quadro, 100 ms de folga no relógio do TS, no máximo ~1 s de fila por cliente). Para tentar reduzir o buffer da TV existe a **Pré-carga (experimental)** no painel Avançado (`--preload-kb 1024`): logo após o primeiro quadro o programa envia pacotes nulos que enchem o buffer da TV sem conter vídeo. Pode ajudar ou não, dependendo de como a TV mede o buffer. Para espelhamento realmente em tempo real, use o **Miracast** nativo (botão no painel Avançado, ou `Win + K`), que a AU7700 aceita.
- **Sem som do PC**: o fluxo leva uma faixa de áudio *silenciosa* só porque a Samsung recusa vídeo sem áudio (`--audio aac|ac3|none`, ou no painel Avançado).
- Codificação por software (OpenH264): em 1080p30 use uma CPU razoável; se o log mostrar menos fps que o pedido, baixe para `--width 1280 --height 720`.

## Estrutura

| Arquivo | Responsabilidade |
|---|---|
| `src/capture.rs` | captura do monitor (xcap) e cursor |
| `src/compose.rs` | tiny-skia: escala, letterbox, seta do mouse, padrão de teste |
| `src/encoder.rs` | OpenH264 → H.264 Annex B (+ AUD) |
| `src/sps.rs` | reescreve o SPS para declarar a taxa de quadros (o OpenH264 não declara) |
| `src/ts.rs` | muxer MPEG-TS (PAT/PMT/SDT/PES/PCR, CRC32) + áudio silencioso AAC/AC-3 |
| `src/server.rs` | HTTP de streaming com cabeçalhos DLNA, distribuição por keyframe |
| `src/dlna.rs` | SSDP, descrição do dispositivo, SOAP AVTransport |
| `src/win.rs` | Win32: DPI awareness e posição do cursor |
| `src/session.rs` | uma transmissão completa que liga/desliga (usada pela interface e pelo terminal) |
| `src/gui/mod.rs` | interface: estado, layout, menus, painel, eventos da janela |
| `src/gui/draw.rs` | primitivas tiny-skia: cards, gradientes, sombras, texto, ícones vetoriais |
