import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { checkPatterns, MAX_PATTERN_LINE_LENGTH } from '../src/lib/checks.mjs';
import { parseConfig, resolveConfig } from '../src/lib/config.mjs';
import { regexRisk } from '../src/lib/core.mjs';
import { planLearningUpdates, validateRegressionCandidates } from '../src/lib/learnings.mjs';
import { EXTRA_RULES, PACKS } from '../src/lib/packs.mjs';
import { runDoctorCli } from '../src/cli-doctor.mjs';
import { reviewLocalRepo, runReviewCli } from '../src/cli-review.mjs';

test('regexRisk flags patterns that can stall and backreferences', () => {
  const ambiguous = /repeated group/;
  const quantifiers = /consecutive quantifiers/;
  const risky = [
    ['(a+)+$', '', ambiguous],
    ['((a)+)+', '', ambiguous],
    ['(a?b?)+', '', ambiguous],
    ['(aa?)+$', '', ambiguous],
    ['(a|aa)*b', '', ambiguous],
    ['(?:ba?|a)+$', '', ambiguous],
    ['(?:x?(?:a|a))+$', '', ambiguous],
    ['(?=(a+)+$)', '', ambiguous],
    ['(a|A)+$', 'i', ambiguous],
    ['(?:\\u0061|a)+$', '', ambiguous],
    ['(a+){10}', '', quantifiers],
    ['(a{1,50}){50}', '', quantifiers],
    ['(a?){30}a{30}', '', quantifiers],
    ['.*a.*a.*ax', '', quantifiers],
    ['(\\w+)\\1', '', /backreference/],
    ['(?<a>\\w)\\k<a>', '', /backreference/],
    ['\\w{600}', '', /too large/],
    ['[unclosed', '', /Invalid regular expression/],
  ];
  for (const [pattern, flags, reason] of risky) {
    assert.match(regexRisk(pattern, flags) ?? 'no risk', reason, `/${pattern}/${flags}`);
  }
});

test('regexRisk accepts linear patterns and every built-in rule', () => {
  const linear = [
    ['console\\.log\\('],
    ['(?:\\r?\\n)+'],
    ['(?:\\w+\\.)*x'],
    ['(a|ab)+'],
    ['(?:[^"\\\\]|\\\\.)*"'],
    ['(?:\\d{1,3}\\.){3}\\d{1,3}'],
    ['(?:[0-9a-f]{40}\\s)+'],
    ['foo.*bar.*baz'],
    ['[a+]+'],
    ['[]a]'],
    ['(a|A)+$'],
    ['[\\p{ASCII}&&[a-z]]+', 'v'],
  ];
  const builtIn = [
    ...Object.values(PACKS).flatMap(pack => pack.rules),
    ...Object.values(EXTRA_RULES).flat(),
  ].flatMap(rule => [rule.pattern, rule.unless].filter(Boolean).map(re => [re.source, re.flags]));
  assert.ok(builtIn.length > 0);
  for (const [pattern, flags] of [...linear, ...builtIn]) {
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
  assert.match(warnings[0], /rules\.custom\[0\]\.pattern may cause catastrophic backtracking/);
  assert.match(warnings[1], /rules\.custom\[0\]\.unless may cause catastrophic backtracking/);
  assert.match(warnings[2], /rules\.custom\[1\]\.pattern may cause catastrophic backtracking/);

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

test('checkPatterns skips long lines for custom/suggestion rules, warns once, and keeps blocking built-ins active', () => {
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

  // One warning per skipped (file, line), even when multiple rules skip it.
  assert.equal(warnings.length, 2);
  assert.match(warnings[0], /src\/main\.js:1/);
  assert.match(warnings[1], /src\/minified\.js:1/);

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
      doctorJson.checks.some(c => c.name === 'config-regex' && c.status === 'warn' && /catastrophic backtracking/.test(c.detail))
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
