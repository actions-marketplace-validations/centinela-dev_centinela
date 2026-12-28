#!/usr/bin/env node
/**
 * Cross-runtime JSON parity harness comparing Node (`src/lib/*`) against Rust (`centinela bridge`).
 * Verifies all 29 deterministic eval fixtures (100% precision/recall) and pure core contracts.
 * Fails closed when the Rust binary is missing, when zero cases run, or on any output divergence.
 */
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { evaluateCase } from '../evals/run-eval.mjs';
import { rulesVersion } from '../src/centinela.mjs';
import { policyCoversWorkflow, workflowEvents } from '../src/cli-doctor.mjs';
import { parseUnifiedDiff, unquoteGitPath } from '../src/cli-review.mjs';
import { checkIssue, checkPatterns, checkPullRequest, sizeOf } from '../src/lib/checks.mjs';
import { changedDependencies, pinnedVersion } from '../src/lib/enrich.mjs';
import { parseRemoteRef, resolveConfig } from '../src/lib/config.mjs';
import {
  addedLines,
  compareFindings,
  detectLanguage,
  escapeGlob,
  globToRegExp,
  markerFor,
  parseMarker,
  regexRisk,
  reviewKey,
  sanitizeProse,
  sections,
  sha256,
} from '../src/lib/core.mjs';
import {
  checkBranchState,
  checkCiFailures,
  checkMigrationCollisions,
  checkPrOverlap,
} from '../src/lib/hygiene.mjs';
import {
  applySuppressions,
  classifyScope,
  detectRegressionPulls,
  mergeLearningLayers,
  parseLearningsDoc,
  parseRegressionPull,
  planLearningUpdates,
  renderLearnCommandReply,
  renderLearningPrBody,
  sanitizeSharedCandidate,
  selectLearningsForFiles,
  validateRegressionCandidates,
} from '../src/lib/learnings.mjs';
import { applyStack, detectPacks, manifestPaths } from '../src/lib/packs.mjs';
import { estimateCostUsd } from '../src/lib/providers.mjs';
import { formatUsd, renderComment, resolveUiLanguage, tuCoverageGaps } from '../src/lib/render.mjs';
import { buildRunEvent, summarizeUsage } from '../src/lib/run-event.mjs';
import { findSecret } from '../src/lib/secrets.mjs';
import { findContributing, findTemplate, templateSections } from '../src/lib/template.mjs';
import {
  buildAgentPrompt,
  buildWalkthrough,
  classifyLayer,
  enforceCommentBudget,
  estimateEffort,
  extractExportedSignatures,
  isValidMermaid,
} from '../src/lib/walkthrough.mjs';
import { checkWorkflows, jobs, runLines, untrusted } from '../src/lib/workflows.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const BIN_NAME = process.platform === 'win32' ? 'centinela.exe' : 'centinela';

const EVAL_FIXTURE_FILES = [
  'evals/fixtures/puntovivo-cases.json',
  'evals/fixtures/regression-learning-cases.json',
  'evals/fixtures/glob-cases.json',
  'evals/fixtures/regex-safety-cases.json',
  'evals/fixtures/prose-cases.json',
];

function resolveRustBin() {
  const fromEnv = process.env.CENTINELA_RUST_BIN?.trim();
  if (fromEnv) return fromEnv;
  return path.join(ROOT, 'rust', 'target', 'debug', BIN_NAME);
}

function callRustBridge(bin, op, input = {}) {
  const res = spawnSync(bin, ['bridge'], {
    input: JSON.stringify({ op, input }),
    encoding: 'utf8',
    timeout: 15_000,
  });
  if (res.error) throw res.error;
  let parsed;
  try {
    parsed = JSON.parse(res.stdout.trim());
  } catch (err) {
    throw new Error(`rust bridge (${op}) returned invalid JSON: ${res.stdout || res.stderr} (${err.message})`);
  }
  if (res.status !== 0 || !parsed.ok) {
    throw new Error(`rust bridge (${op}) failed: ${parsed.error ?? res.stderr}`);
  }
  return parsed.result;
}

function liveRuleSources() {
  const srcDir = path.join(ROOT, 'src');
  const libDir = path.join(srcDir, 'lib');
  const files = [
    path.join(srcDir, 'centinela.mjs'),
    path.join(srcDir, 'defaults.json'),
    ...readdirSync(libDir)
      .filter(file => file.endsWith('.mjs'))
      .sort()
      .map(file => path.join(libDir, file)),
  ];
  return files.map(file => readFileSync(file, 'utf8'));
}

function normalizeJson(value) {
  return JSON.parse(JSON.stringify(value));
}

function stripUndefinedFields(value) {
  return normalizeJson(value);
}

function loadEvalFixtures() {
  return EVAL_FIXTURE_FILES.flatMap(rel =>
    JSON.parse(readFileSync(path.join(ROOT, rel), 'utf8'))
  );
}

