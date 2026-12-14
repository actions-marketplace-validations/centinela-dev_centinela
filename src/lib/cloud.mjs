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

/** A run event reporter for `CENTINELA_CLOUD_URL`, or null when it is unset. */
export function cloudReporter(env = {}, fetchImpl = fetch) {
  const baseUrl =
    typeof env.CENTINELA_CLOUD_URL === 'string' ? env.CENTINELA_CLOUD_URL.trim() : '';
  if (!baseUrl) return null;
  return async event => {
    const { endpoint, audience } = cloudTarget(baseUrl);
    const token = await actionsIdentityToken(env, fetchImpl, audience);
    if (!token) throw new Error('Centinela Cloud needs the id-token: write permission');
    const response = await fetchImpl(endpoint, {
      method: 'POST',
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify(event),
      // A redirect would hand the token to another host.
      redirect: 'error',
      signal: AbortSignal.timeout(10_000),
    });
    if (response.ok) return;
    const { error = '' } = (await response.json().catch(() => null)) ?? {};
    const reason = /^[a-z-]{1,40}$/.test(error) ? ` (${error})` : '';
    throw new Error(`Centinela Cloud answered ${response.status}${reason}`);
  };
}
