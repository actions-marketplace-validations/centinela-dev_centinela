import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parseConfig } from '../src/lib/config.mjs';
import { fingerprint } from '../src/lib/core.mjs';
import { buildRunEvent, RUN_EVENT_SCHEMA, summarizeUsage } from '../src/lib/run-event.mjs';
import {
  engineVersion,
  runAiReview,
  runEventSink,
  triageIssue,
  triagePullRequest,
} from '../src/centinela.mjs';

const schema = JSON.parse(
  readFileSync(new URL('../schema/run-event.schema.json', import.meta.url), 'utf8')
);
const config = parseConfig(
  readFileSync(new URL('./fixtures/electron-monorepo.json', import.meta.url), 'utf8')
);
const BODY =
  '## What\n\nAdds a thing.\n\n## Why\n\nUsers asked.\n\n## How to test\n\n1. Open sales\n';
const file = (filename, lines = ['x']) => ({
  filename,
  status: 'modified',
  additions: lines.length,
  deletions: 0,
  patch: `@@ -1,0 +1,${lines.length} @@\n${lines.map(line => `+${line}`).join('\n')}`,
});

/** Checks the JSON Schema keywords the run event schema uses; returns the violations found. */
function violations(node, value, at = '$') {
  const out = [];
  const typeOf = v =>
    v === null ? 'null' : Array.isArray(v) ? 'array' : Number.isInteger(v) ? 'integer' : typeof v;
  if ('const' in node && value !== node.const) out.push(`${at}: not ${node.const}`);
  if (node.enum && !node.enum.includes(value)) out.push(`${at}: ${value} not in enum`);
  if (node.type) {
    const allowed = [node.type].flat();
    const actual = typeOf(value);
    if (!allowed.includes(actual) && !(actual === 'integer' && allowed.includes('number'))) {
      out.push(`${at}: ${actual} is not ${allowed.join('|')}`);
    }
  }
  if (typeof value === 'string') {
    if (node.maxLength !== undefined && value.length > node.maxLength) out.push(`${at}: too long`);
    if (node.minLength !== undefined && value.length < node.minLength) out.push(`${at}: too short`);
    if (node.pattern && !new RegExp(node.pattern).test(value)) out.push(`${at}: pattern`);
  }
  if (typeof value === 'number' && node.minimum !== undefined && value < node.minimum) {
    out.push(`${at}: below minimum`);
  }
  if (Array.isArray(value)) {
    if (node.maxItems !== undefined && value.length > node.maxItems) out.push(`${at}: too many`);
    if (node.uniqueItems && new Set(value).size !== value.length) out.push(`${at}: duplicates`);
    value.forEach((item, i) => out.push(...violations(node.items ?? {}, item, `${at}[${i}]`)));
  } else if (value && typeof value === 'object') {
    for (const key of node.required ?? []) if (!(key in value)) out.push(`${at}.${key}: missing`);
    for (const [key, child] of Object.entries(value)) {
      if (node.properties?.[key]) out.push(...violations(node.properties[key], child, `${at}.${key}`));
      else if (node.additionalProperties === false) out.push(`${at}.${key}: not allowed`);
    }
  }
  return out;
}

const base = {
  phase: 'triage',
  kind: 'pr',
  number: 482,
  headSha: '9f3c2a1d4be7d10a41d0e75c1e9b0000aaaabbbb',
  repository: { id: '1001', ownerId: 77 },
  engine: { version: '1.0.0', rules: 'abc123' },
  author: { association: 'FIRST_TIME_CONTRIBUTOR', type: 'User', login: 'dcastro' },
  language: 'es',
  mode: 'external',
  profile: 'chill',
  state: 'failure',
  status: ['waiting-on-author', false, 'needs-maintainer'],
  startedAt: 1_000,
  endedAt: 7_200,
};

