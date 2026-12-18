/** Sends run events to Centinela Cloud, authenticated by the job's own GitHub Actions identity. */
import { actionsIdentityToken } from './ai.mjs';

/** The ingest endpoint (base path kept) and the token audience, which is the server's origin; plain http is only for a local server. */
function cloudTarget(baseUrl) {
  const url = URL.canParse(baseUrl) ? new URL(baseUrl) : null;
  const local = url?.protocol === 'http:' && ['localhost', '127.0.0.1'].includes(url.hostname);
  if (url?.protocol !== 'https:' && !local) {
    throw new Error('Centinela Cloud needs an https URL');
  }
  // Credentials would be echoed by fetch's own error message.
  if (url.username || url.password) throw new Error('Centinela Cloud URL must not carry credentials');
  return {
    endpoint: new URL('v1/events', url.href.endsWith('/') ? url : `${url.href}/`),
    audience: url.origin,
  };
}

const ATTEMPTS = 3;
const RETRY_MS = 2_000;
const MAX_RETRY_MS = 10_000;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

// Other 5xx answers, such as a misconfigured server, will not change on a second try.
const TEMPORARY = new Set([408, 429, 502, 503, 504]);

/** The wait a `Retry-After` header asks for, in seconds or as a date; 0 when absent or unreadable. */
function askedMs(value) {
  const seconds = Number(value);
  const ms = value?.trim() && Number.isFinite(seconds) ? seconds * 1_000 : Date.parse(value) - Date.now();
  return ms > 0 ? ms : 0;
}

/** Sends one event; a failure comes back with whether, and how soon, the server may accept it. */
async function deliver(fetchImpl, endpoint, token, body) {
  let response;
  try {
    response = await fetchImpl(endpoint, {
      method: 'POST',
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body,
      // A redirect would hand the token to another host; it comes back as an answer instead.
      redirect: 'manual',
      signal: AbortSignal.timeout(10_000),
    });
  } catch (error) {
    return { error, retryMs: RETRY_MS };
  }
  if (response.ok) return null;
  const { error = '' } = (await response.json().catch(() => null)) ?? {};
  const reason = /^[a-z-]{1,40}$/.test(error) ? ` (${error})` : '';
  return {
    error: new Error(`Centinela Cloud answered ${response.status}${reason}`),
    retryMs: TEMPORARY.has(response.status)
      ? askedMs(response.headers.get('retry-after')) || RETRY_MS
      : null,
  };
}

/** A run event reporter for `CENTINELA_CLOUD_URL`, or null when it is unset. */
export function cloudReporter(env = {}, fetchImpl = fetch, wait = sleep) {
  const baseUrl =
    typeof env.CENTINELA_CLOUD_URL === 'string' ? env.CENTINELA_CLOUD_URL.trim() : '';
  if (!baseUrl) return null;
  let down = false;
  return async event => {
    const { endpoint, audience } = cloudTarget(baseUrl);
    const token = await actionsIdentityToken(env, fetchImpl, audience);
    if (!token) throw new Error('Centinela Cloud needs the id-token: write permission');
    const body = JSON.stringify(event);
    // The server ignores an event it already stored. During an outage only the first event waits,
    // so a run with many cannot use up the job's time.
    for (let left = down ? 0 : ATTEMPTS - 1; ; left--) {
      const failure = await deliver(fetchImpl, endpoint, token, body);
      down = Boolean(failure?.retryMs);
      if (!failure) return;
      // A wait past the limit costs more job time than one event is worth.
      if (!down || left <= 0 || failure.retryMs > MAX_RETRY_MS) throw failure.error;
      await wait(failure.retryMs);
    }
  };
}
