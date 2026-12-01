// Interface do TV Desktop. Fala com o Rust por invoke() e escuta os eventos
// "estado", "espelho", "previa" e "log".
import { tauri } from './ponte.js';

const { invoke, listen } = tauri;
const $ = (id) => document.getElementById(id);
let E = null; // último estado recebido

// ---------------------------------------------------------------- utilidades
let tToast;
function toast(msg, ruim = false) {
  const t = $('toast');
  t.textContent = msg;
  t.classList.toggle('ruim', ruim);
  t.classList.add('vis');
  clearTimeout(tToast);
  tToast = setTimeout(() => t.classList.remove('vis'), 3200);
}
async function chamar(cmd, args) {
  try { return await invoke(cmd, args); }
  catch (e) { toast(String(e), true); throw e; }
}
const pintarSlider = (el) => el.style.setProperty('--p', `${((el.value - el.min) / (el.max - el.min)) * 100}%`);
const tempo = (s) => { const m = Math.floor(s / 60); return `${m}:${String(s % 60).padStart(2, '0')}`; };

// ---------------------------------------------------------------- navegação
let telaAtual = 'espelhar';
function irPara(tela) {
  telaAtual = tela;
  document.querySelectorAll('.nav').forEach((b) => b.classList.toggle('ativo', b.dataset.tela === tela));
  document.querySelectorAll('.tela').forEach((s) => s.classList.toggle('ativa', s.id === tela));
  if (tela === 'automacoes') carregarAutomacoes();
  if (tela === 'opcoes') carregarOpcoes();
  if (tela === 'registro') carregarRegistro();
}
document.querySelectorAll('.nav').forEach((b) => (b.onclick = () => irPara(b.dataset.tela)));

// ---------------------------------------------------------------- render geral
function render(s) {
  E = s;
  renderLateral(s);
  renderEspelho(s);
  renderTvs(s);
  renderControle(s);
}

function renderLateral(s) {
  const r = s.remoto;
  $('latNome').textContent = r.nome || s.prefs.tv_nome || 'Nenhuma TV';
  const esp = s.espelho.status === 'espelhando';
  $('latStatus').textContent = esp ? 'Espelhando' : r.texto;
  $('latPonto').className = 'ponto ' + (esp || r.conectado ? 'bom' : ['conectando', 'aguardando', 'ligando'].includes(r.status) ? 'meio' : r.status === 'sem_tv' ? '' : 'ruim');
}

function renderEspelho(s) {
  const e = s.espelho;
  const ativo = e.status === 'espelhando';
  const ocupado = e.status === 'iniciando' || e.status === 'parando';
  const bt = $('btEspelhar');
  bt.classList.toggle('ligado', ativo);
  bt.classList.toggle('ocupado', ocupado);
  bt.disabled = ocupado;
  $('selo').textContent = ativo ? 'AO VIVO' : ocupado ? (e.status === 'iniciando' ? 'CONECTANDO' : 'PARANDO') : 'PARADO';
  $('selo').classList.toggle('ao-vivo', ativo);
  const tv = e.tv || s.prefs.tv_nome;
  $('espTitulo').textContent = ativo ? `Espelhando em ${tv || 'TV'}` : ocupado ? (e.status === 'iniciando' ? 'Conectando à TV…' : 'Parando…') : 'Pronto para espelhar';
  $('espSub').textContent = ativo
    ? (e.clientes ? 'A TV está recebendo o vídeo.' : 'Esperando a TV buscar o vídeo — se ela pedir permissão, aceite no controle.')
    : ocupado ? 'Isso leva alguns segundos.' : (tv ? `TV: ${tv}. Clique para começar.` : 'Escolha a TV ao lado e clique no botão.');
  if (!ativo) {
    $('previa').classList.add('oculto');
    $('vazioTv').classList.remove('oculto');
  }
  metricas(e);
  $('espErro').textContent = e.erro || '';
  $('espErro').classList.toggle('oculto', !e.erro);
  preencherStream(s.prefs.stream);
}

