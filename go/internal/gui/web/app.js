let currentPath = null;
let pollTimer = null;

async function api(path, body) {
  const opts = body !== undefined
    ? { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }
    : {};
  const res = await fetch(path, opts);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || res.statusText);
  return data;
}

function toast(msg) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.classList.remove('hidden');
  clearTimeout(t._h);
  t._h = setTimeout(() => t.classList.add('hidden'), 4000);
}

function esc(s) {
  return (s || '').replace(/[&<>"']/g, c =>
    ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function statusDot(s) {
  const known = ['running', 'failed', 'restarting'];
  return `<span class="dot ${known.includes(s) ? s : ''}"></span>${esc(s)}`;
}

function goHome() {
  cleanupTerm();
  document.getElementById('main').classList.remove('term-mode');
  currentPath = null;
  clearInterval(pollTimer);
  renderHome();
}

function cleanupTerm() {
  window.removeEventListener('resize', fitTerm);
  if (termWS) { try { termWS.close(); } catch (_) {} termWS = null; }
  if (term) { try { term.dispose(); } catch (_) {} term = null; }
}

async function renderHome() {
  currentPath = null;
  clearInterval(pollTimer);
  const rec = await api('/api/recents');
  const m = document.getElementById('main');
  let cards;
  if (!rec.projects.length) {
    cards = `<div class="empty"><div class="big">Пока нет проектов</div>
      Нажмите «Открыть проект…» и выберите папку с <code>.protoagent</code><br>
      (или любую папку — предложим инициализировать)</div>`;
  } else {
    cards = `<div class="cards">` + rec.projects.map(p => `
      <div class="card" onclick="openProject(${JSON.stringify(p.path).replace(/"/g, '&quot;')})">
        <div class="name">${esc(p.name)}</div>
        <div class="desc">${esc(p.description)}</div>
        <div class="path">${esc(p.path)}</div>
      </div>`).join('') + `</div>`;
  }
  m.innerHTML = `<h2 class="section">Недавние проекты</h2>${cards}`;
}

async function openProject(path) {
  try {
    const state = await api('/api/open', { path });
    renderProject(state);
  } catch (e) {
    if ((e.message || '').includes('no .protoagent')) {
      showInitModal(path);
    } else {
      toast(e.message);
    }
  }
}

function renderProject(state) {
  currentPath = state.path;
  const p = state.project || { name: 'Проект' };
  const assignments = state.assignments || [];
  const m = document.getElementById('main');
  clearInterval(pollTimer);
  pollTimer = setInterval(pollState, 2000);

  const rows = assignments.map(a => `
    <tr class="assign-row" onclick="openTerminal('${esc(a.name)}')">
      <td>${statusDot(a.daemon_status || a.status)}</td>
      <td><b>${esc(a.name)}</b></td>
      <td>${esc(a.agent)}</td>
      <td class="mono">${esc((a.agent_session_id || '-').slice(0, 18))}</td>
      <td class="mono">${esc((a.updated_at || '').replace('T', ' ').slice(0, 16))}</td>
      <td class="actions">
        <button class="btn small" onclick="event.stopPropagation();openTerminal('${esc(a.name)}')">Терминал</button>
        <button class="btn small" title="Отдельное окно терминала" onclick="event.stopPropagation();openAssignment('${esc(a.name)}')">⧉ Окно</button>
        <button class="btn small danger" onclick="event.stopPropagation();stopAssignment('${esc(a.name)}')">Стоп</button>
        <button class="btn small danger" onclick="event.stopPropagation();deleteAssignment('${esc(a.name)}')">Удалить</button>
      </td>
    </tr>`).join('');

  const table = assignments.length
    ? `<table>
        <tr><th>Статус</th><th>Имя</th><th>Агент</th><th>Сессия</th><th>Обновлено</th><th></th></tr>
        ${rows}
      </table>`
    : `<div class="empty"><div class="big">Нет заданий</div>Создайте первое задание для этого проекта</div>`;

  m.innerHTML = `
    <div class="crumbs"><span class="back" onclick="goHome()">← Проекты</span></div>
    <div class="proj-head">
      <div class="proj-title">
        <h1>${esc(p.name)}</h1>
        <div class="pdesc">${esc(p.description)}</div>
        <div class="ppath">${esc(state.path)}</div>
      </div>
      <button class="btn primary" onclick="showCreateModal()">+ Новое задание</button>
    </div>
    ${table}`;
}

async function pollState() {
  if (!currentPath) return;
  try {
    const state = await api(`/api/state?path=${encodeURIComponent(currentPath)}`);
    if (document.getElementById('term-wrap')) return;
    renderProject(state);
  } catch (e) { /* transient */ }
}

let term = null;
let termFit = null;
let termWS = null;

function openTerminal(name) {
  clearInterval(pollTimer);
  const m = document.getElementById('main');
  m.classList.add('term-mode');
  m.innerHTML = `
    <div class="crumbs">
      <span class="back" onclick="backToProject()">← Назад к проекту</span>
      <span class="term-title">${esc(name)}</span>
      <span class="term-status" id="term-status">подключение…</span>
    </div>
    <div id="term-wrap"></div>`;

  term = new window.Terminal({
    cursorBlink: true,
    fontSize: 14,
    fontFamily: '"JetBrains Mono", "Fira Mono", monospace',
    theme: { background: '#101018', foreground: '#c8caf5' },
  });
  termFit = new window.FitAddon.FitAddon();
  term.loadAddon(termFit);
  term.open(document.getElementById('term-wrap'));
  fitTerm();

  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  termWS = new WebSocket(`${proto}://${location.host}/api/ws?path=${encodeURIComponent(currentPath)}&name=${encodeURIComponent(name)}`);
  termWS.binaryType = 'arraybuffer';

  termWS.onopen = () => {
    setStatus('подключено', 'var(--green)');
    fitTerm();
    sendResize();
    term.focus();
  };
  termWS.onmessage = (e) => {
    if (e.data instanceof ArrayBuffer) {
      term.write(new Uint8Array(e.data));
      return;
    }
    try {
      const msg = JSON.parse(e.data);
      if (msg.type === 'tail_end') {
        term.reset();
        forceRedraw();
      } else if (msg.type === 'status') {
        if (msg.status === 'running') setStatus('сессия завершилась', 'var(--dim)');
        else setStatus('сессия: ' + msg.status + (msg.code ? ' (код ' + msg.code + ')' : ''), 'var(--red)');
      } else if (msg.type === 'error') {
        setStatus('ошибка: ' + msg.message, 'var(--red)');
      }
    } catch (_) {}
  };
  termWS.onclose = () => setStatus('отсоединено (сессия продолжает работать в фоне)', 'var(--dim)');
  termWS.onerror = () => setStatus('ошибка соединения', 'var(--red)');

  term.onData((d) => {
    if (termWS && termWS.readyState === WebSocket.OPEN) {
      termWS.send(new TextEncoder().encode(d));
    }
  });
  window.addEventListener('resize', fitTerm);
}

function forceRedraw() {
  if (!term || !termWS || termWS.readyState !== WebSocket.OPEN) return;
  termWS.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: Math.max(2, term.rows - 1) }));
  setTimeout(() => {
    fitTerm();
    sendResize();
    term.focus();
  }, 120);
}