test('a run event carries counts and rule ids but no prose, paths or logins', () => {
  const findings = [
    { id: 'screenshots', severity: 'blocking', file: 'src/billing/PlanPicker.tsx', params: { files: ['src/billing/PlanPicker.tsx'] }, isNew: true },
    { id: 'sensitive-paths', severity: 'maintainer', file: 'migrations/0109_plan_changes.sql' },
    { id: 'typo', severity: 'suggestion', params: { typo: 'prorateo' } },
    { id: 'ignored', severity: 'info' },
  ];
  const event = buildRunEvent({ ...base, findings, resolved: 2, size: { label: 'M', lines: 214 } });

  assert.deepEqual(violations(schema, event), []);
  assert.equal(event.schema, RUN_EVENT_SCHEMA);
  assert.equal(event.at, new Date(7_200).toISOString());
  assert.equal(event.durationMs, 6_200);
  assert.deepEqual(event.repository, { id: 1001, ownerId: 77 });
  assert.deepEqual(event.author, { firstTime: true, bot: false, maintainer: false });
  assert.deepEqual(event.status, ['waiting-on-author', 'needs-maintainer']);
  assert.deepEqual(event.counts, { blocking: 1, maintainer: 1, suggestion: 1, new: 1, resolved: 2 });
  assert.deepEqual(event.findings[0], {
    id: 'screenshots',
    severity: 'blocking',
    fingerprint: fingerprint(findings[0]),
    new: true,
  });
  assert.equal(event.findings.length, 3);
  assert.deepEqual(event.size, { label: 'M', lines: 214 });
  assert.equal(event.usage, null);

  const wire = JSON.stringify(event);
  for (const secret of ['PlanPicker', 'migrations', 'prorateo', 'dcastro']) {
    assert.ok(!wire.includes(secret), `the event leaks ${secret}`);
  }
  // The schema names exactly the fields the builder emits, so neither can drift alone.
  assert.deepEqual(Object.keys(event).sort(), [...schema.required].sort());
  assert.deepEqual(Object.keys(schema.properties).sort(), [...schema.required].sort());
});

test('a run event degrades unknown inputs to null and rejects impossible ones', () => {
  const event = buildRunEvent({
    ...base,
    headSha: 'not a sha',
    repository: { id: 5 },
    author: { login: 'codex[bot]', maintainer: true },
    state: 'weird',
    status: ['made-up'],
    size: null,
  });
  assert.deepEqual(violations(schema, event), []);
  assert.equal(event.headSha, null);
  assert.equal(event.repository, null);
  assert.deepEqual(event.author, { firstTime: false, bot: true, maintainer: true });
  assert.equal(event.state, null);
  assert.deepEqual(event.status, []);

  assert.throws(() => buildRunEvent({ ...base, phase: 'deploy' }), /phase/);
  assert.throws(() => buildRunEvent({ ...base, kind: 'discussion' }), /kind/);
  assert.throws(() => buildRunEvent({ ...base, number: 0 }), /number/);
  assert.throws(() => buildRunEvent({ ...base, endedAt: 10 }), /startedAt/);
});

test('usage totals add every model call and an unknown price makes the cost unknown', () => {
  assert.equal(summarizeUsage([]), null);
  assert.equal(summarizeUsage([{ model: 'claude-haiku-5-5', usage: { input: 0, output: 0 } }]), null);

  const priced = summarizeUsage([
    { model: 'claude-haiku-5-5', provider: 'anthropic', usage: { input: 900, output: 120 } },
    { model: 'claude-opus-5-5', provider: 'anthropic', usage: { input: 100, output: 30, cacheRead: 50 } },
  ]);
  assert.equal(priced.input, 1_000);
  assert.equal(priced.output, 150);
  assert.equal(priced.cacheRead, 50);
  assert.deepEqual(priced.models, ['claude-haiku-5-5', 'claude-opus-5-5']);
  assert.equal(priced.provider, 'anthropic');
  assert.ok(priced.usd > 0);

  const unknown = summarizeUsage([
    { model: 'claude-haiku-5-5', usage: { input: 900, output: 120 } },
    { model: 'in-house-model', usage: { input: 10, output: 10 } },
  ]);
  assert.equal(unknown.usd, null);
  assert.equal(unknown.input, 910);
});

