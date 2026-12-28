import { strict as assert } from 'node:assert';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { parseConfig } from '../src/lib/config.mjs';
import { sha256 } from '../src/lib/core.mjs';
import { buildRunEvent, RUN_EVENT_SCHEMA, summarizeUsage } from '../src/lib/run-event.mjs';
import {
  configOnDefaultBranch,
  engineVersion,
  main,
  runAiReview,
  runBackfill,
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
    if (
      node.format === 'date-time' &&
      (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/.test(value) ||
        Number.isNaN(Date.parse(value)))
    ) {
      out.push(`${at}: date-time`);
    }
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
  assert.equal(event.outcome, 'ok');
  const expectedFp = sha256(`1001:77\0${sha256('screenshots').slice(0, 8)}`).slice(0, 12);
  assert.deepEqual(event.findings[0], {
    id: 'screenshots',
    severity: 'blocking',
    fingerprint: expectedFp,
    new: true,
  });
  const otherRepo = buildRunEvent({
    ...base,
    repository: { id: 2002, ownerId: 88 },
    findings,
  });
  assert.notEqual(otherRepo.findings[0].fingerprint, event.findings[0].fingerprint);
  // A deterministic fingerprint must not let anyone test candidate paths or package names.
  const elsewhere = buildRunEvent({
    ...base,
    findings: [{ ...findings[1], file: 'docs/acquisition-target.pdf', params: { name: 'left-pad' } }],
  });
  assert.equal(elsewhere.findings[0].fingerprint, event.findings[1].fingerprint);
  assert.equal(event.findings.length, 3);
  assert.deepEqual(event.size, { label: 'M', lines: 214 });
  assert.equal(event.usage, null);

  const wire = JSON.stringify(event);
  for (const secret of ['PlanPicker', 'migrations', 'prorateo', 'dcastro']) {
    assert.ok(!wire.includes(secret), `the event leaks ${secret}`);
  }
  // The schema names exactly the fields the builder emits, so neither can drift alone.
  assert.deepEqual(Object.keys(event).sort(), Object.keys(schema.properties).sort());
  // Optional, so events from engines that do not send it stay valid.
  assert.deepEqual(
    Object.keys(schema.properties).filter(key => !schema.required.includes(key)),
    ['defaultBranch']
  );
});

