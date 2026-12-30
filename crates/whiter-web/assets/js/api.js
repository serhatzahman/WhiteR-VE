// Requests to the server that this page has come from.

const TOKEN = 'whiter.session';
const APPROVAL_POLL = 2000;
const APPROVAL_WAIT = 15 * 60;

export class ApiError extends Error {
  constructor(status, code, message) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

/** Kept for this tab only, and gone when it is closed. */
export const session = {
  current: null,
  onend: () => {},
  open(answer) {
    this.current = { token: answer.access_token, user: answer.user, until: Date.now() + answer.expires_in_secs * 1000 };
    sessionStorage.setItem(TOKEN, JSON.stringify(this.current));
  },
  restore() {
    try {
      const known = JSON.parse(sessionStorage.getItem(TOKEN));
      if (known?.token && known.until > Date.now()) this.current = known;
    } catch {
      this.current = null;
    }
    return this.current;
  },
  /** `reason` is the key of a text for the login page. */
  end(reason) {
    if (!this.current) return;
    this.current = null;
    sessionStorage.removeItem(TOKEN);
    this.onend(reason);
  },
  get isAdmin() {
    return this.current?.user.role === 'admin';
  },
  get canOperate() {
    return this.current?.user.role !== 'read_only';
  },
};

/** `path` is a list of segments, so that names cannot change where a request goes. */
function address(path, query) {
  const url = new URL(`/api/v1/${path.map(encodeURIComponent).join('/')}`, location.origin);
  for (const [name, value] of Object.entries(query ?? {})) {
    if (value !== null && value !== undefined && value !== '') url.searchParams.set(name, value);
  }
  return url;
}

export async function call(method, path, { body, query, approval, node, credentials = 'omit' } = {}) {
  const headers = { accept: 'application/json' };
  const used = session.current;
  if (used) headers.authorization = `Bearer ${used.token}`;
  if (body !== undefined) headers['content-type'] = 'application/json';
  if (approval) headers['x-whiter-jit-approval'] = approval;
  if (node) headers['x-whiter-node'] = node;
  let response;
  try {
    response = await fetch(address(path, query), {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      cache: 'no-store',
      credentials,
      redirect: 'error',
    });
  } catch {
    throw new ApiError(0, 'unreachable', '');
  }
  const text = await response.text();
  let answer = null;
  try {
    answer = text ? JSON.parse(text) : null;
  } catch {
    answer = { error: text.slice(0, 300) };
  }
  if (response.ok) return answer;
  // An answer to a login says something about the password, not about the session.
  if (response.status === 401 && used) {
    // The session is fine, but the password that was asked for once more is not.
    if (answer?.error === 'invalid credentials') throw new ApiError(401, 'password_wrong', '');
    if (used === session.current) session.end('login-lost');
  }
  throw new ApiError(response.status, answer?.code ?? '', answer?.error ?? response.statusText);
}

/** Asks for a file and hands it to the browser, which keeps it where downloads go. */
export async function download(method, path, { node, name } = {}) {
  const headers = { authorization: `Bearer ${session.current.token}` };
  if (node) headers['x-whiter-node'] = node;
  let response;
  try {
    response = await fetch(address(path), { method, headers, cache: 'no-store', credentials: 'omit', redirect: 'error' });
  } catch {
    throw new ApiError(0, 'unreachable', '');
  }
  if (!response.ok) {
    const answer = await response.json().catch(() => null);
    throw new ApiError(response.status, answer?.code ?? '', answer?.error ?? response.statusText);
  }
  const said = /filename="([^"]+)"/.exec(response.headers.get('content-disposition') ?? '');
  const link = document.createElement('a');
  link.href = URL.createObjectURL(await response.blob());
  link.download = said?.[1] ?? name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 60000);
}

/** How many files are on their way. Nobody has to touch anything meanwhile. */
export const uploads = { count: 0 };

/** Sends a file and tells how much of it has arrived. `stop` gives up. */
export function upload(path, file, query, progress) {
  const request = new XMLHttpRequest();
  request.open('PUT', address(path, query));
  request.setRequestHeader('authorization', `Bearer ${session.current.token}`);
  request.setRequestHeader('content-type', 'application/octet-stream');
  request.upload.addEventListener('progress', (event) => progress(event.loaded));
  uploads.count += 1;
  const finished = new Promise((resolve, reject) => {
    request.addEventListener('load', () => {
      let answer = null;
      try {
        answer = JSON.parse(request.responseText);
      } catch {
        // It says enough that it has failed.
      }
      if (request.status >= 200 && request.status < 300) resolve(answer);
      else reject(new ApiError(request.status, answer?.code ?? '', answer?.error ?? request.statusText));
    });
    request.addEventListener('error', () => reject(new ApiError(0, 'unreachable', '')));
    request.addEventListener('abort', () => reject(new ApiError(0, 'stopped', '')));
  }).finally(() => { uploads.count -= 1; });
  request.send(file);
  return { finished, stop: () => request.abort() };
}

export const get = (path, query, node) => call('GET', path, { query, node });

/** Address of a WebSocket. The ticket is valid once and for a few seconds. */
export function socket(name, ticket, query = {}) {
  const url = address([name], { ...query, ticket });
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
  return url.href;
}

const pause = (duration) => new Promise((resolve) => setTimeout(resolve, duration));

/** Answers that are still open, so that nobody has to approve the same thing twice. */
const openRequests = new Map();

/**
 * Sends a request that another person may have to approve first. `asked` is told about it and gets a
 * function that stops waiting.
 */
export async function guarded(guard, method, path, body, asked, query) {
  try {
    return await call(method, path, { body, query });
  } catch (error) {
    if (error.status !== 428) throw error;
  }
  const about = { project_id: guard.project, action: guard.action, target: guard.target };
  const key = JSON.stringify(about);
  const known = await get(['jit', 'requests']);
  const isOpen = (ticket) => ticket.id === openRequests.get(key) && ['pending', 'approved'].includes(ticket.status);
  const ticket = known.find(isOpen) ?? (await call('POST', ['jit', 'requests'], { body: { ...about, ttl_secs: APPROVAL_WAIT } }));
  openRequests.set(key, ticket.id);
  let isWaiting = true;
  asked(ticket, () => { isWaiting = false; });
  while (isWaiting) {
    // A person may take minutes, and one question that gets lost on the way must not end the wait.
    const all = await get(['jit', 'requests']).catch((error) => {
      if (error.status === 401 || error.status === 403) throw error;
      return null;
    });
    const now = all?.find((one) => one.id === ticket.id);
    if (now?.status === 'approved') {
      openRequests.delete(key);
      return call(method, path, { body, query, approval: ticket.id });
    }
    if (all && now?.status !== 'pending') {
      openRequests.delete(key);
      throw new ApiError(428, ['denied', 'consumed'].includes(now?.status) ? now.status : 'expired', '');
    }
    await pause(APPROVAL_POLL);
  }
  throw new ApiError(428, 'given_up', '');
}

/** What an approval for something about a workload has to name. */
export function guardOf(workload, action, detail) {
  const target = `workload:${workload.id}${detail ? `/${detail}` : ''}`;
  return { project: workload.project_id, action: `workload.${action}`, target };
}