export function buildParityCases() {
  const defaultConfig = resolveConfig({});
  const keyOrderA = { z: 1, a: { second: true, first: false } };
  const keyOrderB = { a: { first: false, second: true }, z: 1 };
  const before2027 = Date.UTC(2026, 11, 31, 23, 59, 59, 999);
  const at2027 = Date.UTC(2027, 0, 1, 0, 0, 0);

  const cases = [
    // --- Hashing & Language ---
    {
      name: 'sha256: empty string',
      op: 'sha256',
      input: { value: '' },
      js: () => sha256(''),
    },
    {
      name: 'sha256: Spanish accents and emoji',
      op: 'sha256',
      input: { value: 'centinela: código rápido 🛡️' },
      js: () => sha256('centinela: código rápido 🛡️'),
    },
    {
      name: 'rules_version: live src/ sources + default resolved config',
      op: 'rules_version',
      input: { sources: liveRuleSources(), config: defaultConfig },
      js: () => rulesVersion(defaultConfig),
    },
    {
      name: 'rules_version: key-order sensitivity (preserve_order A)',
      op: 'rules_version',
      input: { sources: ['a\n', 'b\n'], config: keyOrderA },
      js: () => sha256(['a\n', 'b\n', JSON.stringify(keyOrderA)].join('\0')),
    },
    {
      name: 'rules_version: key-order sensitivity (preserve_order B)',
      op: 'rules_version',
      input: { sources: ['a\n', 'b\n'], config: keyOrderB },
      js: () => sha256(['a\n', 'b\n', JSON.stringify(keyOrderB)].join('\0')),
    },
    {
      name: 'review_key: unsorted labels and null body',
      op: 'review_key',
      input: {
        rulesVersion: 'deadbeef',
        kind: 'pr',
        headSha: '1234567890abcdef',
        title: 'feat(rust): add parity bridge',
        body: null,
        labels: ['security', 'bug', 'CI'],
      },
      js: () =>
        reviewKey({
          rulesVersion: 'deadbeef',
          kind: 'pr',
          headSha: '1234567890abcdef',
          title: 'feat(rust): add parity bridge',
          body: null,
          labels: ['security', 'bug', 'CI'],
        }),
    },
    {
      name: 'detect_language: accented Spanish',
      op: 'detect_language',
      input: { texts: ['¿Cómo está el proyecto?', 'También pasos para reproducir'] },
      js: () => detectLanguage('¿Cómo está el proyecto?', 'También pasos para reproducir'),
    },
    {
      name: 'detect_language: English',
      op: 'detect_language',
      input: { texts: ['Steps to reproduce the issue when running tests'] },
      js: () => detectLanguage('Steps to reproduce the issue when running tests'),
    },
    {
      name: 'detect_language: tie defaults to English',
      op: 'detect_language',
      input: { texts: ['el the'] },
      js: () => detectLanguage('el the'),
    },
    {
      name: 'detect_language: accented substrings do not match whole words',
      op: 'detect_language',
      input: { texts: ['estándar quémalo'] },
      js: () => detectLanguage('estándar quémalo'),
    },

    // --- Pricing ---
    {
      name: 'estimate_cost_usd: gemini-3.8-flash before 2027-01-01',
      op: 'estimate_cost_usd',
      input: {
        model: 'gemini-3.8-flash',
        provider: 'gemini',
        usage: { input: 1_000_000, output: 1_000_000, cacheRead: 1_000_000, cacheWrite: 0 },
        now: before2027,
      },
      js: () =>
        estimateCostUsd({
          model: 'gemini-3.8-flash',
          provider: 'gemini',
          usage: { input: 1_000_000, output: 1_000_000, cacheRead: 1_000_000, cacheWrite: 0 },
          now: before2027,
        }),
    },
    {
      name: 'estimate_cost_usd: gemini-3.8-flash at 2027-01-01',
      op: 'estimate_cost_usd',
      input: {
        model: 'gemini-3.8-flash',
        provider: 'gemini',
        usage: { input: 1_000_000, output: 1_000_000, cacheRead: 1_000_000, cacheWrite: 0 },
        now: at2027,
      },
      js: () =>
        estimateCostUsd({
          model: 'gemini-3.8-flash',
          provider: 'gemini',
          usage: { input: 1_000_000, output: 1_000_000, cacheRead: 1_000_000, cacheWrite: 0 },
          now: at2027,
        }),
    },
    {
      name: 'estimate_cost_usd: gemini-4-helium',
      op: 'estimate_cost_usd',
      input: {
        model: 'gemini-4-helium',
        provider: 'gemini',
        usage: { input: 500_000, output: 200_000, cacheRead: 100_000 },
        now: before2027,
      },
      js: () =>
        estimateCostUsd({
          model: 'gemini-4-helium',
          provider: 'gemini',
          usage: { input: 500_000, output: 200_000, cacheRead: 100_000 },
          now: before2027,
        }),
    },
    {
      name: 'estimate_cost_usd: claude-haiku-5-5 long context threshold',
      op: 'estimate_cost_usd',
      input: {
        model: 'claude-haiku-5-5',
        provider: 'anthropic',
        usage: { input_tokens: 200_000, output_tokens: 10_000, cache_read_input_tokens: 0 },
        now: at2027,
      },
      js: () =>
        estimateCostUsd({
          model: 'claude-haiku-5-5',
          provider: 'anthropic',
          usage: { input_tokens: 200_000, output_tokens: 10_000, cache_read_input_tokens: 0 },
          now: at2027,
        }),
    },
    ...[
      'gpt-6.2-sol',
      'gpt-6-sol',
      'gpt-6.1-sol',
      'gpt-6.1-terra',
      'gpt-6-luna',
      'gpt-5.6-sol',
      'gpt-5.5-pro',
      'gpt-5.5',
      'gpt-5',
      'gpt-4.1',
      'gpt-4.1-mini',
      'gpt-4o-mini',
      'gemini-3.5-flash-lite',
      'gemini-2.5-flash-lite',
    ].flatMap(model =>
      [10_000, 300_000].map(tokens => {
        const usage = { input: tokens, output: 1_000, cacheRead: 2_000, cacheWrite: 3_000 };
        return {
          name: `estimate_cost_usd: ${model} at ${tokens} input tokens`,
          op: 'estimate_cost_usd',
          input: { model, usage, now: before2027 },
          js: () => estimateCostUsd({ model, usage, now: before2027 }),
        };
      })
    ),
    {
      name: 'estimate_cost_usd: unknown model fails closed to null usd',
      op: 'estimate_cost_usd',
      input: {
        model: 'custom-unlisted-model',
        provider: 'openai',
        usage: { input: 1000, output: 500 },
        now: at2027,
      },
      js: () =>
        estimateCostUsd({
          model: 'custom-unlisted-model',
          provider: 'openai',
          usage: { input: 1000, output: 500 },
          now: at2027,
        }),
    },

    // --- Config ---
    {
      name: 'resolve_config: defaults + sensitive floor + key order',
      op: 'resolve_config',
      input: { project: {} },
      js: () => {
        const warnings = [];
        const config = resolveConfig({}, { warn: w => warnings.push(w) });
        return { config, warnings };
      },
    },
    {
      name: 'resolve_config: overrides + ReDoS custom warnings',
      op: 'resolve_config',
      input: {
        project: {
          mode: 'team',
          language: { output: 'es', formality: 'tu' },
          paths: { sensitive: ['db/secrets/**'] },
          rules: {
            custom: [
              { id: 'slow', severity: 'suggestion', message: 'Avoid', pattern: '(a+)+$', unless: '(a|aa)*b' },
            ],
          },
        },
      },
      js: () => {
        const warnings = [];
        const config = resolveConfig(
          {
            mode: 'team',
            language: { output: 'es', formality: 'tu' },
            paths: { sensitive: ['db/secrets/**'] },
            rules: {
              custom: [
                { id: 'slow', severity: 'suggestion', message: 'Avoid', pattern: '(a+)+$', unless: '(a|aa)*b' },
              ],
            },
          },
          { warn: w => warnings.push(w) }
        );
        return { config, warnings };
      },
    },
    {
      name: 'resolve_config: rejects unknown top-level key',
      op: 'resolve_config',
      input: { project: { unknownKey: 1 } },
      js: () => {
        try {
          resolveConfig({ unknownKey: 1 });
          return { config: {} };
        } catch (err) {
          return { error: err.message };
        }
      },
    },
    {
      name: 'parse_remote_ref: owner/repo/path@ref',
      op: 'parse_remote_ref',
      input: { spec: 'acme/standards/centinela.json@v2' },
      js: () => parseRemoteRef('acme/standards/centinela.json@v2'),
    },

    // --- Glob & Regex Risk ---
    {
      name: 'glob_match: nested brace alternation + **',
      op: 'glob_match',
      input: { glob: '{{apps,packages}}/**/src/*.{ts,tsx}', file: 'packages/core/src/index.tsx' },
      js: () => globToRegExp('{{apps,packages}}/**/src/*.{ts,tsx}').test('packages/core/src/index.tsx'),
    },
    {
      name: 'glob_match: brackets literal and newlines spanned',
      op: 'glob_match',
      input: { glob: 'app/[locale]/**', file: 'app/[locale]/a\nb.tsx' },
      js: () => globToRegExp('app/[locale]/**').test('app/[locale]/a\nb.tsx'),
    },
    {
      name: 'escape_glob: special chars',
      op: 'escape_glob',
      input: { name: 'src/[id]/{a,b}*?.ts' },
      js: () => escapeGlob('src/[id]/{a,b}*?.ts'),
    },
    ...[
      ['(a+)+$', ''],
      ['(a|aa)*b', ''],
      ['(\\w+)\\1', ''],
      ['(?i:(a|A)+)$', ''],
      ['(?<=a.*)b', ''],
      ['.*.*x', ''],
      ['console\\.log\\(', ''],
      ['foo.*bar', ''],
      ['(?:🚀|\\ud83d\\ude80)+x', ''],
      ['(?:😀|a)+', 'u'],
      ['[[a-z]&&[b-y]]+', 'v'],
    ].map(([pattern, flags]) => ({
      name: `regex_risk: /${pattern}/${flags}`,
      op: 'regex_risk',
      input: { pattern, flags },
      js: () => regexRisk(pattern, flags),
    })),

    // --- Core diff, sections, templates, markers ---
    {
      name: 'added_lines: unified diff tracking',
      op: 'added_lines',
      input: { patch: '@@ -1,2 +10,3 @@\n ctx\n-old\n+added1\n+added2\n' },
      js: () => addedLines('@@ -1,2 +10,3 @@\n ctx\n-old\n+added1\n+added2\n'),
    },
    {
      name: 'sections: strips HTML comments and CRLF',
      op: 'sections',
      input: { body: '<!-- ignored -->\r\n## What\r\nAdds feature.\r\n### Why (v2)?\r\n<!-- prompt -->\r\nNeeded.' },
      js: () => [...sections('<!-- ignored -->\r\n## What\r\nAdds feature.\r\n### Why (v2)?\r\n<!-- prompt -->\r\nNeeded.')],
    },
    {
      name: 'template_sections: parses required vs optional',
      op: 'template_sections',
      input: {
        template: '## Summary\n<!-- describe -->\n## Notes (optional)\n<!-- opt -->\n## Rollout Plan\n<!-- explain -->\n',
      },
      js: () =>
        stripUndefinedFields(
          templateSections(
            '## Summary\n<!-- describe -->\n## Notes (optional)\n<!-- opt -->\n## Rollout Plan\n<!-- explain -->\n'
          )
        ),
    },
    {
      name: 'find_template & find_contributing: case-insensitive lookup',
      op: 'find_template',
      input: { paths: ['README.md', '.github/PULL_REQUEST_TEMPLATE.md'] },
      js: () => findTemplate(['README.md', '.github/PULL_REQUEST_TEMPLATE.md']),
    },
    {
      name: 'find_contributing: prefers root CONTRIBUTING.md',
      op: 'find_contributing',
      input: { paths: ['docs/CONTRIBUTING.md', 'contributing.md'] },
      js: () => findContributing(['docs/CONTRIBUTING.md', 'contributing.md']),
    },
    {
      name: 'marker_for & parse_marker: round-trip',
      op: 'parse_marker',
      input: {
        text: `${markerFor('deadbeef1234', { approved: 'cafe0001', tree: 'abcd9999', seen: ['1111aaaa', '2222bbbb'] })}\nhello`,
      },
      js: () =>
        parseMarker(
          `${markerFor('deadbeef1234', { approved: 'cafe0001', tree: 'abcd9999', seen: ['1111aaaa', '2222bbbb'] })}\nhello`
        ),
    },
    {
      name: 'compare_findings: marks new and counts resolved',
      op: 'compare_findings',
      input: {
        findings: [
          { id: 'secret', severity: 'blocking', params: {}, file: 'a.ts', line: 5 },
          { id: 'title', severity: 'blocking', params: {} },
        ],
        previousSeen: ['deadbeef', compareFindings([{ id: 'title', severity: 'blocking', params: {} }], null).seen[0]],
      },
      js: () => {
        const titleFp = compareFindings([{ id: 'title', severity: 'blocking', params: {} }], null).seen[0];
        return stripUndefinedFields(
          compareFindings(
            [
              { id: 'secret', severity: 'blocking', params: {}, file: 'a.ts', line: 5 },
              { id: 'title', severity: 'blocking', params: {} },
            ],
            ['deadbeef', titleFp]
          )
        );
      },
    },

    // --- Secrets ---
    {
      name: 'find_secret: Google AIza valid 39-char key',
      op: 'find_secret',
      input: { text: `key=${'AIza'}${'aB3dE5gH7jK9mN1pQ2rS4tU6vW8xY0zaB3d'}` },
      js: () => findSecret(`key=${'AIza'}${'aB3dE5gH7jK9mN1pQ2rS4tU6vW8xY0zaB3d'}`),
    },
    {
      name: 'find_secret: Google AIza 40-char rejected (no lookahead)',
      op: 'find_secret',
      input: { text: `key=${'AIza'}${'aB3dE5gH7jK9mN1pQ2rS4tU6vW8xY0zaB3dX'}` },
      js: () => findSecret(`key=${'AIza'}${'aB3dE5gH7jK9mN1pQ2rS4tU6vW8xY0zaB3dX'}`),
    },
    {
      name: 'find_secret: private key header',
      op: 'find_secret',
      input: { text: `${'-----BEGIN'} RSA PRIVATE KEY-----` },
      js: () => findSecret(`${'-----BEGIN'} RSA PRIVATE KEY-----`),
    },

    // --- Workflows ---
    {
      name: 'workflow_untrusted: bracket expression injection',
      op: 'workflow_untrusted',
      input: { text: `echo "\${{ github['event']['issue']['title'] }}"` },
      js: () => untrusted(`echo "\${{ github['event']['issue']['title'] }}"`),
    },
    {
      name: 'workflow_run_lines & jobs: block scalar + timeout',
      op: 'workflow_run_lines',
      input: { content: 'jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo hi\n          echo bye\n      - uses: actions/checkout@v4\n' },
      js: () => [...runLines('jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo hi\n          echo bye\n      - uses: actions/checkout@v4\n')].sort((a, b) => a - b),
    },
    {
      name: 'workflow_jobs: parses runs-on and timeout-minutes',
      op: 'workflow_jobs',
      input: { content: 'jobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n  lint:\n    runs-on: ubuntu-latest\n' },
      js: () =>
        jobs('jobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n  lint:\n    runs-on: ubuntu-latest\n').map(
          ({ name, line, runsOn, timeout }) => ({ name, line, runsOn, timeout })
        ),
    },
    {
      name: 'check_workflows: newly privileged workflow full scan + unpinned + write-all + timeout',
      op: 'check_workflows',
      input: {
        owner: 'acme',
        files: [
          {
            filename: '.github/workflows/ci.yml',
            status: 'modified',
            patch: '@@ -1,2 +1,4 @@\n+on: pull_request_target\n+permissions: write-all\n+      - uses: thirdparty/action@v1\n',
          },
        ],
        workflows: [
          {
            file: '.github/workflows/ci.yml',
            content:
              'on: pull_request_target\npermissions: write-all\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: thirdparty/action@v1\n      - run: echo "${{ github.event.pull_request.title }}"\n',
          },
        ],
      },
      js: () =>
        stripUndefinedFields(
          checkWorkflows({
            owner: 'acme',
            files: [
              {
                filename: '.github/workflows/ci.yml',
                status: 'modified',
                patch: '@@ -1,2 +1,4 @@\n+on: pull_request_target\n+permissions: write-all\n+      - uses: thirdparty/action@v1\n',
              },
            ],
            workflows: [
              {
                file: '.github/workflows/ci.yml',
                content:
                  'on: pull_request_target\npermissions: write-all\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: thirdparty/action@v1\n      - run: echo "${{ github.event.pull_request.title }}"\n',
              },
            ],
          })
        ),
    },

    // --- Packs ---
    {
      name: 'detect_packs: electron + react + go + rust + skips fixtures manifests',
      op: 'detect_packs',
      input: {
        paths: ['package.json', 'go.mod', 'Cargo.toml', 'test/fixtures/package.json'],
        manifests: [{ dependencies: { react: '^19.0.0' }, devDependencies: { electron: '^35.0.0' } }],
      },
      js: () =>
        detectPacks({
          paths: ['package.json', 'go.mod', 'Cargo.toml', 'test/fixtures/package.json'],
          manifests: [{ dependencies: { react: '^19.0.0' }, devDependencies: { electron: '^35.0.0' } }],
        }),
    },
    {
      name: 'manifest_paths: filters fixtures and deep paths',
      op: 'manifest_paths',
      input: { paths: ['package.json', 'apps/web/package.json', 'test/fixtures/package.json', 'a/b/c/package.json'], limit: 12 },
      js: () => manifestPaths(['package.json', 'apps/web/package.json', 'test/fixtures/package.json', 'a/b/c/package.json'], 12),
    },

    // --- Checks (PR + Issue + Patterns) ---
    {
      name: 'size_of: ignores lockfiles and picks bucket',
      op: 'size_of',
      input: {
        files: [
          { filename: 'package-lock.json', additions: 5000, deletions: 0 },
          { filename: 'src/app.ts', additions: 45, deletions: 10 },
        ],
        config: defaultConfig,
      },
      js: () =>
        sizeOf(
          [
            { filename: 'package-lock.json', additions: 5000, deletions: 0 },
            { filename: 'src/app.ts', additions: 45, deletions: 10 },
          ],
          defaultConfig
        ),
    },
    {
      name: 'check_patterns: long-line skip warning sanitizes filename newline',
      op: 'check_patterns',
      input: {
        config: resolveConfig({
          rules: {
            custom: [{ id: 'custom-a', severity: 'blocking', message: 'Avoid', pattern: 'needle' }],
          },
        }),
        packs: ['swift'],
        files: [
          {
            filename: 'Sources/bad\nname.swift',
            status: 'modified',
            patch: `@@ -1,0 +1,2 @@\n+${' '.repeat(2010)}needle\n+sleep(5)\n`,
          },
        ],
      },
      js: () => {
        const cfg = resolveConfig({
          rules: {
            custom: [{ id: 'custom-a', severity: 'blocking', message: 'Avoid', pattern: 'needle' }],
          },
        });
        const applied = applyStack(cfg, { packs: ['swift'], paths: [] });
        const warnings = [];
        const findings = checkPatterns({
          files: [
            {
              filename: 'Sources/bad\nname.swift',
              status: 'modified',
              patch: `@@ -1,0 +1,2 @@\n+${' '.repeat(2010)}needle\n+sleep(5)\n`,
            },
          ],
          config: applied.config,
          rules: applied.rules,
          warn: w => warnings.push(w),
        });
        return stripUndefinedFields({ findings, warnings });
      },
    },
    {
      name: 'check_pull_request: Spanish dialect + glossary + identity + dependencies',
      op: 'check_pull_request',
      input: {
        title: 'feat(i18n): add copy',
        body: '## What\nAdds strings.\n',
        author: 'external-dev',
        repo: 'acme/app',
        config: resolveConfig({
          maintainers: ['alice'],
          language: { spanishRegister: { paths: ['locales/es.json'], register: 'usted' } },
        }),
        files: [
          {
            filename: 'locales/es.json',
            status: 'modified',
            additions: 2,
            deletions: 0,
            patch: '@@ -1,0 +1,2 @@\n+"greet": "Vos podés abrir tu cuenta",\n+"term": "Usar cliente legacy",\n',
          },
        ],
        commits: [
          { sha: 'abcdef123456', message: 'feat: work\n\nCo-Authored-By: alice <a@example.com>', authorLogin: 'external-dev', committerLogin: 'external-dev', verified: false },
        ],
        dependencies: [
          { name: 'gpl-pkg', version: '1.0.0', license: 'GPL-3.0', ageDays: 100 },
          { name: 'fresh-pkg', version: '0.1.0', license: 'MIT', ageDays: 2 },
        ],
        glossary: { es: [{ avoid: 'legacy', prefer: 'heredado', paths: ['locales/**'] }] },
      },
      js: () => {
        const config = resolveConfig({
          maintainers: ['alice'],
          language: { spanishRegister: { paths: ['locales/es.json'], register: 'usted' } },
        });
        return stripUndefinedFields(
          checkPullRequest({
            title: 'feat(i18n): add copy',
            body: '## What\nAdds strings.\n',
            author: 'external-dev',
            repo: 'acme/app',
            config,
            rules: [],
            files: [
              {
                filename: 'locales/es.json',
                status: 'modified',
                additions: 2,
                deletions: 0,
                patch: '@@ -1,0 +1,2 @@\n+"greet": "Vos podés abrir tu cuenta",\n+"term": "Usar cliente legacy",\n',
              },
            ],
            commits: [
              { sha: 'abcdef123456', message: 'feat: work\n\nCo-Authored-By: alice <a@example.com>', authorLogin: 'external-dev', committerLogin: 'external-dev', verified: false },
            ],
            dependencies: [
              { name: 'gpl-pkg', version: '1.0.0', license: 'GPL-3.0', ageDays: 100 },
              { name: 'fresh-pkg', version: '0.1.0', license: 'MIT', ageDays: 2 },
            ],
            glossary: { es: [{ avoid: 'legacy', prefer: 'heredado', paths: ['locales/**'] }] },
          })
        );
      },
    },
    {
      name: 'check_issue: bold headings + security hint + incomplete bug',
      op: 'check_issue',
      input: {
        title: 'XSS vulnerability crash when saving',
        body: '**Steps to reproduce**\n1. Click save\n\n**Expected behavior**\nSaves cleanly without error.\n\n**Actual behavior**\nNone',
        labels: ['bug'],
        config: defaultConfig,
      },
      js: () =>
        stripUndefinedFields(
          checkIssue({
            title: 'XSS vulnerability crash when saving',
            body: '**Steps to reproduce**\n1. Click save\n\n**Expected behavior**\nSaves cleanly without error.\n\n**Actual behavior**\nNone',
            labels: ['bug'],
            config: defaultConfig,
          })
        ),
    },

    // --- Hygiene ---
    {
      name: 'hygiene_all: conflicts, behind, migrations, overlap, CI annotations',
      op: 'hygiene_all',
      input: {
        pr: { mergeable: false, base: { ref: 'main' } },
        behindBy: 25,
        number: 10,
        files: [{ filename: 'db/migrations/0003_add.sql', status: 'added' }],
        basePaths: ['db/migrations/0004_latest.sql'],
        commits: [{ sha: '111', message: 'feat(auth): refresh expired oauth tokens cleanly' }],
        openPulls: [{ number: 9, title: 'feat(auth): refresh expired oauth tokens cleanly', draft: false }],
        checkRuns: [
          {
            name: 'unit-tests',
            status: 'completed',
            conclusion: 'failure',
            html_url: 'https://ci.example/1',
            annotations: [{ path: 'src/a.ts', start_line: 12, message: 'expected 1 got 2', annotation_level: 'failure' }],
          },
          { name: 'centinela', status: 'completed', conclusion: 'failure' },
        ],
        config: resolveConfig({ hygiene: { maxBehindCommits: 10 } }),
      },
      js: () => {
        const config = resolveConfig({ hygiene: { maxBehindCommits: 10 } });
        return stripUndefinedFields([
          ...checkBranchState({ pr: { mergeable: false, base: { ref: 'main' } }, behindBy: 25, config }),
          ...checkMigrationCollisions({
            files: [{ filename: 'db/migrations/0003_add.sql', status: 'added' }],
            basePaths: ['db/migrations/0004_latest.sql'],
            config,
          }),
          ...checkPrOverlap({
            number: 10,
            commits: [{ sha: '111', message: 'feat(auth): refresh expired oauth tokens cleanly' }],
            openPulls: [{ number: 9, title: 'feat(auth): refresh expired oauth tokens cleanly', draft: false }],
            config,
          }),
          ...checkCiFailures({
            checkRuns: [
              {
                name: 'unit-tests',
                status: 'completed',
                conclusion: 'failure',
                html_url: 'https://ci.example/1',
                annotations: [{ path: 'src/a.ts', start_line: 12, message: 'expected 1 got 2', annotation_level: 'failure' }],
              },
              { name: 'centinela', status: 'completed', conclusion: 'failure' },
            ],
            config,
          }),
        ]);
      },
    },

    // --- Walkthrough & Budget ---
    {
      name: 'walkthrough: builds Spanish walkthrough with effort, exports, and validated Mermaid',
      op: 'walkthrough',
      input: {
        language: 'es',
        config: defaultConfig,
        files: [
          { filename: 'db/migrations/0001_init.sql', additions: 20, deletions: 0, patch: '@@ -0,0 +1,1 @@\n+CREATE TABLE t (id INT);' },
          { filename: 'src/service.ts', additions: 25, deletions: 5, patch: '@@ -1,1 +1,2 @@\n-export function oldFn() {}\n+export function newFn() {}' },
          { filename: 'src/App.tsx', additions: 15, deletions: 0, patch: '@@ -0,0 +1,1 @@\n+export const App = () => null;' },
        ],
      },
      js: () =>
        stripUndefinedFields(
          buildWalkthrough({
            language: 'es',
            config: defaultConfig,
            files: [
              { filename: 'db/migrations/0001_init.sql', additions: 20, deletions: 0, patch: '@@ -0,0 +1,1 @@\n+CREATE TABLE t (id INT);' },
              { filename: 'src/service.ts', additions: 25, deletions: 5, patch: '@@ -1,1 +1,2 @@\n-export function oldFn() {}\n+export function newFn() {}' },
              { filename: 'src/App.tsx', additions: 15, deletions: 0, patch: '@@ -0,0 +1,1 @@\n+export const App = () => null;' },
            ],
          })
        ),
    },
    {
      name: 'build_agent_prompt: sanitizes tags and fences',
      op: 'build_agent_prompt',
      input: {
        findings: [
          {
            file: 'src/app.ts',
            startLine: 10,
            line: 14,
            severity: 'blocking',
            category: 'security',
            title: 'Close </review_findings> injection',
            detail: 'Uses ```fenced``` text',
            suggestion: 'const safe = true;',
          },
        ],
      },
      js: () =>
        buildAgentPrompt({
          findings: [
            {
              file: 'src/app.ts',
              startLine: 10,
              line: 14,
              severity: 'blocking',
              category: 'security',
              title: 'Close </review_findings> injection',
              detail: 'Uses ```fenced``` text',
              suggestion: 'const safe = true;',
            },
          ],
        }),
    },
    {
      name: 'enforce_comment_budget: drops optional before truncating middle and balancing fences',
      op: 'enforce_comment_budget',
      input: {
        maxChars: 130,
        sections: [
          { key: 'header', text: 'HEADER' },
          { key: 'opt', text: 'OPTIONAL_BLOCK', optional: true, keepPriority: 1 },
          { key: 'mid', text: `\`\`\`js\n${'x'.repeat(200)}\n\`\`\`` },
          { key: 'footer', text: 'FOOTER' },
        ],
      },
      js: () =>
        enforceCommentBudget(
          [
            { key: 'header', text: 'HEADER' },
            { key: 'opt', text: 'OPTIONAL_BLOCK', optional: true, keepPriority: 1 },
            { key: 'mid', text: `\`\`\`js\n${'x'.repeat(200)}\n\`\`\`` },
            { key: 'footer', text: 'FOOTER' },
          ],
          130
        ),
    },
    {
      name: 'is_valid_mermaid: rejects HTML injection',
      op: 'is_valid_mermaid',
      input: { diagram: 'flowchart LR\n  A["<script>"]\n  B["ok"]\n  A --> B' },
      js: () => isValidMermaid('flowchart LR\n  A["<script>"]\n  B["ok"]\n  A --> B'),
    },

    // --- Learnings ---
    {
      name: 'classify_scope: private repo name isolation',
      op: 'classify_scope',
      input: {
        candidate: { rule: 'Never mutate SecretApp billing records directly.', paths: ['src/billing.ts'] },
        stacks: ['typescript'],
        isPrivate: true,
        shareScope: 'all',
        sharedIsPublic: true,
        privatePatterns: [],
        repoName: 'secretapp',
      },
      js: () =>
        classifyScope(
          { rule: 'Never mutate SecretApp billing records directly.', paths: ['src/billing.ts'] },
          {
            stacks: ['typescript'],
            isPrivate: true,
            shareScope: 'all',
            sharedIsPublic: true,
            privatePatterns: [],
            repoName: 'secretapp',
          }
        ),
    },
    ...[
      '!![a](u) !!![b](u) ![c](u)',
      '`` ` ``![a](u)` and `kept ![b](u) <td> @x`',
      '\\`![a](u)` and \\\\`kept ![b](u)`',
      'www.e.test/` ![a](u) ` and [l](/`) ![b](u) `',
      '[l](/u "`") ![a](u) `',
      `${'`'.repeat(81)}![a](u)${'`'.repeat(81)}`,
      'lone ` tick <b> @x\n  next line',
      'a `x\r\r![a](u)` b \v`c`\f www.e.test/\f` ![b](u) `\0\u0085',
      '&#64;x &#X40;x &commat;x @&#111;x &bad &#; R&D `&amp;`',
      'See [d](https://e.test/a) (or `npm i @s/p`), [e](u "t") `<b>` and [f](g(h) \'`\') `<i>`',
      '&lt;b> &#39;q&#39; &fjlig; &#0000064;x &#99999999999;x &#x1F6E1; [q](/?a=1&amp;b=2)',
      'a\u00a0\nb \x01\n\u00a0c \u2003\r\nd',
      '[l](/u "',
      '[l](/u "a\\" b") and [m]( /u (t) ) and [n](a b',
      '> - [`]: /u "`"',
      'tail \\\\\\',
      '\uFEFF\u0085 text \u2028`![a](u)`\u0085',
    ].map(text => ({
      name: `sanitize_prose: ${JSON.stringify(text.slice(0, 40))}`,
      op: 'sanitize_prose',
      input: { text, max: 400 },
      js: () => sanitizeProse(text, 400),
    })),
    {
      name: 'sanitize_shared_candidate: replaces private repo name and workspace prefix',
      op: 'sanitize_shared_candidate',
      input: {
        candidate: {
          id: 'r1',
          rule: 'In SecretApp, keep SecretApp2 untouched.',
          paths: ['apps/web/src/a.ts', 'packages/secretapp/foo.ts'],
          origin: { repo: 'secretapp', pr: 12 },
        },
        isPrivate: true,
        privatePatterns: [],
        repoName: 'secretapp',
      },
      js: () =>
        sanitizeSharedCandidate(
          {
            id: 'r1',
            rule: 'In SecretApp, keep SecretApp2 untouched.',
            paths: ['apps/web/src/a.ts', 'packages/secretapp/foo.ts'],
            origin: { repo: 'secretapp', pr: 12 },
          },
          { isPrivate: true, privatePatterns: [], repoName: 'secretapp' }
        ),
    },
    {
      name: 'apply_suppressions: lowers then removes pattern-line-too-long',
      op: 'apply_suppressions',
      input: {
        findings: [
          {
            id: 'pattern-line-too-long',
            severity: 'blocking',
            file: 'src/a.ts',
            params: {
              count: 1,
              maxLength: 2000,
              rules: [
                { id: 'r-block', severity: 'blocking' },
                { id: 'r-sugg', severity: 'suggestion' },
              ],
            },
          },
        ],
        suppressions: [{ id: 's1', ruleId: 'r-block', paths: ['src/**'] }],
      },
      js: () =>
        applySuppressions(
          [
            {
              id: 'pattern-line-too-long',
              severity: 'blocking',
              file: 'src/a.ts',
              params: {
                count: 1,
                maxLength: 2000,
                rules: [
                  { id: 'r-block', severity: 'blocking' },
                  { id: 'r-sugg', severity: 'suggestion' },
                ],
              },
            },
          ],
          [{ id: 's1', ruleId: 'r-block', paths: ['src/**'] }]
        ),
    },
    {
      name: 'render_learning_pr_body & render_learn_command_reply: Spanish tú parity',
      op: 'render_learn_command_reply',
      input: {
        repo: 'acme/app',
        language: 'es',
        formality: 'tu',
        localPrUrl: null,
        sharedPrUrl: null,
        plan: {
          addedLocal: [{ id: 'l1', category: 'security', rule: 'Evita @mention <script>', origin: { kind: 'regression', pr: 10, regressedPr: 5 } }],
          addedShared: [],
          retirements: [],
          promotions: [],
          regressions: [{ kind: 'revert', fixPr: { number: 10, title: 'Revert #5' }, regressedPr: { number: 5 }, paths: ['src/a.ts'] }],
          astGrepProposals: [{ rule: { id: 'no-eval', language: 'ts', severity: 'blocking', pattern: 'eval($X)', message: 'No eval' }, sourcePr: 10, regressedPr: 5 }],
          pathInstructionProposals: [{ entry: { paths: ['src/**'], instructions: 'Check auth' }, sourcePr: 10, regressedPr: 5 }],
          postMergeFixes: [],
        },
      },
      js: () =>
        renderLearnCommandReply(
          {
            addedLocal: [{ id: 'l1', category: 'security', rule: 'Evita @mention <script>', origin: { kind: 'regression', pr: 10, regressedPr: 5 } }],
            addedShared: [],
            retirements: [],
            promotions: [],
            regressions: [{ kind: 'revert', fixPr: { number: 10, title: 'Revert #5' }, regressedPr: { number: 5 }, paths: ['src/a.ts'] }],
            astGrepProposals: [{ rule: { id: 'no-eval', language: 'ts', severity: 'blocking', pattern: 'eval($X)', message: 'No eval' }, sourcePr: 10, regressedPr: 5 }],
            pathInstructionProposals: [{ entry: { paths: ['src/**'], instructions: 'Check auth' }, sourcePr: 10, regressedPr: 5 }],
            postMergeFixes: [],
          },
          { repo: 'acme/app', language: 'es', formality: 'tu', localPrUrl: null, sharedPrUrl: null }
        ),
    },

    // --- Run Event ---
    {
      name: 'build_run_event: full metadata-only event with dated Gemini pricing',
      op: 'build_run_event',
      input: {
        phase: 'ai-review',
        kind: 'pr',
        number: 42,
        headSha: 'abcdef1234567890',
        repository: { id: 1001, ownerId: 2002 },
        defaultBranch: true,
        engine: { version: '1.16.3', rules: 'deadbeef' },
        author: { association: 'FIRST_TIME_CONTRIBUTOR', login: 'alice', type: 'User', maintainer: false },
        language: 'es',
        mode: 'external',
        profile: 'chill',
        state: 'success',
        outcome: 'ok',
        approved: false,
        status: ['ready-for-maintainer', 'bogus'],
        findings: [{ id: 'secret', severity: 'blocking', isNew: true }],
        resolved: 2,
        size: { label: 'M', lines: 120 },
        usage: [{ model: 'gemini-3.8-flash', provider: 'gemini', usage: { input: 1000, output: 500 } }],
        startedAt: at2027 - 1500,
        endedAt: at2027,
      },
      js: () =>
        buildRunEvent({
          phase: 'ai-review',
          kind: 'pr',
          number: 42,
          headSha: 'abcdef1234567890',
          repository: { id: 1001, ownerId: 2002 },
          defaultBranch: true,
          engine: { version: '1.16.3', rules: 'deadbeef' },
          author: { association: 'FIRST_TIME_CONTRIBUTOR', login: 'alice', type: 'User', maintainer: false },
          language: 'es',
          mode: 'external',
          profile: 'chill',
          state: 'success',
          outcome: 'ok',
          approved: false,
          status: ['ready-for-maintainer', 'bogus'],
          findings: [{ id: 'secret', severity: 'blocking', isNew: true }],
          resolved: 2,
          size: { label: 'M', lines: 120 },
          usage: [{ model: 'gemini-3.8-flash', provider: 'gemini', usage: { input: 1000, output: 500 } }],
          startedAt: at2027 - 1500,
          endedAt: at2027,
        }),
    },

    // --- Render (EN, ES usted, ES tu) ---
    {
      name: 'tu_coverage_gaps: zero gaps in both runtimes',
      op: 'tu_coverage_gaps',
      input: {},
      js: () => tuCoverageGaps(),
    },
    {
      name: 'format_usd: sub-cent and regular values',
      op: 'format_usd',
      input: { value: 0.0025 },
      js: () => formatUsd(0.0025),
    },
    {
      name: 'resolve_ui_language: honors language.output override',
      op: 'resolve_ui_language',
      input: { title: 'Fix bug', body: 'Steps to reproduce', config: { language: { output: 'es' } } },
      js: () => resolveUiLanguage({ title: 'Fix bug', body: 'Steps to reproduce', config: { language: { output: 'es' } } }),
    },
    ...['en', 'es-usted', 'es-tu'].map(variant => {
      const language = variant === 'en' ? 'en' : 'es';
      const formality = variant === 'es-tu' ? 'tu' : 'usted';
      const cfg = resolveConfig({
        license: 'Apache-2.0',
        language: { formality },
        links: { security: 'SECURITY.md', rules: 'AGENTS.md' },
      });
      const input = {
        kind: 'pr',
        repo: 'acme/app',
        config: cfg,
        author: 'alice',
        findings: [
          { id: 'secret', severity: 'blocking', params: { provider: 'Google' }, file: 'src/a.ts', line: 12, isNew: true },
          { id: 'secret', severity: 'blocking', params: { provider: 'Google' }, file: 'src/b.ts', line: 20 },
          { id: 'workflow-pr-target-checkout', severity: 'maintainer', params: { via: 'computed' }, file: '.github/workflows/c.yml', line: 5 },
          { id: 'ci-failure', severity: 'suggestion', params: { checks: ['test'], total: 1, highlights: ['test: fail'] } },
        ],
        language,
        key: 'deadbeef1234',
        rulesVersion: '0123456789abcdef',
        approved: false,
        approvedSha: null,
        tree: null,
        seen: ['11223344'],
        resolved: 1,
        welcome: { link: 'CONTRIBUTING.md' },
        threadProgress: {
          sha: 'abc1234',
          resolvedNow: [{}],
          ownOpen: [
            { path: 'src/a.ts', line: 12, url: 'https://github.com/acme/app/pull/1#r1', isOutdated: false },
            { path: 'b.ts\n\n![x](u) `@org`', line: 1, url: null, isOutdated: false },
          ],
          otherOpen: [{ path: 'src/b.ts', line: 3, isOutdated: true }],
        },
        walkthrough: { markdown: '<details><summary>Walkthrough</summary></details>' },
        stack: ['electron', 'go'],
        aiBudgetNotice: { reason: 'monthly-budget', spentUsd: 0.02, limitUsd: 0.02 },
      };
      return {
        name: `render_comment: ${variant} full PR comment`,
        op: 'render_comment',
        input,
        js: () => renderComment(input),
      };
    }),

    // --- Pure CLI Helpers (event_policy, diff, enrich) ---
    {
      name: 'workflow_events: block map with list under event and comments',
      op: 'workflow_events',
      input: { text: 'on:\n  # pull_request_target:\n  schedule:\n  - cron: "0 9 * * *"\n  issues:\n' },
      js: () => workflowEvents('on:\n  # pull_request_target:\n  schedule:\n  - cron: "0 9 * * *"\n  issues:\n'),
    },
    {
      name: 'workflow_events: flow array trigger',
      op: 'workflow_events',
      input: { text: 'on: [pull_request_target, issues]\n' },
      js: () => workflowEvents('on: [pull_request_target, issues]\n'),
    },
    {
      name: 'policy_covers_workflow: braces and POSIX bracket class',
      op: 'policy_covers_workflow',
      input: {
        policy: { conditions: { workflow_path: { include: ['.github/workflows/[cx]entinela.{yml,yaml}'], exclude: [] } } },
        rel: '.github/workflows/centinela.yml',
      },
      js: () =>
        policyCoversWorkflow(
          { conditions: { workflow_path: { include: ['.github/workflows/[cx]entinela.{yml,yaml}'], exclude: [] } } },
          '.github/workflows/centinela.yml'
        ),
    },
    {
      name: 'policy_covers_workflow: exclude overrides ~ALL',
      op: 'policy_covers_workflow',
      input: {
        policy: { conditions: { workflow_path: { include: ['~ALL'], exclude: ['.github/workflows/centinela.yml'] } } },
        rel: '.github/workflows/centinela.yml',
      },
      js: () =>
        policyCoversWorkflow(
          { conditions: { workflow_path: { include: ['~ALL'], exclude: ['.github/workflows/centinela.yml'] } } },
          '.github/workflows/centinela.yml'
        ),
    },
    ...['**', '**/*.yml', '*/**', '?github/**', '[.]github/**', '*.github/**', '**/.github/**', '.github/**.yml', '.github/**'].map(
      glob => {
        const policy = { conditions: { workflow_path: { include: [glob] } } };
        const rel = '.github/workflows/centinela.yml';
        return {
          name: `policy_covers_workflow: ${glob} and leading dots`,
          op: 'policy_covers_workflow',
          input: { policy, rel },
          js: () => policyCoversWorkflow(policy, rel),
        };
      }
    ),
    {
      name: 'unquote_git_path: UTF-8 octal and tab escapes',
      op: 'unquote_git_path',
      input: { raw: '"caf\\303\\251\\tfile.js"' },
      js: () => unquoteGitPath('"caf\\303\\251\\tfile.js"'),
    },
    {
      name: 'parse_unified_diff: added, renamed, and binary entries',
      op: 'parse_unified_diff',
      input: {
        diff: 'diff --git a/old.ts b/new.ts\nrename from old.ts\nrename to new.ts\n--- a/old.ts\n+++ b/new.ts\n@@ -1,1 +1,2 @@\n-const a = 1;\n+const a = 2;\n+const b = 3;\n',
      },
      js: () =>
        parseUnifiedDiff(
          'diff --git a/old.ts b/new.ts\nrename from old.ts\nrename to new.ts\n--- a/old.ts\n+++ b/new.ts\n@@ -1,1 +1,2 @@\n-const a = 1;\n+const a = 2;\n+const b = 3;\n'
        ),
    },
    {
      name: 'changed_dependencies: direct deps and pnpm.overrides',
      op: 'changed_dependencies',
      input: {
        base: { dependencies: { a: '^1.0.0' }, pnpm: { overrides: { x: '1.0.0' } } },
        head: { dependencies: { a: '^1.0.0', b: '^2.1.0' }, pnpm: { overrides: { x: '1.0.1' } } },
      },
      js: () =>
        changedDependencies(
          { dependencies: { a: '^1.0.0' }, pnpm: { overrides: { x: '1.0.0' } } },
          { dependencies: { a: '^1.0.0', b: '^2.1.0' }, pnpm: { overrides: { x: '1.0.1' } } }
        ),
    },
    {
      name: 'pinned_version: semver vs workspace protocol',
      op: 'pinned_version',
      input: { spec: '^2.3.4-beta.1' },
      js: () => pinnedVersion('^2.3.4-beta.1'),
    },
    {
      name: 'pinned_version: workspace protocol returns null',
      op: 'pinned_version',
      input: { spec: 'workspace:*' },
      js: () => pinnedVersion('workspace:*'),
    },
  ];

  // Append all 27 deterministic eval fixtures from evals/fixtures/*.json.
  for (const fixture of loadEvalFixtures()) {
    cases.push({
      name: `eval_fixture: ${fixture.id}`,
      op: 'eval_case',
      input: fixture,
      isEval: true,
      js: () => evaluateCase(fixture),
    });
  }

  return cases;
}

