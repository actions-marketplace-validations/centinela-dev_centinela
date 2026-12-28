#!/usr/bin/env node
/**
 * Cross-runtime JSON parity harness comparing Node (`src/lib/*`) against Rust (`centinela bridge`).
 * Fails closed when the Rust binary is missing, when zero cases run, or on any output divergence.
 */
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { rulesVersion } from '../src/centinela.mjs';
import { resolveConfig } from '../src/lib/config.mjs';
import { detectLanguage, reviewKey, sha256 } from '../src/lib/core.mjs';
import { estimateCostUsd } from '../src/lib/providers.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const BIN_NAME = process.platform === 'win32' ? 'centinela.exe' : 'centinela';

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

export function buildParityCases() {
  const defaultConfig = resolveConfig({});
  const keyOrderA = { z: 1, a: { second: true, first: false } };
  const keyOrderB = { a: { first: false, second: true }, z: 1 };
  const before2027 = Date.UTC(2026, 11, 31, 23, 59, 59, 999);
  const at2027 = Date.UTC(2027, 0, 1, 0, 0, 0);

  return [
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
  ];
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
  for (const entry of cases) {
    const expected = entry.js();
    const actual = callRustBridge(bin, entry.op, entry.input);
    assert.deepStrictEqual(actual, expected, `Parity mismatch in "${entry.name}"`);
    passed++;
  }
  return { passed, total: cases.length, version: ping.version };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const build = process.argv.includes('--build');
  const summary = runParity({ build });
  console.log(`PASS parity-bridge: ${summary.passed}/${summary.total} cases matched (rust v${summary.version})`);
}
