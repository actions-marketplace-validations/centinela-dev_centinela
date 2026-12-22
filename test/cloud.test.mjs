import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { combineReporters } from '../src/centinela.mjs';
import { scaffoldForRepo } from '../src/cli-init.mjs';
import { cloudReporter } from '../src/lib/cloud.mjs';

const env = {
  CENTINELA_CLOUD_URL: ' https://cloud.test ',
  ACTIONS_ID_TOKEN_REQUEST_URL: 'https://actions.test/token?v=1',
  ACTIONS_ID_TOKEN_REQUEST_TOKEN: 'request-token',
};

/** Answers the token request, then `respond()` for the delivery; records every request. */
function fakeFetch(respond) {
  const requests = [];
  const impl = async (url, init) => {
    requests.push({ url: String(url), ...init });
    return String(url).startsWith('https://actions.test/')
      ? Response.json({ value: 'signed-identity' })
      : respond();
  };
  return { impl, requests };
}

test('the cloud reporter is off unless a URL is set', () => {
  assert.equal(cloudReporter(), null);
  assert.equal(cloudReporter({}), null);
  assert.equal(cloudReporter({ CENTINELA_CLOUD_URL: '  ' }), null);
});

test('the cloud reporter posts the event with a token minted for Centinela Cloud only', async () => {
  const { impl, requests } = fakeFetch(() => Response.json({ status: 'stored' }, { status: 201 }));
  await cloudReporter(env, impl)({ schema: 1, number: 9 });

  const [mint, post] = requests;
  assert.equal(post.url, 'https://cloud.test/v1/events');
  assert.equal(post.method, 'POST');
  assert.equal(post.headers.authorization, 'Bearer signed-identity');
  assert.equal(post.body, '{"schema":1,"number":9}');
  assert.equal(post.redirect, 'manual');
  assert.ok(post.signal instanceof AbortSignal);
});

test('a refused delivery names the reason without echoing arbitrary server text', async () => {
  const refusal = body => cloudReporter(env, fakeFetch(() => body).impl)({});
  await assert.rejects(refusal(Response.json({ error: 'owner-not-enrolled' }, { status: 403 })), {
    message: 'Centinela Cloud answered 403 (owner-not-enrolled)',
  });
  await assert.rejects(refusal(Response.json({ error: '::error::x' }, { status: 400 })), {
    message: 'Centinela Cloud answered 400',
  });
  await assert.rejects(refusal(new Response('<html>', { status: 404 })), {
    message: 'Centinela Cloud answered 404',
  });
});

/** Answers each delivery with the next of `answers`, then stored; records the waits between them. */
function flaky(answers) {
  const waits = [];
  const { impl, requests } = fakeFetch(() => {
    const next = answers.shift() ?? Response.json({ status: 'stored' }, { status: 201 });
    if (next instanceof Error) throw next;
    return next;
  });
  const posts = () => requests.filter(request => request.method === 'POST');
  return { report: cloudReporter(env, impl, async ms => waits.push(ms)), waits, posts, requests };
}
const unavailable = headers =>
  Response.json({ error: 'unavailable' }, { status: 503, headers });

test('a delivery the server could not take is sent again, unchanged', async () => {
  const { report, waits, posts, requests } = flaky([new TypeError('fetch failed'), unavailable()]);
  await report({ schema: 1, number: 9 });
  assert.equal(posts().length, 3);
  assert.deepEqual(new Set(posts().map(({ body }) => body)), new Set(['{"schema":1,"number":9}']));
  assert.equal(requests.length, 4, 'one identity token serves every attempt');
  assert.deepEqual(waits, [2_000, 2_000]);
});

test('the wait the server asks for is honored', async () => {
  const { report, waits } = flaky([
    unavailable({ 'retry-after': '5' }),
    new Response('', { status: 429, headers: { 'retry-after': '10' } }),
  ]);
  await report({});
  assert.deepEqual(waits, [5_000, 10_000]);
});

test('a wait longer than the limit is not worth the job time', async () => {
  const { report, waits, posts } = flaky([unavailable({ 'retry-after': '30' }), unavailable()]);
  const down = { message: 'Centinela Cloud answered 503 (unavailable)' };
  await assert.rejects(report({ number: 1 }), down);
  assert.equal(posts().length, 1);
  await assert.rejects(report({ number: 2 }), down);
  assert.equal(posts().length, 2, 'the server still counts as down');
  assert.deepEqual(waits, []);
  await report({ number: 3 });
  assert.equal(posts().length, 3, 'the server is back');
});

test('the wait may be given as a date', async () => {
  const at = new Date(Date.now() + 6_500).toUTCString();
  const { report, waits } = flaky([unavailable({ 'retry-after': at })]);
  await report({});
  assert.equal(waits.length, 1);
  assert.ok(waits[0] > 5_000 && waits[0] <= 6_500, String(waits[0]));
});