test('a run knows whether its config came from the default branch', () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'centinela-branch-'));
  const file = path.join(dir, 'event.json');
  const onDefault = (event, env = {}, target = { ref: 'b1' }) => {
    writeFileSync(file, JSON.stringify(event));
    return configOnDefaultBranch(target, { GITHUB_EVENT_PATH: file, ...env });
  };
  const repository = { default_branch: 'main' };
  const against = ref => ({ repository, pull_request: { base: { ref } } });
  try {
    assert.equal(onDefault(against('main')), true);
    // Runs of pull_request_target report the default branch in GITHUB_REF whatever the base is.
    assert.equal(onDefault(against('release/1.x'), { GITHUB_REF: 'refs/heads/main' }), false);
    // A command on that pull request reads the config of the branch the workflow runs on.
    const comment = { repository, issue: { number: 9, pull_request: {} } };
    assert.equal(onDefault(comment, { GITHUB_REF: 'refs/heads/main' }), true);
    assert.equal(onDefault({ repository }, { GITHUB_REF: 'refs/heads/release/1.x' }), false);
    assert.equal(onDefault({ repository }), null);
    assert.equal(onDefault({ pull_request: { base: { ref: 'main' } } }), null);
    // Reviews and their comments name the base like any pull request event.
    for (const event of ['pull_request_review', 'pull_request_review_comment']) {
      assert.equal(onDefault(against('main'), { GITHUB_EVENT_NAME: event }), true, event);
      assert.equal(onDefault(against('release/1.x'), { GITHUB_EVENT_NAME: event }), false, event);
    }
    // A manual run reads the config of the branch it was started from.
    const manual = { repository, inputs: { mode: 'review', number: '9' } };
    assert.equal(onDefault(manual, { GITHUB_REF: 'refs/heads/main' }, { ref: 'c1' }), true);
    assert.equal(onDefault(manual, { GITHUB_REF: 'refs/heads/release/1.x' }, { ref: 'c1' }), false);
    // A missing or unreadable event never stops a review.
    assert.equal(configOnDefaultBranch({ ref: 'b1' }, { GITHUB_EVENT_PATH: path.join(dir, 'none.json') }), null);
    writeFileSync(file, '{');
    assert.equal(configOnDefaultBranch({ ref: 'b1' }, { GITHUB_EVENT_PATH: file }), null);
    // Without a ref, as in the daily run, the config is read from the default branch.
    assert.equal(configOnDefaultBranch({ ref: null }, {}), true);
    assert.equal(configOnDefaultBranch({ ref: null, configFile: 'local.json' }, {}), null);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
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
  assert.throws(() => buildRunEvent({ ...base, endedAt: 1e17 }), TypeError);
  assert.throws(() => buildRunEvent({ ...base, outcome: 'exploded' }), /outcome/);

  const nullish = buildRunEvent({
    ...base,
    headSha: 1234567,
    repository: { id: true, ownerId: true },
    engine: null,
    author: null,
    status: null,
    findings: null,
    usage: null,
  });
  assert.deepEqual(violations(schema, nullish), []);
  assert.equal(nullish.headSha, null);
  assert.equal(nullish.repository, null);
  assert.deepEqual(nullish.status, []);
  assert.deepEqual(nullish.findings, []);
  assert.equal(nullish.usage, null);

  const objectSha = buildRunEvent({
    ...base,
    headSha: { toString: () => 'deadbeef', secret: 'leaked' },
    findings: [{ id: 'secret', severity: 'blocking', file: 'src/secret/keys.ts', fingerprint: 'src/secret/keys.ts:42' }],
  });
  assert.deepEqual(violations(schema, objectSha), []);
  assert.equal(objectSha.headSha, null);
  assert.match(objectSha.findings[0].fingerprint, /^[a-f0-9]{8,64}$/);
  assert.ok(!JSON.stringify(objectSha).includes('secret/keys.ts'));

  const many = Array.from({ length: 205 }, (_, i) => ({
    id: `rule-${i}`,
    severity: 'suggestion',
    file: `f${i}.js`,
  }));
  const capped = buildRunEvent({ ...base, findings: many });
  assert.deepEqual(violations(schema, capped), []);
  assert.equal(capped.findings.length, 200);
  assert.equal(capped.counts.suggestion, 205);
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

  assert.equal(summarizeUsage(null), null);
  const sanitized = summarizeUsage([
    { model: 'claude-opus-5-5', usage: { input: -100, output: 2.7, cacheRead: Infinity } },
  ]);
  assert.deepEqual(sanitized, {
    input: 0,
    output: 2,
    cacheRead: 0,
    cacheWrite: 0,
    usd: 0.00004,
    models: ['claude-opus-5-5'],
    provider: null,
  });
  assert.deepEqual(violations(schema.properties.usage, sanitized), []);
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
    defaultBranch: false,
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
  assert.equal(event.defaultBranch, false);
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

test('an Actions run reports its repository and where its config came from', async () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'centinela-main-'));
  const eventFile = path.join(dir, 'event.json');
  const runsFile = path.join(dir, 'runs.jsonl');
  const issue = {
    number: 9,
    state: 'open',
    title: 'Export the daily report as CSV',
    body: '## Problem\n\nThe daily report can only be read on screen, so the totals are copied by hand.\n',
    user: { login: 'ana', type: 'User' },
    author_association: 'NONE',
    labels: [],
  };
  writeFileSync(
    eventFile,
    JSON.stringify({ action: 'opened', issue, repository: { default_branch: 'main' } })
  );
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (url, { method = 'GET' } = {}) => {
    const { pathname } = new URL(url);
    if (method !== 'GET') return Response.json({});
    if (pathname === '/repos/o/r/issues/9') return Response.json(issue);
    if (pathname === '/repos/o/r/issues/9/comments') return Response.json([]);
    if (pathname === '/repos/o/r') return Response.json({ default_branch: 'main' });
    return Response.json({ message: 'Not Found' }, { status: 404 });
  };
  try {
    const run = branch =>
      main(
        [],
        {
          GITHUB_EVENT_NAME: 'issues',
          GITHUB_EVENT_PATH: eventFile,
          GITHUB_REF: `refs/heads/${branch}`,
          GITHUB_SHA: 'b1',
          GITHUB_REPOSITORY: 'o/r',
          GITHUB_REPOSITORY_ID: '4242',
          GITHUB_REPOSITORY_OWNER_ID: '99',
          GITHUB_TOKEN: 'ghs_test',
          CENTINELA_RUN_EVENTS_FILE: runsFile,
        },
        () => {}
      );
    await run('main');
    await run('release/1.x');
    const runs = readFileSync(runsFile, 'utf8').trim().split('\n').map(line => JSON.parse(line));
    assert.deepEqual(runs.map(event => violations(schema, event)), [[], []]);
    assert.deepEqual(runs.map(event => event.defaultBranch), [true, false]);
    assert.deepEqual(runs[0].repository, { id: 4242, ownerId: 99 });
  } finally {
    globalThis.fetch = realFetch;
    rmSync(dir, { recursive: true, force: true });
  }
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

  const nullLogs = [];
  const client2 = fakeClient({ pr: pullRequest() });
  await triagePullRequest({
    client: client2,
    config,
    number: 9,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    env: {},
    log: line => nullLogs.push(line),
    onRunComplete: () => {
      throw null;
    },
  });
  assert.ok(nullLogs.some(line => line === 'run event not reported: null'));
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
    defaultBranch: true,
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
  assert.equal(event.defaultBranch, true);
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
      defaultBranch: false,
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
  assert.equal(event.defaultBranch, false);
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
  assert.equal(runEventSink(), null);
  assert.equal(runEventSink({}), null);
  assert.equal(runEventSink({ CENTINELA_RUN_EVENTS_FILE: '' }), null);
  assert.equal(runEventSink({ CENTINELA_RUN_EVENTS_FILE: '   ' }), null);
  assert.equal(runEventSink({ CENTINELA_RUN_EVENTS_FILE: 2 }), null);
  const written = [];
  const sink = runEventSink({ CENTINELA_RUN_EVENTS_FILE: ' /tmp/events.jsonl ' }, (p, text) =>
    written.push([p, text])
  );
  sink({ schema: 1, number: 9 });
  assert.deepEqual(written, [['/tmp/events.jsonl', '{"schema":1,"number":9}\n']]);
  assert.match(engineVersion(), /^\d+\.\d+\.\d+/);

  const dir = mkdtempSync(path.join(tmpdir(), 'centinela-events-'));
  try {
    const nested = path.join(dir, 'nested', 'dir', 'events.jsonl');
    const fsSink = runEventSink({ CENTINELA_RUN_EVENTS_FILE: nested });
    fsSink({ schema: 1, number: 12 });
    assert.equal(readFileSync(nested, 'utf8'), '{"schema":1,"number":12}\n');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('action.yml preserves workflow-level CENTINELA_RUN_EVENTS_FILE when input is empty', () => {
  const yml = readFileSync(new URL('../action.yml', import.meta.url), 'utf8');
  assert.ok(!/^\s*CENTINELA_RUN_EVENTS_FILE:\s*\$\{\{\s*inputs\.run-events-file\s*\}\}/m.test(yml));
  assert.match(yml, /CENTINELA_RUN_EVENTS_FILE_INPUT:\s*\$\{\{\s*inputs\.run-events-file\s*\}\}/);
  assert.match(yml, /if \[ -n "\$CENTINELA_RUN_EVENTS_FILE_INPUT" \]; then export CENTINELA_RUN_EVENTS_FILE="\$CENTINELA_RUN_EVENTS_FILE_INPUT"; fi/);
});

test('the reusable workflow passes run-events-file to every Centinela step and uploads it', () => {
  const yml = readFileSync(
    new URL('../.github/workflows/reusable-centinela.yml', import.meta.url),
    'utf8'
  );
  assert.match(
    yml,
    /^ {6}run-events-file:\n(?: {8}.+\n)*? {8}required: false\n {8}type: string\n {8}default: ''$/m
  );
  const jobsSection = yml.split(/^jobs:\n/m)[1] ?? '';
  const jobBlocks = jobsSection.split(/(?=^ {2}[a-z0-9_-]+:\n)/m).filter(Boolean);
  assert.ok(jobBlocks.length >= 2);
  for (const job of jobBlocks) {
    const steps = job.split(/^ {6}- /m).slice(1);
    const centinelaIdx = steps.findIndex(step =>
      /(?:^|\n)(?: {8})?uses: centinela-dev\/centinela@/.test(step)
    );
    const uploadIdx = steps.findIndex(step =>
      /(?:^|\n)(?: {8})?uses: actions\/upload-artifact@[0-9a-f]{40}\b/.test(step)
    );
    assert.ok(centinelaIdx >= 0, 'each job runs centinela-dev/centinela');
    assert.ok(uploadIdx > centinelaIdx, 'upload step runs after the Centinela step in the same job');
    assert.match(steps[centinelaIdx], /run-events-file: \$\{\{ inputs\.run-events-file \}\}/);
    const upload = steps[uploadIdx];
    assert.match(upload, /if: \$\{\{ !cancelled\(\) && inputs\.run-events-file != '' \}\}/);
    assert.match(upload, /continue-on-error: true/);
    assert.match(upload, /name: centinela-run-events/);
    assert.match(upload, /path: \$\{\{ inputs\.run-events-file \}\}/);
    assert.match(upload, /if-no-files-found: ignore/);
    assert.match(upload, /overwrite: true/);
    assert.match(upload, /include-hidden-files: true/);
  }
});

test('skipped PRs emit no events, backwards clocks clamp to 0, and thread verification reports usage', async () => {
  process.env.TYPOS_BIN = '/nonexistent/typos';
  const events = [];
  const draftClient = fakeClient({ pr: { ...pullRequest(), draft: true } });
  await triagePullRequest({
    client: draftClient,
    config,
    number: 9,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    env: {},
    log: () => {},
    onRunComplete: event => events.push(event),
  });
  assert.equal(events.length, 0);

  const pr = {
    ...pullRequest(),
    base: { sha: 'b1', repo: {} },
  };
  const client = fakeClient({ pr });
  client.reviewThreads = async () => [
    {
      id: 'T1',
      isResolved: false,
      isOutdated: false,
      path: 'docs/a.md',
      line: 1,
      comments: {
        nodes: [
          {
            id: 101,
            author: { login: 'centinela', __typename: 'Bot' },
            body: '<!-- centinela-ai-finding fp=abcdef123456 sev=suggestion -->\nFix typo',
          },
        ],
      },
    },
  ];
  client.replyToReviewComment = async () => {};
  client.resolveReviewThread = async () => true;
  const threadModel = {
    provider: 'anthropic',
    messages: {
      create: async () => ({
        model: 'claude-sonnet-5-5',
        usage: { input_tokens: 300, output_tokens: 40, cache_read_input_tokens: 50 },
        content: [
          {
            type: 'text',
            text: JSON.stringify({
              decisions: [{ threadId: 'T1', status: 'addressed', reason: 'Fixed.' }],
            }),
          },
        ],
      }),
    },
  };
  await triagePullRequest({
    client,
    config: { ...config, ai: { ...config.ai, autoReview: { enabled: false } } },
    number: 9,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    botLogin: 'centinela[bot]',
    repositoryIds: { id: '4242', ownerId: '99' },
    model: threadModel,
    clock: ticking(5_000, 4_500),
    env: {},
    log: () => {},
    onRunComplete: event => events.push(event),
  });
  assert.equal(events.length, 1);
  assert.deepEqual(violations(schema, events[0]), []);
  assert.equal(events[0].durationMs, 0);
  assert.deepEqual(events[0].repository, { id: 4242, ownerId: 99 });
  assert.equal(events[0].usage.input, 300);
  assert.equal(events[0].usage.output, 40);
  assert.equal(events[0].usage.cacheRead, 50);
  assert.deepEqual(events[0].usage.models, ['claude-sonnet-5-5']);
  assert.equal(events[0].usage.provider, 'anthropic');
});

test('ai-review reports author.maintainer, resolved error model, empty exploration usage, and cache-only calls', async () => {
  const events = [];
  const maintainerPr = {
    ...pullRequest(),
    user: { login: 'alice', type: 'User' },
    author_association: 'OWNER',
  };
  const model = {
    provider: 'gemini',
    messages: {
      create: async () => ({
        stop_reason: 'tool_use',
        usage: { input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 500 },
        content: [{ type: 'tool_use', id: 'u1', name: 'read_file', input: { path: 'docs/a.md' } }],
      }),
    },
    beta: {
      messages: {
        stream: () => ({
          finalMessage: async () => ({
            stop_reason: 'max_tokens',
            usage: { input_tokens: 10_000, output_tokens: 2_000 },
            content: [],
          }),
        }),
      },
    },
  };
  const client = fakeClient({ pr: maintainerPr });
  client.reviewComments = async () => [];
  await runAiReview({
    options: {
      client,
      config: { ...config, ai: { ...config.ai, agentic: true, maxToolSteps: 1 } },
      number: 9,
      dryRun: false,
      repo: 'o/r',
      version: 'v1',
      botLogin: null,
      log: () => {},
      onRunComplete: event => events.push(event),
    },
    tier: 'fast',
    model,
    env: {},
  });
  assert.equal(events.length, 1);
  const [event] = events;
  assert.deepEqual(violations(schema, event), []);
  assert.equal(event.outcome, 'truncated');
  assert.equal(event.author.maintainer, true);
  assert.equal(event.usage.provider, 'gemini');
  assert.deepEqual(event.usage.models, ['gemini-3.5-flash-lite']);
  assert.equal(event.usage.input, 10_000);
  assert.equal(event.usage.output, 2_000);
  assert.equal(event.usage.cacheRead, 500);
  assert.ok(event.usage.usd < 0.02, `expected Gemini flash cost, got ${event.usage.usd}`);
});

test('ai-triage measures only its own duration, includes cache tokens, and emits after labels with needs-info status', async () => {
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
  client.searchIssues = async () => [];
  client.recentMergedPrs = async () => [];
  const order = [];
  const origAddLabels = client.addLabels;
  client.addLabels = async (...args) => {
    order.push('addLabels');
    return origAddLabels(...args);
  };
  const model = {
    provider: 'openai',
    messages: {
      create: async () => ({
        model: 'gpt-4.1-mini',
        usage: { input_tokens: 100, output_tokens: 50, cache_read_input_tokens: 400 },
        content: [
          {
            type: 'text',
            text: JSON.stringify({
              category: 'bug',
              summary: 'Needs reproduction steps.',
              labels: ['needs-info'],
              questions: ['Which version?'],
              duplicateOf: 0,
              fixedByPr: 0,
              closeIfFixed: false,
              contributionBrief: '',
            }),
          },
        ],
      }),
    },
  };
  await triageIssue({
    client,
    config: { ...config, issues: { ...config.issues, aiTriage: true } },
    number: 31,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    env: {},
    model,
    clock: ticking(1_000, 1_500, 1_600, 2_300),
    log: () => {},
    repositoryIds: { id: '4242', ownerId: '99' },
    onRunComplete: event => {
      order.push(`report:${event.phase}`);
      events.push(event);
    },
  });
  assert.equal(events.length, 2);
  const [triage, aiTriage] = events;
  assert.deepEqual(violations(schema, triage), []);
  assert.deepEqual(violations(schema, aiTriage), []);
  assert.equal(triage.phase, 'triage');
  assert.equal(triage.durationMs, 500);
  assert.equal(aiTriage.phase, 'ai-triage');
  assert.equal(aiTriage.durationMs, 700);
  assert.equal(aiTriage.usage.cacheRead, 400);
  assert.equal(aiTriage.usage.provider, 'openai');
  assert.deepEqual(aiTriage.status, ['needs-info']);
  assert.ok(order.indexOf('addLabels') < order.indexOf('report:ai-triage'));
});

test('auto-triggered ai-review from triagePullRequest preserves author.maintainer', async () => {
  process.env.TYPOS_BIN = '/nonexistent/typos';
  const events = [];
  const pr = {
    ...pullRequest(),
    user: { login: 'alice', type: 'User' },
    author_association: 'OWNER',
  };
  const client = fakeClient({ pr });
  client.reviewComments = async () => [];
  client.reviews = async () => [];
  const model = {
    provider: 'anthropic',
    beta: {
      messages: {
        stream: () => ({
          finalMessage: async () => ({
            model: 'claude-sonnet-5-5',
            stop_reason: 'end_turn',
            usage: { input_tokens: 400, output_tokens: 60 },
            content: [{ type: 'text', text: JSON.stringify({ summary: 'Looks good.', findings: [] }) }],
          }),
        }),
      },
    },
  };
  await triagePullRequest({
    client,
    config: {
      ...config,
      mode: 'all',
      ai: { ...config.ai, agentic: false, autoReview: { enabled: true, maxLines: 500 } },
    },
    number: 9,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    botLogin: 'centinela[bot]',
    env: {},
    model,
    log: () => {},
    onRunComplete: event => events.push(event),
  });
  assert.deepEqual(
    events.map(e => [e.phase, e.author.maintainer]),
    [
      ['triage', true],
      ['ai-review', true],
    ]
  );
  for (const event of events) assert.deepEqual(violations(schema, event), []);
  assert.equal(events[1].outcome, 'ok');
});

test('the opt-in label reports a clean issue only when its review required that label', async () => {
  const run = async (mode, association) => {
    const events = [];
    await triageIssue({
      client: fakeClient({
        issue: {
          number: 45,
          state: 'open',
          title: 'Check the connection',
          body: 'Opened to start the first run.',
          user: { login: 'alice', type: 'User' },
          author_association: association,
          labels: [{ name: config.optInLabel }],
        },
      }),
      config: { ...config, mode, issues: { ...config.issues, aiTriage: false } },
      number: 45,
      dryRun: false,
      force: false,
      repo: 'o/r',
      version: 'v1',
      env: {},
      log: () => {},
      labelEvent: { action: 'labeled', eventLabel: config.optInLabel },
      onRunComplete: event => events.push(event),
    });
    return events.length;
  };
  assert.equal(await run('external', 'OWNER'), 1, 'a maintainer was skipped without the label');
  assert.equal(await run('team', 'NONE'), 1, 'a contributor was skipped without the label');
  assert.equal(await run('external', 'NONE'), 0, 'the opened event already reported it');
  assert.equal(await run('team', 'OWNER'), 0, 'the opened event already reported it');
  assert.equal(await run('all', 'OWNER'), 0, 'the opened event already reported it');
});

test('clean issues report on each review but not in a backfill, and oversized ai-review reports too-large', async () => {
  const events = [];
  const cleanIssue = {
    number: 44,
    state: 'open',
    title: 'Feature idea: export CSV',
    body: 'Please support CSV export for quarterly summaries.',
    user: { login: 'dev', type: 'User' },
    author_association: 'NONE',
    labels: [],
  };
  const client = fakeClient({ issue: cleanIssue });
  const issueOpts = {
    client,
    config: { ...config, issues: { ...config.issues, aiTriage: false } },
    number: 44,
    dryRun: false,
    force: false,
    repo: 'o/r',
    version: 'v1',
    env: {},
    log: () => {},
    repositoryIds: { id: '4242', ownerId: '99' },
    onRunComplete: event => events.push(event),
  };
  await triageIssue(issueOpts);
  assert.equal(events.length, 1, 'a clean issue is ready for a maintainer, so it reports');
  assert.deepEqual(
    [events[0].kind, events[0].phase, events[0].state, events[0].status, events[0].findings],
    ['issue', 'triage', 'success', [], []]
  );
  assert.deepEqual(violations(schema, events[0]), []);
  assert.deepEqual(client.writes, [], 'it still publishes nothing on GitHub');

  client.openItems = async () => [cleanIssue];
  await runBackfill({ ...issueOpts, botLogin: 'centinela[bot]' });
  assert.equal(events.length, 1, 'a backfill cannot tell a clean issue was already reported');
  events.length = 0;

  const clearedClient = fakeClient({
    issue: { ...cleanIssue, labels: [{ name: config.labels.needsInfo.name }] },
  });
  await triageIssue({ ...issueOpts, client: clearedClient, reportClean: false });
  assert.equal(events.length, 1, 'removing needs-info publishes a label change and reports once');
  assert.equal(events[0].state, 'success');
  assert.deepEqual(events[0].status, []);

  const bigEvents = [];
  const bigClient = fakeClient({ pr: pullRequest() });
  bigClient.reviewComments = async () => [];
  bigClient.pullFiles = async () => [file('docs/big.md', Array.from({ length: 400 }, () => 'x'.repeat(200)))];
  await runAiReview({
    options: {
      client: bigClient,
      config: { ...config, ai: { ...config.ai, agentic: false, maxInputTokens: 500 } },
      number: 9,
      dryRun: false,
      repo: 'o/r',
      version: 'v1',
      botLogin: null,
      log: () => {},
      onRunComplete: event => bigEvents.push(event),
    },
    model: { provider: 'anthropic', beta: { messages: { stream: () => { throw new Error('should not call'); } } } },
    env: {},
  });
  assert.equal(bigEvents.length, 1);
  assert.deepEqual(violations(schema, bigEvents[0]), []);
  assert.equal(bigEvents[0].outcome, 'too-large');
});

test('ai-review marks findings new or resolved against the previous summary, and skips the maintainer lookup without a reporter', async () => {
  const finding = title => ({
    file: 'docs/a.md',
    line: 1,
    category: 'freeze',
    severity: 'maintainer',
    title,
    detail: 'Use the async version.',
  });
  const replies = [[finding('First')], [finding('First'), finding('Second')], [finding('Second')]];
  const model = {
    beta: {
      messages: {
        stream: () => ({
          finalMessage: async () => ({
            model: 'claude-opus-5-5',
            stop_reason: 'end_turn',
            usage: { input_tokens: 10, output_tokens: 5 },
            content: [
              { type: 'text', text: JSON.stringify({ summary: 'S.', findings: replies.shift() }) },
            ],
          }),
        }),
      },
    },
  };
  const client = fakeClient({ pr: pullRequest() });
  let permissionCalls = 0;
  client.collaboratorPermission = async () => {
    permissionCalls++;
    return 'read';
  };
  client.reviewComments = async () => [];
  client.createReview = async () => {};
  const events = [];
  const run = onRunComplete =>
    runAiReview({
      options: {
        client,
        config,
        number: 9,
        dryRun: false,
        repo: 'o/r',
        version: 'v1',
        botLogin: null,
        log: () => {},
        onRunComplete,
      },
      again: true,
      model,
      env: {},
    });
  await run(null);
  assert.equal(permissionCalls, 0);
  await run(event => events.push(event));
  await run(event => events.push(event));
  assert.equal(permissionCalls, 2);
  assert.deepEqual(
    events.map(e => [e.findings.map(f => f.new), e.counts.new, e.counts.resolved]),
    [
      [[false, true], 1, 0],
      [[false], 0, 1],
    ]
  );
});

test('a failed ai-triage call still reports its outcome and what it cost', async () => {
  const issue = {
    number: 32,
    state: 'open',
    title: 'It crashes',
    body: 'It crashes when I export.',
    user: { login: 'mkato', type: 'User' },
    author_association: 'NONE',
    labels: [{ name: config.issues.bugLabel }],
  };
  for (const [reply, outcome] of [
    [{ stop_reason: 'max_tokens', content: [] }, 'truncated'],
    [{ stop_reason: 'end_turn', content: [{ type: 'text', text: 'not json' }] }, 'unreadable'],
  ]) {
    const events = [];
    const client = fakeClient({ issue });
    client.searchIssues = async () => [];
    client.recentMergedPrs = async () => [];
    const model = {
      messages: {
        create: async () => ({ ...reply, usage: { input_tokens: 300, output_tokens: 20 } }),
      },
    };
    await triageIssue({
      client,
      config: { ...config, issues: { ...config.issues, aiTriage: true } },
      number: 32,
      dryRun: false,
      force: false,
      repo: 'o/r',
      version: 'v1',
      env: {},
      model,
      log: () => {},
      onRunComplete: event => events.push(event),
    });
    const aiTriage = events.find(e => e.phase === 'ai-triage');
    assert.ok(aiTriage, `no ai-triage event for ${outcome}`);
    assert.deepEqual(violations(schema, aiTriage), []);
    assert.equal(aiTriage.outcome, outcome);
    assert.equal(aiTriage.usage.input, 300);
    assert.equal(aiTriage.usage.models.length, 1);
  }
});
