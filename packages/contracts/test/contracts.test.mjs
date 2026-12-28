import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  RUN_EVENT_SCHEMA,
  buildRunEvent,
  centinelaSchema,
  estimateCostUsd,
  runEventSchema,
  summarizeUsage,
  validateRunEvent,
} from '../src/index.mjs';
import {
  buildRunEvent as coreBuildRunEvent,
  summarizeUsage as coreSummarizeUsage,
} from '../../../src/lib/run-event.mjs';

test('packaged schemas stay byte-identical to root schema/ directory', () => {
  for (const name of ['centinela.schema.json', 'run-event.schema.json']) {
    const rootBytes = readFileSync(new URL(`../../../schema/${name}`, import.meta.url), 'utf8');
    const pkgBytes = readFileSync(new URL(`../schema/${name}`, import.meta.url), 'utf8');
    assert.equal(pkgBytes, rootBytes, `${name} drifted from root schema/`);
  }
  assert.equal(runEventSchema.properties.schema.const, RUN_EVENT_SCHEMA);
  assert.equal(typeof centinelaSchema.$schema, 'string');
});

test('buildRunEvent matches core src/lib/run-event.mjs output exactly', () => {
  const input = {
    phase: 'ai-review',
    kind: 'pr',
    number: 42,
    headSha: 'abcdef1234567890',
    repository: { id: 1001, ownerId: 55 },
    defaultBranch: true,
    engine: { version: '1.16.3', rules: 'abc12345' },
    author: { association: 'FIRST_TIME_CONTRIBUTOR', login: 'alice', maintainer: false },
    language: 'es',
    mode: 'review',
    profile: 'default',
    state: 'failure',
    outcome: 'ok',
    approved: false,
    status: ['waiting-on-author', 'ignored-status'],
    findings: [
      { id: 'secret-token', severity: 'blocking', isNew: true },
      { id: 'ai-bug', severity: 'maintainer', fingerprint: 'deadbeef0123', isNew: false },
      { id: 'note', severity: 'info' },
    ],
    resolved: 2,
    size: { label: 'M', lines: 180 },
    usage: [
      {
        model: 'gemini-3.8-flash',
        provider: 'gemini',
        usage: { input: 100_000, output: 10_000, cacheRead: 50_000 },
      },
    ],
    startedAt: Date.UTC(2026, 11, 1, 0, 0, 0),
    endedAt: Date.UTC(2026, 11, 1, 0, 0, 4, 250),
  };

  const pkgEvent = buildRunEvent(input);
  const coreEvent = coreBuildRunEvent(input);
  assert.deepEqual(pkgEvent, coreEvent);
  assert.deepEqual(validateRunEvent(pkgEvent), { valid: true, errors: [] });
});

test('summarizeUsage honors scheduled gemini-3.8-flash rate change and matches core', () => {
  const calls = [
    {
      model: 'gemini-3.8-flash',
      provider: 'gemini',
      usage: { input: 1_000_000, output: 100_000 },
    },
  ];
  const before = Date.UTC(2026, 11, 31, 23, 59, 59);
  const after = Date.UTC(2027, 0, 1, 0, 0, 0);

  assert.deepEqual(summarizeUsage(calls, { now: before }), coreSummarizeUsage(calls, { now: before }));
  assert.deepEqual(summarizeUsage(calls, { now: after }), coreSummarizeUsage(calls, { now: after }));
  assert.equal(summarizeUsage(calls, { now: before }).usd, 1.125);
  assert.equal(summarizeUsage(calls, { now: after }).usd, 2.25);
  assert.equal(estimateCostUsd({ model: 'gemini-4-helium', usage: { input: 1_000_000 } }).usd, 1.5);
});

test('validateRunEvent rejects extra fields (no code/prose/login leakage)', () => {
  const valid = buildRunEvent({
    phase: 'triage',
    kind: 'issue',
    number: 7,
    startedAt: 1_700_000_000_000,
    endedAt: 1_700_000_001_000,
  });
  const leaked = { ...valid, diff: 'secret code', authorLogin: 'alice' };
  const result = validateRunEvent(leaked);
  assert.equal(result.valid, false);
  assert.ok(result.errors.some(e => e.includes('unexpected property: diff')));
  assert.ok(result.errors.some(e => e.includes('unexpected property: authorLogin')));
});