function metricas(e) {
  const ativo = e.status === 'espelhando';
  $('mFps').textContent = ativo ? e.fps.toFixed(1) : '—';
  $('mCli').textContent = ativo ? (e.clientes ? 'recebendo' : 'aguardando') : '—';
  $('mTempo').textContent = ativo ? tempo(e.segundos) : '—';
  $('mUrl').textContent = ativo && e.url ? e.url : '—';
}

function renderTvs(s) {
  const el = $('listaTvs');
  const bt = $('btProcurar');
  bt.classList.toggle('girando', s.procurando);
  bt.disabled = s.procurando;
  bt.querySelector('span').textContent = s.procurando ? 'Procurando…' : 'Procurar';
  el.replaceChildren();
  const lista = [...s.tvs];
  if (s.prefs.tv_location && !lista.some((t) => t.location === s.prefs.tv_location)) {
    lista.unshift({ nome: s.prefs.tv_nome || 'TV salva', modelo: '', fabricante: '', ip: s.prefs.tv_ip || '', location: s.prefs.tv_location });
  }
  if (!lista.length) {
    const p = document.createElement('p');
    p.className = 'lista-vazia';
    p.textContent = s.procurando ? 'Procurando TVs na rede…' : 'Nenhuma TV ainda. Ligue a TV e clique em Procurar.';
    el.append(p);
    return;
  }
  for (const t of lista) {
    const b = document.createElement('button');
    b.className = 'item-tv' + (t.location === s.prefs.tv_location ? ' escolhida' : '');
    b.innerHTML = '<i class="radio"></i><div><b></b><span></span></div>';
    b.querySelector('b').textContent = t.nome;
    b.querySelector('span').textContent = [t.fabricante, t.modelo, t.ip].filter(Boolean).join(' · ');
    b.onclick = () => chamar('escolher_tv', { location: t.location }).catch(() => {});
    el.append(b);
  }
}

// ---------------------------------------------------------------- ajustes de vídeo
let editando = false; // não sobrescreve o formulário enquanto o usuário mexe
function preencherStream(st) {
  if (editando) return;
  const res = `${st.width}x${st.height}`;
  if (![...$('sRes').options].some((o) => o.value === res)) $('sRes').add(new Option(`${st.width}×${st.height}`, res));
  $('sRes').value = res;
  $('sFps').value = String(st.fps);
  $('sMbps').value = Math.round(st.bitrate_kbps / 1000);
  $('sMbpsTxt').textContent = `${$('sMbps').value} Mbps`;
  pintarSlider($('sMbps'));
  $('sCursor').checked = st.cursor;
  $('sMonitor').value = st.monitor == null ? '' : String(st.monitor);
  $('aHttp').value = st.http_mode;
  $('aMime').value = st.mime;
  $('aAudio').value = st.audio;
  $('aGop').value = st.gop_secs;
  $('aPorta').value = st.port;
  $('aHost').value = st.host_ip || '';
  $('aPre').value = st.preload_kb;
  $('aTeste').checked = st.test_pattern;
}

function lerStream() {
  const [w, h] = $('sRes').value.split('x').map(Number);
  return {
    ...E.prefs.stream,
    monitor: $('sMonitor').value === '' ? null : Number($('sMonitor').value),
    width: w, height: h,
    fps: Number($('sFps').value),
    bitrate_kbps: Number($('sMbps').value) * 1000,
    cursor: $('sCursor').checked,
    http_mode: $('aHttp').value,
    mime: $('aMime').value,
    audio: $('aAudio').value,
    gop_secs: Number($('aGop').value) || 1,
    port: Number($('aPorta').value) || 8090,
    host_ip: $('aHost').value.trim() || null,
    preload_kb: Number($('aPre').value) || 0,
    test_pattern: $('aTeste').checked,
  };
}

