const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const MAX_LOG = 200000;
const log = $('log');

function selectTab(name) {
  document.querySelectorAll('.tab').forEach((b) => b.classList.toggle('active', b.dataset.tab === name));
  $('actions-server').classList.toggle('hidden', name !== 'server');
  $('actions-panel').classList.toggle('hidden', name !== 'panel');
  invoke('select_tab', { tab: name });
}
document.querySelectorAll('.tab').forEach((b) => b.addEventListener('click', () => selectTab(b.dataset.tab)));

function append(text) {
  const stick = log.scrollTop + log.clientHeight >= log.scrollHeight - 40;
  log.textContent += text;
  if (log.textContent.length > MAX_LOG) log.textContent = log.textContent.slice(-MAX_LOG);
  if (stick) log.scrollTop = log.scrollHeight;
}
const dot = (id, cls) => { $(id).className = 'dot ' + cls; };

listen('log', (e) => append(e.payload));
listen('server-status', (e) => dot('dot-server', e.payload === 'running' ? 'ok' : e.payload === 'restarting' ? 'wait' : 'err'));
listen('panel-status', (e) => {
  const s = e.payload;
  dot('dot-panel', s === 'ready' ? 'ok' : s === 'starting' ? 'wait' : 'err');
  if (s === 'failed') selectTab('server'); // mostra o log com o motivo
});

$('btn-start').onclick = () => invoke('server_start');
$('btn-stop').onclick = () => invoke('server_stop');
$('btn-restart').onclick = () => invoke('server_restart');
$('btn-reload').onclick = () => invoke('panel_reload');
