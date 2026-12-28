// The shell or the screen of a workload that runs. A session goes on while other pages are shown.

import { get, guardOf, guarded, session, socket } from '../api.js';
import { button, fill, h, options, segments, state, sync } from '../dom.js';
import { t } from '../i18n.js';
import { announce, explain } from '../work.js';
import { isRunning } from '../workload.js';

/** The server closes connections that send more at once. */
const MOST_BYTES = 60 * 1024;

const choice = { mode: 'terminal', service: '' };
let services = { vmid: null, names: [] };
/** What is connected or was the last. */
let current = null;
let view = null;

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

function connect(one) {
  if (!isRunning(one)) return;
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
  view?.update();
  (isScreen ? openScreen(own, one) : openTerminal(own, one, service)).catch((error) => own.report('ended', explain(error)));
}

export function closeAll() {
  current?.end();
  current = null;
}

async function lookForServices(one) {
  if (one.kind !== 'oci_compose' || services.vmid === one.vmid) return;
  services = { vmid: one.vmid, names: [] };
  const known = await get(['workloads', one.vmid, 'services']).catch(() => []);
  if (services.vmid !== one.vmid) return;
  services.names = known.filter((service) => service.state === 'running').map((service) => service.name);
  if (!services.names.includes(choice.service)) choice.service = services.names[0] ?? '';
  view?.update();
}

const TONES = { connecting: 'warn', connected: 'ok', ended: 'muted' };
const TEXTS = { connecting: 'console-connecting', connected: 'connected', ended: 'console-ended' };

/** The console of the workload that `find` returns. */
export function buildConsole(find) {
  const service = h('select', { class: 'select', 'aria-label': t('web-service'), onchange: () => { choice.service = service.value; } });
  const modes = segments(t('console'), [['terminal', t('console-shell')], ['display', t('console-screen')]], () => choice.mode, (mode) => {
    choice.mode = mode;
    view.update();
  });
  const begin = button(t('connect'), () => connect(find()), { kind: 'btn btn-main', symbol: 'terminal' });
  const keys = button('Ctrl+Alt+Del', () => {
    current?.controlAltDelete?.();
    current?.focus();
  }, { symbol: 'keyboard' });
  const wide = button(t('fullscreen-hint'), () => {
    frame.requestFullscreen?.().then(() => current?.focus());
  }, { symbol: 'maximize' });
  const leave = button(t('web-disconnect'), () => {
    current?.end();
    view.update();
  });
  const about = h('span', { class: 'console-state' });
  const note = h('p', { class: 'console-note' });
  const body = h('div', { class: 'console-area' });
  const frame = h('div', { class: 'console' }, h('div', { class: 'console-head' }, about, h('div', { class: 'actions' }, modes, service, keys, wide, leave, begin)), body);

  view = {
    element: h('div', null, frame, h('p', { class: 'hint' }, t('web-console-note'))),
    update() {
      const one = find();
      if (!one) return;
      lookForServices(one);
      const own = current?.vmid === one.vmid ? current : null;
      const isLive = own && !own.isOver;
      const canConnect = isRunning(one) && session.canOperate;
      modes.hidden = isLive || !canConnect || one.kind !== 'kvm_vm';
      service.hidden = isLive || !canConnect || one.kind !== 'oci_compose' || !services.names.length;
      if (!service.hidden && document.activeElement !== service) fill(service, options(services.names.map((name) => [name, name]), choice.service));
      begin.hidden = isLive || !canConnect;
      keys.hidden = !isLive || !own.isScreen;
      wide.hidden = !isLive;
      leave.hidden = !isLive;
      sync(about, own ? state([TONES[own.state], [t(TEXTS[own.state]), own.detail].filter(Boolean).join(': ')]) : state(['muted', t('web-console-closed')]));
      if (own) {
        if (body.firstChild !== own.screen) body.replaceChildren(own.screen);
        return;
      }
      const other = current && !current.isOver;
      note.textContent = !session.canOperate ? t('web-not-allowed') : !isRunning(one) ? t('web-console-stopped') : other ? t('web-console-other', { name: current.name }) : t('web-console-idle');
      if (body.firstChild !== note) body.replaceChildren(note);
    },
    /** Someone who asks for the console of a workload wants it right away. */
    open(service) {
      const one = find();
      if (service) choice.service = service;
      if (one && (!current || current.isOver || current.vmid !== one.vmid)) connect(one);
    },
    focus() {
      requestAnimationFrame(() => current && !current.isOver && current.vmid === find()?.vmid && current.focus());
    },
  };
  return view;
}