async function salvarStream(stream = lerStream()) {
  editando = false;
  const reiniciou = await chamar('salvar_stream', { stream }).catch(() => null);
  if (reiniciou) toast('Ajustes aplicados — reiniciando o envio.');
  else if (reiniciou === false) toast('Ajustes salvos.');
}

['sRes', 'sFps', 'sMonitor', 'sCursor'].forEach((id) => ($(id).onchange = () => salvarStream()));
$('sMbps').oninput = () => { editando = true; $('sMbpsTxt').textContent = `${$('sMbps').value} Mbps`; pintarSlider($('sMbps')); };
$('sMbps').onchange = () => salvarStream();
$('btLeve').onclick = () => salvarStream({ ...lerStream(), width: 1280, height: 720, fps: 24, bitrate_kbps: 4000 });
$('btSalvarAvancado').onclick = () => salvarStream();

async function carregarMonitores() {
  const ms = await invoke('monitores').catch(() => []);
  const sel = $('sMonitor');
  sel.replaceChildren(new Option('Principal', ''));
  for (const m of ms) sel.add(new Option(`${m.indice + 1}: ${m.nome} ${m.largura}×${m.altura}${m.principal ? ' (principal)' : ''}`, String(m.indice)));
  if (E) sel.value = E.prefs.stream.monitor == null ? '' : String(E.prefs.stream.monitor);
}

// ---------------------------------------------------------------- ações do espelhamento
$('btEspelhar').onclick = () => {
  const ativo = E && E.espelho.status === 'espelhando';
  chamar(ativo ? 'parar_espelho' : 'iniciar_espelho').catch(() => {});
};
$('btProcurar').onclick = () => chamar('procurar_tvs').catch(() => {});
$('formIp').onsubmit = (ev) => {
  ev.preventDefault();
  const ip = $('ipManual').value.trim();
  if (!ip) return;
  chamar('adicionar_tv_ip', { ip }).then(() => { $('ipManual').value = ''; toast('TV adicionada.'); }).catch(() => {});
};
$('btMiracast').onclick = () => invoke('miracast');

// ---------------------------------------------------------------- controle remoto
function renderControle(s) {
  const r = s.remoto;
  $('ctlSub').textContent = [r.nome, r.modelo].filter(Boolean).join(' · ') + (r.nome ? ' — ' : '') + r.texto;
  $('controle').classList.toggle('desconectado', !r.conectado);
  $('btEnergia').classList.toggle('ligado', r.conectado);
  $('btEnergia').classList.toggle('ocupado', r.status === 'ligando' || r.status === 'conectando');
  const aviso = r.status === 'aguardando' ? 'A TV está pedindo permissão: aceite "Controle do PC" com o controle físico.'
    : r.status === 'recusado' ? 'A TV recusou a conexão. Vá em Opções › Parear de novo.'
    : r.status === 'offline' ? `${r.texto}. O botão de energia tenta ligar pela rede (Wake-on-LAN).` : '';
  $('ctlAviso').textContent = aviso;
  $('ctlAviso').classList.toggle('oculto', !aviso);
  if (!arrastandoVol) {
    $('volNum').textContent = r.volume == null ? '—' : r.volume;
    $('volNum').classList.toggle('mudo', !!r.mudo);
    if (r.volume != null) { $('volSlider').value = r.volume; pintarSlider($('volSlider')); }
  }
  $('btMudo').querySelector('span').textContent = r.mudo ? 'Com som' : 'Mudo';
  $('cartaoTexto').classList.toggle('ime', r.ime);
  if (r.ime && telaAtual === 'controle' && document.activeElement !== $('txtTv')) $('txtTv').focus();
  renderApps(r.apps);
  $('oModelo').textContent = r.modelo || '—';
  $('oMac').textContent = r.mac || '—';
  $('oPareado').textContent = r.pareado ? 'sim (token salvo)' : 'não';
}