export function runParity({ bin = resolveRustBin(), build = false, cases = buildParityCases() } = {}) {
  if (!Array.isArray(cases) || cases.length === 0) {
    throw new Error('parity-bridge: no parity cases to execute');
  }
  if (build || !existsSync(bin)) {
    const built = spawnSync('cargo', ['build', '--manifest-path', path.join(ROOT, 'rust', 'Cargo.toml'), '--bin', 'centinela'], {
      stdio: 'inherit',
    });
    if (built.status !== 0) {
      throw new Error(`parity-bridge: cargo build failed with exit code ${built.status}`);
    }
  }
  if (!existsSync(bin)) {
    throw new Error(`parity-bridge: Rust binary not found at ${bin}`);
  }

  const ping = callRustBridge(bin, 'ping', {});
  assert.equal(ping.engine, 'rust');

  let passed = 0;
  let evalCount = 0;
  let evalTp = 0;
  let evalFn = 0;
  let evalFp = 0;

  for (const entry of cases) {
    const expected = entry.js();
    const actual = callRustBridge(bin, entry.op, entry.input);
    assert.deepStrictEqual(actual, expected, `Parity mismatch in "${entry.name}"`);
    if (entry.isEval) {
      assert.equal(actual.passed, true, `Eval case failed in Rust: ${entry.name}`);
      evalCount++;
      evalTp += actual.truePositives.length;
      evalFn += actual.falseNegatives.length;
      evalFp += actual.falsePositives.length;
    }
    passed++;
  }

  const precision = evalTp + evalFp > 0 ? evalTp / (evalTp + evalFp) : 1;
  const recall = evalTp + evalFn > 0 ? evalTp / (evalTp + evalFn) : 1;
  if (evalCount > 0) {
    assert.equal(precision, 1, `Rust eval precision dropped below 100%: ${precision}`);
    assert.equal(recall, 1, `Rust eval recall dropped below 100%: ${recall}`);
  }

  return {
    passed,
    total: cases.length,
    evalCount,
    precision,
    recall,
    version: ping.version,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const build = process.argv.includes('--build');
  const summary = runParity({ build });
  const evalNote = summary.evalCount
    ? ` · evals ${summary.evalCount}/${summary.evalCount} (precision=${(summary.precision * 100).toFixed(1)}%, recall=${(summary.recall * 100).toFixed(1)}%)`
    : '';
  console.log(
    `PASS parity-bridge: ${summary.passed}/${summary.total} cases matched${evalNote} (rust v${summary.version})`
  );
}