function fakeClient({ pr, issue, comments = [] }) {
  const writes = [];
  return {
    writes,
    pull: async () => pr,
    issue: async () => issue,
    comments: async () => comments,
    pullFiles: async () => [file('docs/a.md', ['hello'])],
    pullCommits: async () => [],
    fileAt: async () => null,
    tree: async () => [],
    commitTree: async sha => `f${sha}`,
    repository: async () => ({ default_branch: 'main' }),
    ensureLabel: async label => writes.push(['label', label.name]),
    upsertComment: async (number, existing, body) => {
      writes.push(['comment', existing?.id ?? null, body]);
      comments.push({ id: 1, user: { type: 'Bot', login: 'centinela[bot]' }, body });
    },
    addLabels: async (number, labels) => writes.push(['add', ...labels]),
    removeLabel: async (number, name) => writes.push(['remove', name]),
    setStatus: async (sha, state) => writes.push(['status', sha, state]),
  };
}

const pullRequest = () => ({
  number: 9,
  state: 'open',
  draft: false,
  title: 'docs(readme): fix wording',
  body: BODY,
  user: { login: 'ana', type: 'User' },
  author_association: 'FIRST_TIME_CONTRIBUTOR',
  labels: [],
  head: { sha: 'a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2' },
  base: { sha: 'b1', repo: { id: 4242, owner: { id: 99 } } },
});

function ticking(...values) {
  let i = 0;
  return () => values[Math.min(i++, values.length - 1)];
}

test('a published pull request review reports one triage event, and only when it publishes', async () => {
  process.env.TYPOS_BIN = '/nonexistent/typos';
  const events = [];
  const options = {
    config,
    number: 9,
    force: false,
    repo: 'o/r',
    version: 'v1',
    botLogin: 'centinela[bot]',
    engineVersion: '9.9.9',
    env: {},
    log: () => {},
    onRunComplete: event => events.push(event),
  };
  const client = fakeClient({ pr: pullRequest() });

  await triagePullRequest({ ...options, client, dryRun: true });
  assert.equal(events.length, 0, 'a dry run publishes nothing, so it reports nothing');

  await triagePullRequest({ ...options, client, dryRun: false, clock: ticking(5_000, 5_400) });
  assert.equal(events.length, 1);
  const [event] = events;
  assert.deepEqual(violations(schema, event), []);
  assert.equal(event.phase, 'triage');
  assert.equal(event.kind, 'pr');
  assert.equal(event.number, 9);
  assert.equal(event.durationMs, 400);
  assert.deepEqual(event.repository, { id: 4242, ownerId: 99 });
  assert.deepEqual(event.engine, { version: '9.9.9', rules: 'v1' });
  assert.equal(event.author.firstTime, true);
  assert.equal(event.headSha, 'a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2');
  assert.equal(event.state, client.writes.find(w => w[0] === 'status')[2]);
  assert.equal(
    event.counts.blocking + event.counts.maintainer + event.counts.suggestion,
    event.findings.length
  );
  assert.ok(!JSON.stringify(event).includes('ana'));

  await triagePullRequest({ ...options, client, dryRun: false });
  assert.equal(events.length, 1, 'an unchanged pull request is not reviewed again');
});

test('a failing reporter never fails the review', async () => {
  process.env.TYPOS_BIN = '/nonexistent/typos';
  const logs = [];
  const client = fakeClient({ pr: pullRequest() });
  await triagePullRequest({
    client,
    config,
    number: 9,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    env: {},
    log: line => logs.push(line),
    onRunComplete: () => {
      throw new Error('disk full');
    },
  });
  assert.ok(client.writes.some(w => w[0] === 'status'), 'the status was still set');
  assert.ok(logs.some(line => line === 'run event not reported: disk full'));
});

