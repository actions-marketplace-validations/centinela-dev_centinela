import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { checkPatterns } from '../src/lib/checks.mjs';
import { parseConfig, resolveConfig } from '../src/lib/config.mjs';
import { MAX_PATTERN_LINE_LENGTH, regexRisk } from '../src/lib/core.mjs';
import {
  applySuppressions,
  planLearningUpdates,
  validateRegressionCandidates,
} from '../src/lib/learnings.mjs';
import { EXTRA_RULES, PACKS } from '../src/lib/packs.mjs';
import { runLearn } from '../src/centinela.mjs';
import { runDoctorCli } from '../src/cli-doctor.mjs';
import { reviewLocalRepo, runReviewCli } from '../src/cli-review.mjs';

test('regexRisk flags patterns that can stall and syntax it does not model', () => {
  const ambiguous = /repeated group/;
  const slow = /several quantifiers/;
  const risky = [
    ['(a+)+$', '', ambiguous],
    ['((a)+)+', '', ambiguous],
    ['(a?b?)+', '', ambiguous],
    ['(aa?)+$', '', ambiguous],
    ['(a|aa)*b', '', ambiguous],
    ['(?:x?(?:a|a))+$', '', ambiguous],
    ['(?=(a+)+$)', '', ambiguous],
    ['(a|A)+$', 'i', ambiguous],
    ['(a+){10}', '', ambiguous],
    ['(\\d|\\w){28}$', '', ambiguous],
    ['(a?){30}a{30}', '', ambiguous],
    ['(?:\\u5000a|\\u5000a\\u5000a)+$', '', ambiguous],
    ['(?:🚀|\\ud83d\\ude80)+x', '', ambiguous],
    ['(?:\\p{Script=Thai}|\\p{L})+$', 'u', ambiguous],
    [`${'a?'.repeat(28)}b`, '', slow],
    ['.*.*x', '', slow],
    ['\\w+_\\w+_id\\b', '', slow],
    ['.{0,50}\\w+-', '', slow],
    ['^(?:(?:(?:a?|b?|c?|d?|e?|f?)x){4}){3}$', '', slow],
    ['.*foo.*bar.*', '', slow],
    ['^(?:0|\\060)+$', '', /octal/],
    ['.*ab.*ab.*abx', '', slow],
    ['(?:ab)*(?:ab)*c', '', slow],
    ['(?:(?=.*x)a)*b', '', slow],
    ['(\\w+)\\1', '', /backreference/],
    ['(?<a>\\w)\\k<a>', '', /backreference/],
    ['(?i:(a|A)+)$', '', /inline flags/],
    ['(?<=a.*)b', '', /lookbehind/],
    ['(?:\\ud83d\\ude00|\\u{1f600})+$', 'u', /surrogate/],
    ['(?:[\\q{ab|a}]b?)+$', 'v', /set of strings/],
    ['[]a', '', /cannot check/],
    ['a'.repeat(501), '', /too large/],
    ['[unclosed', '', /Invalid regular expression/],
  ];
  for (const [pattern, flags, reason] of risky) {
    assert.match(regexRisk(pattern, flags) ?? 'no risk', reason, `/${pattern}/${flags}`);
  }
});

test('regexRisk accepts fast patterns and every built-in rule', () => {
  const fast = [
    ['console\\.log\\('],
    ['(?:\\r?\\n)+'],
    ['(?:\\w+\\.)*x'],
    ['(a|ab)+'],
    ['(?:[^"\\\\]|\\\\.)*"'],
    ['\\d{1,3}.\\d{1,3}.\\d{1,3}.\\d{1,3}'],
    ['(?:[0-9a-f]{40}\\s)+'],
    ['.{501,}'],
    ['^.*.*x'],
    ['foo.*bar'],
    ['.*console\\.log.*'],
    ['(?:(?!</script>).)*'],
    ['[a+]+'],
    ['(a|A)+$'],
    ['[[a-z]&&[b-y]]+', 'v'],
    ['(?:😀|a)+', 'u'],
  ];
  const builtIn = [
    ...Object.values(PACKS).flatMap(pack => pack.rules),
    ...Object.values(EXTRA_RULES).flat(),
  ].flatMap(rule => [rule.pattern, rule.unless].filter(Boolean).map(re => [re.source, re.flags]));
  assert.ok(builtIn.length > 0);
  for (const [pattern, flags] of [...fast, ...builtIn]) {
    assert.equal(regexRisk(pattern, flags), null, `/${pattern}/${flags ?? ''}`);
  }
});

