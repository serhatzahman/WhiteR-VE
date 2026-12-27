// Shells, serial consoles, and screens of workloads that run. A session goes on while other views
// are shown.

import { get, guardOf, guarded, session, socket } from '../api.js';
import { button, dot, fill, h, options, segments } from '../dom.js';
import { KINDS } from '../format.js';
import { t } from '../i18n.js';
import { data, workload } from '../store.js';
import { announce, explain } from '../work.js';

/** The server closes connections that send more at once. */
const MOST_BYTES = 60 * 1024;

const choice = { vmid: null, mode: 'terminal', service: '' };
let services = { vmid: null, names: [] };
/** What is connected or was the last. */
let current = null;
let view = null;

const isRunning = (one) => one.status === 'running' || one.status === 'isolated';
const targets = () => (data.workloads ?? []).filter(isRunning).sort((a, b) => a.vmid - b.vmid);

/** Opens a console, which someone else may have to approve, and returns the address for it. */
async function reserve(one, mode, service, size) {
  const path = ['workloads', one.vmid, mode];
  const body = mode === 'terminal' ? { ...size, ...(service ? { service } : {}) } : undefined;
  const asked = (ticket, stop) => announce(`${one.name}: ${t('console-awaits-approval')}`, { tone: 'warn', stop });
  const { ticket } = await guarded(guardOf(one, 'exec'), 'POST', path, body, asked);
  return socket(mode, ticket);
}

async function openTerminal(own, one, service) {
  const [{ Terminal }, { FitAddon }] = await Promise.all([import('../../vendor/xterm/xterm.mjs'), import('../../vendor/xterm/addon-fit.mjs')]);
  const terminal = new Terminal({
    cursorBlink: true,
    fontFamily: 'ui-monospace, "Cascadia Mono", Consolas, Menlo, monospace',
    fontSize: 14,
    scrollback: 5000,
    theme: { background: '#050505', foreground: '#E5E5E5', cursor: '#FAFAFA', selectionBackground: '#3A3A3A' },
  });
  const fit = new FitAddon();
  terminal.loadAddon(fit);
  terminal.open(own.screen);
  fit.fit();
  const url = await reserve(one, 'terminal', service, { cols: terminal.cols, rows: terminal.rows });
  if (own.isOver) {
    terminal.dispose();
    return;
  }
  const connection = new WebSocket(url);
  connection.binaryType = 'arraybuffer';
  const encoder = new TextEncoder();
  const send = (bytes) => {
    for (let at = 0; at < bytes.length && connection.readyState === WebSocket.OPEN; at += MOST_BYTES) {
      connection.send(bytes.subarray(at, at + MOST_BYTES));
    }
  };
  const resize = () => connection.readyState === WebSocket.OPEN && connection.send(JSON.stringify({ cols: terminal.cols, rows: terminal.rows }));
  terminal.onData((text) => send(encoder.encode(text)));
  terminal.onBinary((text) => send(Uint8Array.from(text, (one) => one.charCodeAt(0))));
  terminal.onResize(resize);
  connection.onopen = () => {
    own.report('connected');
    resize();
    terminal.focus();
  };
  connection.onmessage = ({ data: content }) => terminal.write(typeof content === 'string' ? content : new Uint8Array(content));
  connection.onclose = (event) => own.report('ended', event.reason);
  const observer = new ResizeObserver(() => own.screen.clientHeight > 0 && fit.fit());
  observer.observe(own.screen);
  own.focus = () => terminal.focus();
  own.stop = () => {
    observer.disconnect();
    connection.close();
    // What was shown stays until the next console.
    terminal.options.cursorBlink = false;
  };
}

async function openScreen(own, one) {
  const { default: RFB } = await import('../../vendor/novnc/core/rfb.js');
  const url = await reserve(one, 'display');
  if (own.isOver) return;
  const screen = new RFB(own.screen, url, { shared: true });
  screen.scaleViewport = true;
  screen.background = '#050505';
  screen.addEventListener('connect', () => {
    own.report('connected');
    screen.focus();
  });
  screen.addEventListener('disconnect', () => own.report('ended'));
  screen.addEventListener('credentialsrequired', () => screen.disconnect());
  own.focus = () => screen.focus();
  own.controlAltDelete = () => screen.sendCtrlAltDel();
  own.stop = () => screen.disconnect();
}