let appsAssinatura = null;
function renderApps(apps) {
  const sig = apps.map((a) => a.id).join('|');
  if (sig === appsAssinatura) return;
  appsAssinatura = sig;
  const el = $('listaApps');
  el.replaceChildren();
  if (!apps.length) { const p = document.createElement('p'); p.className = 'lista-vazia'; p.textContent = 'Conecte à TV para ver os apps.'; el.append(p); return; }
  for (const a of apps) {
    const b = document.createElement('button');
    b.className = 'app';
    b.textContent = a.nome;
    b.title = a.nome;
    b.onclick = () => chamar('abrir_app', { id: a.id, tipo: a.tipo }).catch(() => {});
    el.append(b);
  }
}

const tecla = (k) => invoke('tecla', { tecla: k }).catch((e) => toast(String(e), true));

// botões com data-k; setas repetem enquanto seguradas (como no tv-remote)
document.querySelectorAll('[data-k]').forEach((b) => {
  if (b.hasAttribute('data-repete')) {
    let t1, t2;
    const parar = () => { clearTimeout(t1); clearInterval(t2); b.classList.remove('apertada'); };
    b.onpointerdown = () => { tecla(b.dataset.k); b.classList.add('apertada'); t1 = setTimeout(() => (t2 = setInterval(() => tecla(b.dataset.k), 140)), 450); };
    b.onpointerup = b.onpointerleave = parar;
  } else {
    b.onclick = () => tecla(b.dataset.k);
  }
});
$('btEnergia').onclick = () => invoke('energia');
$('btApps').onclick = () => invoke('atualizar_apps');
$('btMudo').onclick = () => invoke('mudo', { ligado: !(E && E.remoto.mudo) });

let arrastandoVol = false;
$('volSlider').oninput = () => { arrastandoVol = true; $('volNum').textContent = $('volSlider').value; pintarSlider($('volSlider')); };
$('volSlider').onchange = () => { invoke('volume', { valor: Number($('volSlider').value) }); setTimeout(() => (arrastandoVol = false), 1500); };

$('formTexto').onsubmit = async (ev) => {
  ev.preventDefault();
  const t = $('txtTv').value;
  if (!t) return;
  await chamar('texto', { texto: t }).catch(() => {});
  await chamar('texto_fim').catch(() => {});
  $('txtTv').value = '';
};

const ATALHOS = {
  ArrowUp: 'KEY_UP', ArrowDown: 'KEY_DOWN', ArrowLeft: 'KEY_LEFT', ArrowRight: 'KEY_RIGHT', Enter: 'KEY_ENTER',
  Backspace: 'KEY_RETURN', h: 'KEY_HOME', H: 'KEY_HOME', '+': 'KEY_VOLUP', '=': 'KEY_VOLUP', '-': 'KEY_VOLDOWN',
  m: 'KEY_MUTE', M: 'KEY_MUTE', ' ': 'KEY_PLAY', PageUp: 'KEY_CHUP', PageDown: 'KEY_CHDOWN', s: 'KEY_SOURCE', S: 'KEY_SOURCE', i: 'KEY_INFO', I: 'KEY_INFO',
};
document.addEventListener('keydown', (ev) => {
  if (telaAtual !== 'controle' || ev.target.matches('input, select') || ev.ctrlKey || ev.altKey) return;
  const k = /^[0-9]$/.test(ev.key) ? `KEY_${ev.key}` : ATALHOS[ev.key];
  if (!k) return;
  ev.preventDefault();
  tecla(k);
  const b = document.querySelector(`[data-k="${k}"]`);
  if (b) { b.classList.add('apertada'); setTimeout(() => b.classList.remove('apertada'), 140); }
});