test('learnings reject ReDoS regexes in regression validation, promotions, and direct candidates', () => {
  const validated = validateRegressionCandidates(
    {
      learnings: [
        {
          id: 'redos-nested',
          scope: 'repo',
          rule: 'Avoid nested quantifiers.',
          pattern: '(a+)+$',
          sourcePr: 10,
          regressedPr: 5,
        },
        {
          id: 'safe-console-log',
          scope: 'repo',
          rule: 'Avoid console.log in production code.',
          pattern: 'console\\.log\\(',
          sourcePr: 10,
          regressedPr: 5,
        },
      ],
    },
    {
      harvestedRegressions: [{ fixPr: { number: 10 }, regressedPr: { number: 5 } }],
      repoShort: 'app',
    }
  );
  const redosEntry = validated.learnings.find(l => l.id === 'redos-nested');
  const safeEntry = validated.learnings.find(l => l.id === 'safe-console-log');
  assert.equal(redosEntry.pattern, null);
  assert.equal(safeEntry.pattern, 'console\\.log\\(');

  const plan = planLearningUpdates({
    currentLocal: {
      learnings: [
        {
          id: 'stored-unsafe',
          scope: 'repo',
          paths: ['src/**'],
          category: 'convention',
          severity: 'maintainer',
          rule: 'Previously saved unsafe pattern.',
          pattern: '(a|aa)*b',
          status: 'active',
          stats: { byRepo: { app: { shown: 3, accepted: 3, dismissed: 0 } } },
        },
        {
          id: 'stored-safe',
          scope: 'repo',
          paths: ['src/**'],
          category: 'convention',
          severity: 'maintainer',
          rule: 'Previously saved safe pattern.',
          pattern: 'console\\.log\\(',
          status: 'active',
          stats: { byRepo: { app: { shown: 3, accepted: 3, dismissed: 0 } } },
        },
      ],
    },
    candidates: [
      {
        id: 'direct-unsafe',
        rule: 'Direct candidate with ReDoS.',
        paths: ['src/**'],
        pattern: '(\\w+)\\1',
        severity: 'maintainer',
      },
      {
        id: 'direct-safe',
        rule: 'Direct candidate with safe pattern.',
        paths: ['src/**'],
        pattern: 'debugger;',
        severity: 'maintainer',
      },
    ],
    repo: 'acme/app',
    config: resolveConfig({}),
  });
  assert.deepEqual(
    plan.promotions.map(p => p.id),
    ['stored-safe']
  );
  assert.equal(plan.addedLocal.find(l => l.id === 'direct-unsafe').pattern, null);
  assert.equal(plan.addedLocal.find(l => l.id === 'direct-safe').pattern, 'debugger;');
});