function fitTerm() {
  if (termFit && document.getElementById('term-wrap')) {
    try { termFit.fit(); } catch (_) {}
    sendResize();
  }
}

function sendResize() {
  if (termWS && termWS.readyState === WebSocket.OPEN && term) {
    termWS.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }));
  }
}

function setStatus(text, color) {
  const el = document.getElementById('term-status');
  if (el) { el.textContent = text; el.style.color = color; }
}

function backToProject() {
  cleanupTerm();
  document.getElementById('main').classList.remove('term-mode');
  if (currentPath) pollState();
}

async function openAssignment(name) {
  try {
    await api('/api/assignments/open', { path: currentPath, name });
    toast('Открыто в новом окне терминала');
  } catch (e) { toast(e.message); }
}

async function stopAssignment(name) {
  try { await api('/api/assignments/stop', { path: currentPath, name }); pollState(); }
  catch (e) { toast(e.message); }
}

async function deleteAssignment(name) {
  if (!confirm(`Удалить задание «${name}»?`)) return;
  try { await api('/api/assignments/delete', { path: currentPath, name }); pollState(); }
  catch (e) { toast(e.message); }
}

async function pickProject() {
  const btn = document.querySelector('header .btn.primary');
  btn.disabled = true;
  const old = btn.textContent;
  btn.textContent = 'Выберите папку в диалоге…';
  toast('Открываю диалог выбора папки — если его не видно, проверьте панель задач (Alt-Tab)');
  try {
    const r = await api('/api/pick', {});
    if (!r.path) return;
    openProject(r.path);
  } catch (e) {
    toast(e.message);
  } finally {
    btn.disabled = false;
    btn.textContent = old;
  }
}