test('an issue that lacks information reports needs-info with the repository ids it was given', async () => {
  const events = [];
  const issue = {
    number: 31,
    state: 'open',
    title: 'It crashes',
    body: 'It crashes when I export.',
    user: { login: 'mkato', type: 'User' },
    author_association: 'NONE',
    labels: [{ name: config.issues.bugLabel }],
  };
  const client = fakeClient({ issue });
  const result = await triageIssue({
    client,
    config: { ...config, issues: { ...config.issues, aiTriage: false } },
    number: 31,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    env: {},
    log: () => {},
    repositoryIds: { id: '4242', ownerId: '99' },
    onRunComplete: event => events.push(event),
  });
  assert.ok(result.findings.some(f => f.severity === 'blocking'), 'the fixture issue is incomplete');
  assert.equal(events.length, 1);
  const [event] = events;
  assert.deepEqual(violations(schema, event), []);
  assert.equal(event.kind, 'issue');
  assert.equal(event.phase, 'triage');
  assert.equal(event.headSha, null);
  assert.deepEqual(event.repository, { id: 4242, ownerId: 99 });
  assert.deepEqual(event.status, ['needs-info']);
  assert.equal(event.state, 'failure');
  assert.ok(!JSON.stringify(event).includes('mkato'));
});

test('an AI review reports its findings by category and what the model calls cost', async () => {
  const events = [];
  const model = {
    beta: {
      messages: {
        stream: () => ({
          finalMessage: async () => ({
            model: 'claude-opus-5-5',
            stop_reason: 'end_turn',
            usage: { input_tokens: 900, output_tokens: 120 },
            content: [
              {
                type: 'text',
                text: JSON.stringify({
                  summary: 'One freeze.',
                  findings: [
                    {
                      file: 'docs/a.md',
                      line: 1,
                      category: 'freeze',
                      severity: 'maintainer',
                      title: 'Blocks the main thread',
                      detail: 'Use the async version.',
                    },
                  ],
                }),
              },
            ],
          }),
        }),
      },
    },
  };
  const client = fakeClient({ pr: pullRequest() });
  client.reviewComments = async () => [];
  client.createReview = async (number, review) => client.writes.push(['review', review]);
  await runAiReview({
    options: {
      client,
      config,
      number: 9,
      dryRun: false,
      repo: 'o/r',
      version: 'v1',
      botLogin: null,
      log: () => {},
      onRunComplete: event => events.push(event),
    },
    model,
    env: {},
  });
  assert.equal(events.length, 1);
  const [event] = events;
  assert.deepEqual(violations(schema, event), []);
  assert.equal(event.phase, 'ai-review');
  assert.equal(event.state, null);
  assert.ok(event.usage.input >= 900);
  assert.ok(event.usage.models.includes('claude-opus-5-5'));
  assert.deepEqual(
    event.findings.map(f => [f.id, f.severity]),
    [['ai/freeze', 'maintainer']]
  );
  assert.ok(!JSON.stringify(event).includes('main thread'));
  assert.ok(!JSON.stringify(event).includes('docs/a.md'));
});

test('the run event sink appends one JSON line per event and is off unless a file is set', () => {
  assert.equal(runEventSink({}), null);
  assert.equal(runEventSink({ CENTINELA_RUN_EVENTS_FILE: '' }), null);
  const written = [];
  const sink = runEventSink({ CENTINELA_RUN_EVENTS_FILE: '/tmp/events.jsonl' }, (path, text) =>
    written.push([path, text])
  );
  sink({ schema: 1, number: 9 });
  assert.deepEqual(written, [['/tmp/events.jsonl', '{"schema":1,"number":9}\n']]);
  assert.match(engineVersion(), /^\d+\.\d+\.\d+/);
});