test('a learn run logs each pattern the safety check drops, without raw newlines', async () => {
  const learning = { scope: 'repo', category: 'convention', severity: 'maintainer', paths: ['src/**'] };
  const reply = {
    candidates: [{ ...learning, id: 'from-comment', rule: 'Avoid a.', pattern: '(a|aa)*b', sourcePr: 10 }],
    learnings: [
      { ...learning, id: 'from-regression', rule: 'Avoid b.', pattern: '(a+)+\n::error::x', sourcePr: 10, regressedPr: 5 },
      { ...learning, id: 'kept', rule: 'Avoid c.', pattern: 'debugger;', sourcePr: 10, regressedPr: 5 },
      { ...learning, id: 'invalid', rule: 'Avoid d.', pattern: '(\n::error::x', sourcePr: 10, regressedPr: 5 },
    ],
  };
  const model = {
    messages: { create: async () => ({ content: [{ type: 'text', text: JSON.stringify(reply) }] }) },
  };
  const stored = {
    ...learning,
    id: 'stored',
    rule: 'Avoid e.',
    pattern: '.*.*x',
    status: 'active',
    stats: { byRepo: { app: { shown: 3, accepted: 3, dismissed: 0 } } },
  };
  const pull = (number, title, body) => ({ number, title, body, merged_at: '2026-12-01T10:00:00Z' });
  const comment = {
    id: 1,
    user: { login: 'alice', type: 'User' },
    author_association: 'OWNER',
    path: 'src/a.js',
    body: 'Never use this call in server code, please.',
  };
  const lines = [];
  const plan = await runLearn({
    options: {
      client: {
        repository: async () => ({ default_branch: 'main', private: false }),
        closedPulls: async () => [pull(10, 'fix(core): fix regression in #5', ''), pull(5, 'feat: x', '')],
        openPulls: async () => [],
        pullFiles: async () => [],
        reviewComments: async () => [comment],
        tree: async () => [],
        fileAt: async file => (file.endsWith('learnings.json') ? JSON.stringify({ learnings: [stored, { ...stored, id: 'blank', pattern: '  ' }] }) : null),
      },
      config: resolveConfig({ maintainers: ['alice'] }),
      dryRun: true,
      repo: 'acme/app',
      botLogin: null,
      log: line => lines.push(line),
    },
    now: Date.parse('2026-12-02T00:00:00Z'),
    model,
  });
  assert.deepEqual(plan.promotions, []);
  assert.deepEqual(
    plan.addedLocal.concat(plan.addedShared.map(item => item.entry)).filter(l => l.pattern).map(l => l.id),
    ['kept']
  );
  assert.deepEqual(plan.droppedPatterns.map(({ id }) => id), [
    'stored',
    'from-comment',
    'from-regression',
    'invalid',
  ]);
  const logged = lines.filter(line => line.includes('not used'));
  assert.equal(logged.length, 4);
  assert.match(logged[0], /"stored" not used: "several quantifiers/);
  assert.match(logged[3], /"invalid" not used: "Invalid regular expression/);
  assert.ok(logged.every(line => !/[\n\r]/.test(line)));
});

test('resolveConfig and parseConfig warn on unsafe rules.custom without throwing', () => {
  const warnings = [];
  const cfg = resolveConfig(
    {
      rules: {
        custom: [
          {
            id: 'unsafe-both',
            severity: 'suggestion',
            message: 'Test rule',
            pattern: '(a+)+$',
            unless: '(a|aa)*b',
          },
          {
            id: 'unsafe-i-flag',
            severity: 'suggestion',
            message: 'Case-insensitive overlap',
            pattern: '(a|A)+$',
            flags: 'i',
          },
        ],
      },
    },
    { warn: msg => warnings.push(msg) }
  );
  assert.equal(cfg.rules.custom.length, 2);
  assert.equal(warnings.length, 3);
  assert.match(warnings[0], /rules\.custom\[0\]\.pattern may stall the review/);
  assert.match(warnings[1], /rules\.custom\[0\]\.unless may stall the review/);
  assert.match(warnings[2], /rules\.custom\[1\]\.pattern may stall the review/);

  // Silent when no warn callback is injected.
  assert.doesNotThrow(() =>
    parseConfig(
      JSON.stringify({
        rules: {
          custom: [{ id: 'unsafe', severity: 'suggestion', message: 'Test', pattern: '(a+)+$' }],
        },
      })
    )
  );
});

test('checkPatterns skips long lines for custom/suggestion rules, warns once per file, and keeps blocking built-ins active', () => {
  assert.equal(MAX_PATTERN_LINE_LENGTH, 2000);
  const warnings = [];
  const longPadding = ' '.repeat(10_000);
  const config = resolveConfig({
    rules: {
      custom: [
        {
          id: 'custom-one',
          severity: 'suggestion',
          message: 'First custom',
          paths: ['src/main.js'],
          pattern: 'needle',
        },
        {
          id: 'custom-two',
          severity: 'maintainer',
          message: 'Second custom',
          paths: ['src/main.js'],
          pattern: 'needle',
        },
      ],
    },
  });
  const builtInRules = [
    ...PACKS.electron.rules,
    ...EXTRA_RULES.comments,
  ];
  const findings = checkPatterns({
    config,
    rules: builtInRules,
    warn: msg => warnings.push(msg),
    files: [
      {
        filename: 'src/main.js',
        status: 'modified',
        patch: [
          '@@ -1,0 +1,3 @@',
          `+${longPadding}needle sandbox: false // AB-123`,
          '+const x = "needle";',
          '+const y = 1; // CD-456',
        ].join('\n'),
      },
      {
        filename: 'src/minified.js',
        status: 'modified',
        patch: [
          '@@ -1,0 +1,1 @@',
          `+${longPadding}// EF-789`,
        ].join('\n'),
      },
    ],
  });

  // One warning per file, even when several rules skip it.
  assert.equal(warnings.length, 2);
  assert.match(warnings[0], /1 line\(s\).*"src\/main\.js"/);
  assert.match(warnings[1], /"src\/minified\.js"/);

  // Built-in blocking rule still catches padded line.
  assert.ok(findings.some(f => f.id === 'electron-hardening' && f.file === 'src/main.js' && f.line === 1));
  // Short lines still trigger custom rules and built-in suggestion rules.
  assert.ok(findings.some(f => f.id === 'custom-one' && f.file === 'src/main.js' && f.line === 2));
  assert.ok(findings.some(f => f.id === 'custom-two' && f.file === 'src/main.js' && f.line === 2));
  assert.ok(findings.some(f => f.id === 'internal-comment-ref' && f.file === 'src/main.js' && f.line === 3));
  // Built-in suggestion rule was skipped on the long line without emitting pattern-line-too-long on minified.js.
  assert.ok(!findings.some(f => f.id === 'internal-comment-ref' && f.line === 1));
  assert.ok(!findings.some(f => f.id === 'pattern-line-too-long' && f.file === 'src/minified.js'));
  // Custom rule skip produces exactly one visible maintainer finding on main.js.
  const skippedFindings = findings.filter(f => f.id === 'pattern-line-too-long');
  assert.equal(skippedFindings.length, 1);
  assert.equal(skippedFindings[0].severity, 'maintainer');
  assert.equal(skippedFindings[0].file, 'src/main.js');
  assert.equal(skippedFindings[0].params.count, 1);
  assert.equal(skippedFindings[0].params.maxLength, 2000);
});

const skippedBy = (rules, filename = 'dist/a.js') => {
  const warnings = [];
  const findings = checkPatterns({
    config: resolveConfig({
      rules: { custom: rules.map(rule => ({ message: 'No.', pattern: 'needle', ...rule })) },
    }),
    rules: [],
    warn: msg => warnings.push(msg),
    files: [
      {
        filename,
        status: 'modified',
        patch: `@@ -1,0 +1,2 @@\n+${' '.repeat(2100)}needle\n+${' '.repeat(2100)}needle`,
      },
    ],
  });
  return { findings, warnings };
};

test('a skipped line keeps the highest severity among its rules, and never more', () => {
  const suggestion = { id: 'soft', severity: 'suggestion' };
  const blocking = { id: 'hard', severity: 'blocking' };
  assert.deepEqual(skippedBy([suggestion]).findings.map(f => f.severity), ['suggestion']);
  const [both] = skippedBy([suggestion, blocking]).findings;
  assert.equal(both.severity, 'blocking');
  assert.equal(both.params.count, 2);
  assert.deepEqual(both.params.rules, [suggestion, blocking]);
});

test('suppressing the skipped rules lowers and then removes the skipped-line finding', () => {
  const { findings } = skippedBy([
    { id: 'soft', severity: 'suggestion' },
    { id: 'hard', severity: 'blocking' },
  ]);
  const hard = { ruleId: 'hard', paths: ['dist/**'] };
  const [left] = applySuppressions(findings, [hard]);
  assert.equal(left.severity, 'suggestion');
  assert.deepEqual(left.params.rules.map(rule => rule.id), ['soft']);
  assert.deepEqual(applySuppressions(findings, [hard, { ruleId: 'soft', paths: [] }]), []);
  assert.deepEqual(applySuppressions(findings, [{ ruleId: 'hard', paths: ['src/**'] }]), findings);
  const sameId = [{ id: 'pattern-line-too-long', severity: 'blocking', params: { message: 'No.' }, file: 'a.js' }];
  assert.deepEqual(applySuppressions(sameId, [hard]), sameId);
});

test('a file name cannot start a new line in the skipped-line warning', () => {
  const { warnings } = skippedBy([{ id: 'soft', severity: 'suggestion' }], 'a\n::error::x\r.js');
  assert.equal(warnings.length, 1);
  assert.doesNotMatch(warnings[0], /[\n\r]/);
});

test('centinela review fails when a padded line hides a blocking rule', async () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'centinela-regex-pad-'));
  try {
    const configPath = path.join(dir, 'centinela.json');
    const custom = [{ id: 'no-drop', severity: 'blocking', message: 'No.', pattern: 'DROP TABLE' }];
    writeFileSync(configPath, JSON.stringify({ rules: { custom } }));
    const patch = `@@ -1,0 +1 @@\n+${' '.repeat(2000)}DROP TABLE x;`;
    const out = [];
    const exitCode = await runReviewCli(['--dir', dir, '--config', configPath], line => out.push(line), {
      warn: () => {},
      source: {
        root: dir,
        mode: 'working-tree',
        pullFiles: async () => [{ filename: 'a.sql', status: 'modified', patch }],
        tree: async () => ['a.sql'],
        fileAt: async () => null,
        repository: async () => ({ default_branch: 'main' }),
      },
    });
    assert.equal(exitCode, 1);
    assert.match(out.join('\n'), /no-drop/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('CLI JSON outputs stay clean when rules.custom triggers regex warnings', async () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'centinela-regex-cli-'));
  try {
    const configPath = path.join(dir, 'centinela.json');
    writeFileSync(
      configPath,
      JSON.stringify({
        rules: {
          custom: [{ id: 'unsafe', severity: 'suggestion', message: 'Boom', pattern: '(a+)+$' }],
        },
      })
    );

    // Doctor --json captures warning inside checks[].
    const doctorOut = [];
    runDoctorCli(['--dir', dir, '--config', configPath, '--offline', '--json'], line => doctorOut.push(line));
    const doctorJson = JSON.parse(doctorOut.join('\n'));
    assert.ok(
      doctorJson.checks.some(c => c.name === 'config-regex' && c.status === 'warn' && /may stall the review/.test(c.detail))
    );

    // reviewLocalRepo forwards warn to both loadLocalConfig and checkPatterns.
    const reviewWarnings = [];
    const reviewRes = await reviewLocalRepo({
      dir,
      configFile: configPath,
      warn: msg => reviewWarnings.push(msg),
      source: {
        root: dir,
        mode: 'working-tree',
        async pullFiles() {
          return [
            {
              filename: 'src/a.js',
              status: 'modified',
              patch: `@@ -1,0 +1,1 @@\n+${'x'.repeat(2500)}`,
            },
          ];
        },
        async tree() {
          return ['src/a.js'];
        },
        async fileAt() {
          return null;
        },
        async repository() {
          return { default_branch: 'main' };
        },
      },
    });
    assert.equal(reviewWarnings.length, 2);
    assert.ok(reviewRes.findings.some(f => f.id === 'pattern-line-too-long'));

    // runReviewCli --format json keeps stdout pure JSON.
    const reviewOut = [];
    const stderrWarnings = [];
    await runReviewCli(
      ['--dir', dir, '--config', configPath, '--format', 'json', '--no-fail'],
      line => reviewOut.push(line),
      {
        warn: msg => stderrWarnings.push(msg),
        source: {
          root: dir,
          mode: 'working-tree',
          async pullFiles() {
            return [{ filename: 'src/a.js', status: 'modified', patch: '@@ -1,0 +1,1 @@\n+const ok = 1;' }];
          },
          async tree() {
            return ['src/a.js'];
          },
          async fileAt() {
            return null;
          },
          async repository() {
            return { default_branch: 'main' };
          },
        },
      }
    );
    const parsed = JSON.parse(reviewOut.join('\n'));
    assert.ok(Array.isArray(parsed.findings));
    assert.equal(stderrWarnings.length, 1);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