function closeModal(e) {
  if (e && e.target !== document.getElementById('modal-backdrop')) return;
  document.getElementById('modal-backdrop').classList.add('hidden');
}

function showModal(html) {
  document.getElementById('modal').innerHTML = html;
  document.getElementById('modal-backdrop').classList.remove('hidden');
}

let createAgent = 'claude';

function showCreateModal() {
  createAgent = 'claude';
  showModal(`
    <h3>Новое задание</h3>
    <label>Имя</label>
    <input id="f-name" placeholder="fix-api" autofocus>
    <label>Агент</label>
    <div class="agent-select">
      <button class="btn active" id="ag-claude" onclick="setAgent('claude')">claude</button>
      <button class="btn" id="ag-opencode" onclick="setAgent('opencode')">opencode</button>
    </div>
    <div class="row-end">
      <button class="btn" onclick="closeModal()">Отмена</button>
      <button class="btn primary" onclick="doCreate()">Создать и открыть</button>
    </div>`);
  document.getElementById('f-name').focus();
}

function setAgent(a) {
  createAgent = a;
  document.getElementById('ag-claude').classList.toggle('active', a === 'claude');
  document.getElementById('ag-opencode').classList.toggle('active', a === 'opencode');
}

async function doCreate() {
  const name = document.getElementById('f-name').value.trim();
  if (!name) return toast('Введите имя');
  try {
    await api('/api/assignments/create', { path: currentPath, name, agent: createAgent });
    document.getElementById('modal-backdrop').classList.add('hidden');
    await pollState();
    openTerminal(name);
  } catch (e) { toast(e.message); }
}

function showInitModal(path) {
  const base = path.split('/').filter(Boolean).pop();
  showModal(`
    <h3>Создать проект в этой папке</h3>
    <div style="color:var(--dim);font-size:12px">В папке нет <code>.protoagent</code> — создадим настройки проекта и сможем открывать её отсюда.</div>
    <label>Папка</label>
    <input value="${esc(path)}" disabled>
    <label>Имя проекта</label>
    <input id="i-name" value="${esc(base)}">
    <label>Описание</label>
    <textarea id="i-desc" rows="2"></textarea>
    <div class="row-end">
      <button class="btn" onclick="closeModal()">Отмена</button>
      <button class="btn primary" onclick="doInit('${esc(path).replace(/'/g, "\\'")}')">Создать проект</button>
    </div>`);
  document.getElementById('i-name').focus();
}

async function doInit(path) {
  try {
    await api('/api/init', {
      path,
      name: document.getElementById('i-name').value.trim(),
      description: document.getElementById('i-desc').value.trim(),
    });
    document.getElementById('modal-backdrop').classList.add('hidden');
    openProject(path);
  } catch (e) { toast(e.message); }
}

renderHome();