function connect() {
  const one = workload(choice.vmid);
  if (!one || !isRunning(one)) return;
  current?.end();
  const isScreen = choice.mode === 'display' && one.kind === 'kvm_vm';
  const service = one.kind === 'oci_compose' ? choice.service : '';
  const own = {
    vmid: one.vmid,
    name: `${one.name} (${one.vmid})${service ? ` · ${service}` : ''}`,
    isScreen,
    state: 'connecting',
    detail: '',
    screen: h('div', { class: `console-screen${isScreen ? ' picture' : ''}` }),
    isOver: false,
    stop: () => {},
    focus: () => {},
    report(state, detail = '') {
      if (own.isOver) return;
      own.state = state;
      own.detail = detail;
      if (state === 'ended') own.end();
      view?.update();
    },
    end() {
      if (own.isOver) return;
      own.isOver = true;
      own.state = 'ended';
      own.stop();
    },
  };
  current = own;
  view.update();
  (isScreen ? openScreen(own, one) : openTerminal(own, one, service)).catch((error) => own.report('ended', explain(error)));
}

export function closeAll() {
  current?.end();
  current = null;
}

async function lookForServices(one) {
  if (one?.kind !== 'oci_compose' || services.vmid === one.vmid) return;
  services = { vmid: one.vmid, names: [] };
  const known = await get(['workloads', one.vmid, 'services']).catch(() => []);
  if (services.vmid !== one.vmid) return;
  services.names = known.filter((service) => service.state === 'running').map((service) => service.name);
  if (!services.names.includes(choice.service)) choice.service = services.names[0] ?? '';
  view?.update();
}

function build() {
  const target = h('select', { class: 'scope-select', onchange: () => {
    choice.vmid = Number(target.value);
    view.update();
  } });
  const service = h('select', { class: 'scope-select', 'aria-label': t('web-service'), onchange: () => { choice.service = service.value; } });
  const modes = segments(t('console'), [['terminal', t('console-shell')], ['display', t('console-screen')]], () => choice.mode, (mode) => {
    choice.mode = mode;
    view.update();
  });
  const go = button(t('connect'), connect, { kind: 'btn-main small', symbol: 'terminal' });
  const keys = button('Ctrl+Alt+Del', () => {
    current?.controlAltDelete?.();
    current?.focus();
  }, { symbol: 'keyboard' });
  const wide = button(t('fullscreen-hint'), () => {
    frame.requestFullscreen?.().then(() => current?.focus());
  }, { symbol: 'maximize' });
  const head = h('div', { class: 'with-dot' });
  const leave = button(t('web-disconnect'), () => {
    current?.end();
    view.update();
  });
  const body = h('div', { class: 'console-area' });
  const frame = h('div', { class: 'console-wrap' }, h('div', { class: 'console-head' }, head, h('div', { class: 'line-actions' }, keys, wide, leave)), body);
  const element = h('section', null,
    h('div', { class: 'section-head' }, h('div', { class: 'line-actions' }, h('label', { class: 'scope-field' }, h('span', null, t('workload')), target), service, modes, go)),
    frame, h('p', { class: 'form-hint' }, t('web-console-note')));

  const update = () => {
    const all = targets();
    if (!all.some((one) => one.vmid === choice.vmid)) choice.vmid = all[0]?.vmid ?? null;
    const one = workload(choice.vmid);
    if (document.activeElement !== target) fill(target, options(all.map((known) => [known.vmid, `${known.name} (${known.vmid} · ${KINDS[known.kind]})`]), choice.vmid));
    target.disabled = !all.length;
    lookForServices(one);
    const isStack = one?.kind === 'oci_compose';
    service.hidden = !isStack || !services.names.length;
    if (isStack && document.activeElement !== service) fill(service, options(services.names.map((name) => [name, name]), choice.service));
    modes.hidden = one?.kind !== 'kvm_vm';
    go.disabled = !one || !session.canOperate;

    const isLive = current && !current.isOver;
    keys.hidden = !isLive || !current.isScreen;
    leave.hidden = !isLive;
    wide.hidden = !isLive;
    if (!current) {
      fill(head, dot('muted'), t(all.length ? 'web-console-idle' : 'consoles-empty'));
      fill(body);
      return;
    }
    const tones = { connecting: 'warn', connected: 'ok', ended: 'muted' };
    const texts = { connecting: 'console-connecting', connected: 'connected', ended: 'console-ended' };
    fill(head, dot(tones[current.state]), h('strong', { class: 'mono' }, current.name), h('span', { class: 'quiet' }, [t(texts[current.state]), current.detail].filter(Boolean).join(': ')));
    if (body.firstChild !== current.screen) body.replaceChildren(current.screen);
  };

  view = {
    element,
    update,
    shown(about) {
      if (about?.vmid) {
        choice.vmid = about.vmid;
        if (about.service) choice.service = about.service;
        update();
        // Someone who comes from a workload wants its console right away.
        if (!current || current.isOver || current.vmid !== about.vmid) connect();
      }
      requestAnimationFrame(() => current && !current.isOver && current.focus());
    },
  };
  return view;
}

export default { build, topics: ['workloads'] };