test('only an answer that may pass is sent again', async () => {
  for (const status of [408, 429, 502, 503, 504]) {
    const { report, posts } = flaky([Response.json({}, { status })]);
    await report({});
    assert.equal(posts().length, 2, String(status));
  }
  // A redirect is an answer too: it is never followed, and it will not change.
  for (const status of [302, 400, 401, 403, 413, 422, 500, 501, 505]) {
    const { report, posts } = flaky([Response.json({}, { status })]);
    await assert.rejects(report({}), { message: `Centinela Cloud answered ${status}` });
    assert.equal(posts().length, 1, String(status));
  }
});

test('during an outage only the first event of a run waits', async () => {
  const { report, waits, posts } = flaky(Array.from({ length: 4 }, () => unavailable()));
  const down = { message: 'Centinela Cloud answered 503 (unavailable)' };
  await assert.rejects(report({ number: 1 }), down);
  assert.equal(posts().length, 3);
  await assert.rejects(report({ number: 2 }), down);
  assert.equal(posts().length, 4);
  assert.equal(waits.length, 2);

  await report({ number: 3 });
  assert.equal(posts().length, 5, 'the server is back');
});

test('the identity token is never requested for an unsafe URL, and its absence is explained', async () => {
  for (const url of ['http://cloud.test', 'cloud.test', 'ftp://cloud.test']) {
    const { impl, requests } = fakeFetch(() => Response.json({}));
    await assert.rejects(cloudReporter({ ...env, CENTINELA_CLOUD_URL: url }, impl)({}), /https URL/);
    assert.equal(requests.length, 0, url);
  }
  const local = fakeFetch(() => Response.json({}));
  await cloudReporter({ ...env, CENTINELA_CLOUD_URL: 'http://localhost:8787' }, local.impl)({});
  assert.equal(local.requests[1].url, 'http://localhost:8787/v1/events');

  await assert.rejects(cloudReporter({ CENTINELA_CLOUD_URL: 'https://cloud.test' })({}), /id-token/);
});

test('the token audience is the origin of the configured URL', async () => {
  const audiences = {
    'https://cloud.test': 'https://cloud.test',
    'https://h.example/base/': 'https://h.example',
    'http://localhost:8787/x': 'http://localhost:8787',
  };
  for (const [url, audience] of Object.entries(audiences)) {
    const { impl, requests } = fakeFetch(() => Response.json({}));
    await cloudReporter({ ...env, CENTINELA_CLOUD_URL: url }, impl)({});
    assert.equal(new URL(requests[0].url).searchParams.get('audience'), audience, url);
  }
});

test('a URL with credentials is refused before any request, without echoing it', async () => {
  const { impl, requests } = fakeFetch(() => Response.json({}));
  const reporter = cloudReporter({ ...env, CENTINELA_CLOUD_URL: 'https://user:s3cret@cloud.test' }, impl);
  await assert.rejects(reporter({}), error => !error.message.includes('s3cret'));
  assert.equal(requests.length, 0);
});

test('the endpoint keeps a path under the configured URL', async () => {
  for (const base of ['https://cloud.test/centinela', 'https://cloud.test/centinela/']) {
    const { impl, requests } = fakeFetch(() => Response.json({}));
    await cloudReporter({ ...env, CENTINELA_CLOUD_URL: base }, impl)({});
    assert.equal(requests[1].url, 'https://cloud.test/centinela/v1/events', base);
  }
});

test('one failing reporter does not keep the event from the others', async () => {
  assert.equal(combineReporters([null, null]), null);
  const seen = [];
  const report = combineReporters([
    () => {
      throw new Error('disk full');
    },
    null,
    async event => seen.push(event.number),
  ]);
  await assert.rejects(report({ number: 9 }), { message: 'disk full' });
  assert.deepEqual(seen, [9]);
});

test('the Action and every workflow Centinela offers pass the cloud URL through', () => {
  const read = file => readFileSync(new URL(`../${file}`, import.meta.url), 'utf8');
  const action = read('action.yml');
  assert.match(action, /^ {2}cloud-url:$/m);
  assert.match(action, /CENTINELA_CLOUD_URL_INPUT: \$\{\{ inputs\.cloud-url \}\}/);
  assert.match(action, /then export CENTINELA_CLOUD_URL="\$CENTINELA_CLOUD_URL_INPUT"; fi/);
  const workflows = {
    reusable: read('.github/workflows/reusable-centinela.yml'),
    example: read('examples/centinela.yml'),
    'github-models': scaffoldForRepo({ dir: '.', provider: 'github-models' }).workflow,
  };
  for (const [name, workflow] of Object.entries(workflows)) {
    const steps = workflow.match(/uses: centinela-dev\/centinela@/g);
    // The reusable workflow lets its caller name the server under `with:`, as Cloud's own workflow link does.
    const source = name === 'reusable' ? 'inputs\\.cloud-url \\|\\| vars' : 'vars';
    const passed = workflow.match(new RegExp(`cloud-url: \\$\\{\\{ ${source}\\.CENTINELA_CLOUD_URL \\}\\}`, 'g'));
    const identity = workflow.match(/^ {6}id-token: write$/gm);
    assert.equal(passed?.length, steps.length, name);
    assert.equal(identity?.length, steps.length, name);
  }
  assert.match(workflows.reusable, /^ {6}cloud-url:\n {8}description: .+\n {8}required: false\n {8}type: string\n {8}default: ''$/m);
});