test('validateRunEvent enforces nested additionalProperties, types, lengths, and status uniqueness', () => {
  const valid = buildRunEvent({
    phase: 'ai-review',
    kind: 'pr',
    number: 9,
    repository: { id: 10, ownerId: 20 },
    findings: [{ id: 'secret-token', severity: 'blocking', isNew: true }],
    size: { label: 'S', lines: 12 },
    usage: [{ model: 'gpt-6-luna', provider: 'openai', usage: { input: 1000, output: 200 } }],
    startedAt: 1_700_000_000_000,
    endedAt: 1_700_000_001_000,
  });

  // Nested extra keys in author, repository, findings, counts, engine, size, usage must be rejected.
  const nestedLeaks = [
    { ...valid, author: { ...valid.author, login: 'alice' } },
    { ...valid, repository: { ...valid.repository, fullName: 'org/private' } },
    { ...valid, findings: [{ ...valid.findings[0], diff: '+secret' }] },
    { ...valid, counts: { ...valid.counts, extra: 1 } },
    { ...valid, engine: { ...valid.engine, host: 'internal' } },
    { ...valid, size: { ...valid.size, note: 'too big' } },
    { ...valid, usage: { ...valid.usage, prompt: 'raw code' } },
  ];
  for (const payload of nestedLeaks) {
    const res = validateRunEvent(payload);
    assert.equal(res.valid, false, `expected nested extra key to fail: ${JSON.stringify(payload)}`);
  }

  // Unbounded strings, invalid state/defaultBranch, duplicate status, and missing required fields must fail.
  assert.equal(validateRunEvent({ ...valid, language: 'x'.repeat(81) }).valid, false);
  assert.equal(validateRunEvent({ ...valid, state: 'invalid' }).valid, false);
  assert.equal(validateRunEvent({ ...valid, defaultBranch: 'yes' }).valid, false);
  assert.equal(validateRunEvent({ ...valid, status: ['needs-info', 'needs-info'] }).valid, false);
  assert.equal(validateRunEvent({ ...valid, at: 'not-a-timestamp' }).valid, false);
  const missingAuthor = { ...valid };
  delete missingAuthor.author;
  assert.equal(validateRunEvent(missingAuthor).valid, false);
  const missingLanguage = { ...valid };
  delete missingLanguage.language;
  assert.equal(validateRunEvent(missingLanguage).valid, false);

  // defaultBranch may be omitted (absent before 1.15.0).
  const withoutDefaultBranch = { ...valid };
  delete withoutDefaultBranch.defaultBranch;
  assert.deepEqual(validateRunEvent(withoutDefaultBranch), { valid: true, errors: [] });
});

test('estimateCostUsd matches centinela-core pricing for gpt-6.2-sol, gpt-6-luna, and gemini-3.5-flash-lite', () => {
  // Standard-context tier (<=272k input).
  assert.equal(
    Number(
      estimateCostUsd({ model: 'gpt-6.2-sol', provider: 'openai', usage: { input: 200_000, output: 100_000 } })
        .usd.toFixed(6),
    ),
    1.4,
  );
  assert.equal(
    Number(
      estimateCostUsd({ model: 'gpt-6-luna', provider: 'openai', usage: { input: 200_000, output: 100_000 } })
        .usd.toFixed(6),
    ),
    0.07,
  );
  // Long-context tier (>272k input) for gpt-6.2-sol uses $4/1M input and $15/1M output.
  assert.equal(
    Number(
      estimateCostUsd({ model: 'gpt-6.2-sol', provider: 'openai', usage: { input: 300_000, output: 100_000 } })
        .usd.toFixed(6),
    ),
    2.7,
  );
  // gemini-3.5-flash-lite must match its dedicated $0.30/$2.50 rate, not generic flash-lite ($0.10/$0.40).
  assert.equal(
    estimateCostUsd({
      model: 'gemini-3.5-flash-lite',
      provider: 'gemini',
      usage: { input: 1_000_000, output: 1_000_000 },
    }).usd,
    2.8,
  );
});

test('package.json exports map has dedicated declaration files for subpaths', () => {
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  assert.equal(pkg.exports['./run-event'].types, './src/run-event.d.ts');
  assert.equal(pkg.exports['./pricing'].types, './src/pricing.d.ts');
  const runEventDts = readFileSync(new URL('../src/run-event.d.ts', import.meta.url), 'utf8');
  const pricingDts = readFileSync(new URL('../src/pricing.d.ts', import.meta.url), 'utf8');
  assert.ok(!runEventDts.includes('estimateCostUsd'));
  assert.ok(!runEventDts.includes('centinelaSchema'));
  assert.ok(pricingDts.includes('estimateCostUsd'));
});