// ---------------------------------------------------------------- automações
const LETRAS = ['D', 'S', 'T', 'Q', 'Q', 'S', 'S'];
const NOMES = ['domingo', 'segunda', 'terça', 'quarta', 'quinta', 'sexta', 'sábado'];
function montarDias(card) {
  const el = card.querySelector('.dias');
  LETRAS.forEach((l, i) => {
    const b = document.createElement('button');
    b.className = 'dia';
    b.textContent = l;
    b.title = NOMES[i];
    b.onclick = () => b.classList.toggle('on');
    el.append(b);
  });
  const chk = card.querySelector('.aEnabled');
  chk.onchange = () => card.classList.toggle('desligada', !chk.checked);
}
const cards = { ligar: $('autoLigar'), desligar: $('autoDesligar') };
Object.values(cards).forEach(montarDias);

function preencherAuto(card, s) {
  card.querySelector('.aEnabled').checked = s.enabled;
  card.classList.toggle('desligada', !s.enabled);
  card.querySelectorAll('.dia').forEach((b, i) => b.classList.toggle('on', s.days[i]));
  card.querySelector('.aHora').value = `${String(s.hour).padStart(2, '0')}:${String(s.minute).padStart(2, '0')}`;
}
function lerAuto(card) {
  const [h, m] = (card.querySelector('.aHora').value || '00:00').split(':').map(Number);
  return { enabled: card.querySelector('.aEnabled').checked, days: [...card.querySelectorAll('.dia')].map((b) => b.classList.contains('on')), hour: h, minute: m };
}
async function carregarAutomacoes() {
  const a = await invoke('automacoes').catch(() => null);
  if (!a) return;
  preencherAuto(cards.ligar, a.ligar);
  preencherAuto(cards.desligar, a.desligar);
  $('autoUltima').textContent = `Última execução: ${a.ultima || '—'}`;
}
$('btSalvarAuto').onclick = async () => {
  const bt = $('btSalvarAuto');
  bt.disabled = true;
  try {
    const msg = await chamar('salvar_automacoes', { ligar: lerAuto(cards.ligar), desligar: lerAuto(cards.desligar) });
    $('autoMsg').textContent = msg;
    toast(msg);
  } catch (e) { $('autoMsg').textContent = String(e); }
  finally { bt.disabled = false; }
};

// ---------------------------------------------------------------- opções
async function carregarOpcoes() {
  const o = await invoke('opcoes_app').catch(() => null);
  if (!o) return;
  $('oAuto').checked = o.iniciar_com_windows;
  $('oBandeja').checked = o.fechar_para_bandeja;
}
$('btSalvarApp').onclick = () => chamar('salvar_opcoes_app', { opcoes: { iniciar_com_windows: $('oAuto').checked, fechar_para_bandeja: $('oBandeja').checked } }).then(() => toast('Opções salvas.')).catch(() => {});
$('btDados').onclick = () => invoke('abrir_pasta_dados');
$('btParear').onclick = () => invoke('parear').then(() => toast('Aceite o pedido de permissão na TV.'));

// ---------------------------------------------------------------- registro
async function carregarRegistro() {
  const linhas = await invoke('registro').catch(() => []);
  $('log').textContent = linhas.join('\n');
  $('log').scrollTop = $('log').scrollHeight;
}

// ---------------------------------------------------------------- eventos do Rust
listen('estado', (ev) => render(ev.payload));
listen('espelho', (ev) => { if (E) { E.espelho = ev.payload; metricas(ev.payload); renderLateral(E); } });
listen('previa', (ev) => {
  if (!E || E.espelho.status !== 'espelhando') return;
  $('previa').src = ev.payload;
  $('previa').classList.remove('oculto');
  $('vazioTv').classList.add('oculto');
});
listen('log', (ev) => {
  const pre = $('log');
  const fim = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 20;
  pre.textContent += (pre.textContent ? '\n' : '') + ev.payload;
  if (fim) pre.scrollTop = pre.scrollHeight;
});

// ---------------------------------------------------------------- início
(async () => {
  render(await invoke('estado'));
  await carregarMonitores();
  if (!E.prefs.tv_location) invoke('procurar_tvs').catch(() => {}); // primeira vez: já procura
  const qs = new URLSearchParams(location.search).get('tela');
  if (qs) irPara(qs);
})();
