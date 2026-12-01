// Ponte com o Rust. Dentro do app usa a API do Tauri; aberto num navegador comum
// (ex.: `npx serve ui` para mexer no visual) usa dados de exemplo.

function simulado() {
  const ouvintes = {};
  const st = {
    prefs: {
      tv_location: 'http://192.168.15.5:9197/dmr', tv_nome: '[TV] Samsung AU7700 70', tv_ip: '192.168.15.5', fechar_para_bandeja: true,
      stream: { monitor: null, width: 1920, height: 1080, fps: 30, bitrate_kbps: 8000, gop_secs: 1, cursor: true, audio: 'aac', http_mode: 'close', mime: 'video/mpeg', port: 8090, host_ip: null, preload_kb: 0, test_pattern: false },
    },
    tvs: [
      { nome: '[TV] Samsung AU7700 70', modelo: 'UN70AU7700', fabricante: 'Samsung Electronics', ip: '192.168.15.5', location: 'http://192.168.15.5:9197/dmr' },
      { nome: 'Quarto', modelo: 'UN43T5300', fabricante: 'Samsung Electronics', ip: '192.168.15.9', location: 'http://192.168.15.9:9197/dmr' },
    ],
    procurando: false,
    espelho: { status: 'parado', erro: null, url: null, tv: null, fps: 0, clientes: 0, segundos: 0 },
    remoto: {
      status: 'conectado', texto: 'Conectado', conectado: true, nome: '[TV] Samsung AU7700 70', modelo: 'UN70AU7700', mac: '64:1C:AE:00:00:00', pareado: true, volume: 18, mudo: false, ime: false, aviso: null,
      apps: ['Netflix', 'YouTube', 'Prime Video', 'Disney+', 'Globoplay', 'Spotify', 'Max', 'Navegador'].map((n, i) => ({ id: String(i), nome: n, tipo: 2 })),
    },
  };
  const q = new URLSearchParams(location.search);
  if (q.get('esp')) Object.assign(st.espelho, { status: 'espelhando', url: 'http://192.168.15.2:8090/screen.ts', tv: st.prefs.tv_nome, fps: 29.8, clientes: 1, segundos: 754 });
  const emit = (ev, payload) => (ouvintes[ev] || []).forEach((f) => f({ payload }));
  const cmds = {
    estado: () => st,
    monitores: () => [{ indice: 0, nome: 'DISPLAY1', largura: 2560, altura: 1440, principal: true }, { indice: 1, nome: 'DISPLAY2', largura: 1920, altura: 1080, principal: false }],
    registro: () => ['[01/12 14:02:11] TV Desktop 0.1.0 iniciado', '[01/12 14:02:12] Controle: Conectado'],
    automacoes: () => ({ ligar: { enabled: true, days: [false, true, true, true, true, true, false], hour: 7, minute: 0 }, desligar: { enabled: false, days: [true, true, true, true, true, true, true], hour: 23, minute: 30 }, ultima: '01/12 07:00 ligar: ligada (Wake-on-LAN)' }),
    opcoes_app: () => ({ iniciar_com_windows: true, fechar_para_bandeja: true }),
    iniciar_espelho: () => { Object.assign(st.espelho, { status: 'espelhando', url: 'http://192.168.15.2:8090/screen.ts', tv: st.prefs.tv_nome, fps: 30, clientes: 1 }); emit('estado', st); },
    parar_espelho: () => { st.espelho.status = 'parado'; emit('estado', st); },
    salvar_stream: ({ stream }) => { st.prefs.stream = stream; return false; },
  };
  return {
    invoke: async (cmd, args) => (cmds[cmd] ? cmds[cmd](args || {}) : null),
    listen: async (ev, f) => { (ouvintes[ev] = ouvintes[ev] || []).push(f); },
  };
}

export const tauri = window.__TAURI__
  ? { invoke: window.__TAURI__.core.invoke, listen: window.__TAURI__.event.listen }
  : simulado();
