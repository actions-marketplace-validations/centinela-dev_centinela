import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import {
  REQUIRED_TARGETS,
  parseSha256Sums,
  renderHomebrewFormula,
  updateActionChecksumsContent,
} from '../scripts/pin-action-checksums.mjs';
import { checkWorkflows } from '../src/lib/workflows.mjs';

const ROOT = new URL('..', import.meta.url);
const PINNER_SCRIPT = new URL('../scripts/pin-action-checksums.mjs', import.meta.url).pathname;

function buildSampleChecksums(version = 'v2.0.0') {
  return REQUIRED_TARGETS.map((spec, idx) => {
    const hex = `${idx + 1}`.repeat(64);
    return `${hex}  centinela-${version}-${spec.target}.${spec.ext}`;
  }).join('\n');
}

function extractInputNames(actionYaml) {
  const inputsSection = actionYaml.split(/^runs:/m)[0].split(/^inputs:\s*$/m)[1] ?? '';
  return [...inputsSection.matchAll(/^  ([a-z0-9-]+):/gm)].map(m => m[1]).sort();
}

test('pin-action-checksums fails closed on empty, incomplete, or malformed SHA256SUMS', () => {
  assert.throws(() => parseSha256Sums(''), /empty/i);
  assert.throws(() => parseSha256Sums('   \n# comment only\n'), /No centinela release archive/i);

  // Missing one target fails closed.
  const partial = buildSampleChecksums('v2.0.0').split('\n').slice(0, -1).join('\n');
  assert.throws(() => parseSha256Sums(partial), /Missing required release targets/);

  // Short digest fails closed.
  const badDigest = buildSampleChecksums('v2.0.0').replace('1'.repeat(64), 'deadbeef');
  assert.throws(() => parseSha256Sums(badDigest), /Invalid SHA-256 digest/);

  // Mixed versions across targets fail closed.
  const mixed = buildSampleChecksums('v2.0.0').replace('v2.0.0-aarch64-apple-darwin', 'v2.0.1-aarch64-apple-darwin');
  assert.throws(() => parseSha256Sums(mixed), /Version mismatch/);
});

test('pin-action-checksums CLI exits non-zero and leaves target untouched on empty input', () => {
  const dir = mkdtempSync(join(tmpdir(), 'centinela-pin-'));
  try {
    const sumsPath = join(dir, 'SHA256SUMS.txt');
    const actionCopy = join(dir, 'action.v2.yml');
    const original = readFileSync(new URL('action.v2.yml', ROOT), 'utf8');
    writeFileSync(sumsPath, '', 'utf8');
    writeFileSync(actionCopy, original, 'utf8');

    assert.throws(
      () =>
        execFileSync(process.execPath, [PINNER_SCRIPT, '--checksums', sumsPath, '--action', actionCopy], {
          stdio: 'pipe',
        }),
      err => err.status !== 0 && /empty/i.test(String(err.stderr)),
    );
    assert.equal(readFileSync(actionCopy, 'utf8'), original);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('pin-action-checksums updates action.v2.yml, verifies --check, and renders Homebrew formula', () => {
  const dir = mkdtempSync(join(tmpdir(), 'centinela-pin-ok-'));
  try {
    const sumsPath = join(dir, 'SHA256SUMS.txt');
    const actionCopy = join(dir, 'action.v2.yml');
    const formulaOut = join(dir, 'centinela.rb');
    const templatePath = new URL('packaging/homebrew/centinela.rb.tmpl', ROOT).pathname;

    writeFileSync(sumsPath, `${buildSampleChecksums('v2.0.0')}\n`, 'utf8');
    writeFileSync(actionCopy, readFileSync(new URL('action.v2.yml', ROOT), 'utf8'), 'utf8');

    execFileSync(
      process.execPath,
      [
        PINNER_SCRIPT,
        '--checksums',
        sumsPath,
        '--version',
        'v2.0.0',
        '--action',
        actionCopy,
        '--homebrew-template',
        templatePath,
        '--homebrew-out',
        formulaOut,
      ],
      { stdio: 'pipe' },
    );

    const updatedAction = readFileSync(actionCopy, 'utf8');
    assert.ok(updatedAction.includes('CENTINELA_RELEASE_VERSION: v2.0.0 # pin:release-version'));
    assert.ok(!updatedAction.includes('UNPINNED'));

    // --check passes on pinned file and fails after tampering.
    execFileSync(
      process.execPath,
      [PINNER_SCRIPT, '--checksums', sumsPath, '--action', actionCopy, '--check'],
      { stdio: 'pipe' },
    );

    const formula = readFileSync(formulaOut, 'utf8');
    assert.ok(formula.includes('version "2.0.0"'));
    assert.ok(formula.includes('license "Apache-2.0"'));
    assert.ok(!/__[A-Z0-9_]+__/.test(formula));

    // Tampering breaks --check.
    writeFileSync(actionCopy, updatedAction.replace('1'.repeat(64), 'f'.repeat(64)), 'utf8');
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [PINNER_SCRIPT, '--checksums', sumsPath, '--action', actionCopy, '--check'],
          { stdio: 'pipe' },
        ),
      err => err.status !== 0,
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('renderHomebrewFormula rejects missing placeholders and updateActionChecksumsContent rejects missing markers', () => {
  const parsed = parseSha256Sums(buildSampleChecksums('v2.1.0'));
  assert.throws(() => renderHomebrewFormula('class Centinela < Formula\nend', parsed), /missing placeholder/i);
  assert.throws(() => updateActionChecksumsContent('name: broken\n', parsed), /missing CENTINELA_RELEASE_VERSION/i);
});

test('action.v2.yml maintains full input parity with action.yml and runs fail-closed native binary', () => {
  const v1 = readFileSync(new URL('action.yml', ROOT), 'utf8');
  const v2 = readFileSync(new URL('action.v2.yml', ROOT), 'utf8');

  assert.deepEqual(extractInputNames(v2), extractInputNames(v1));
  assert.ok(!v2.includes('setup-node'));
  assert.ok(!v2.includes('src/centinela.mjs'));
  assert.ok(v2.includes('CENTINELA_ENGINE: rust'));
  assert.ok(v2.includes('"$CENTINELA_BIN" action'));
  assert.ok(v2.includes('sha256sum --check --strict'));
  assert.ok(v2.includes('CENTINELA_RUN_EVENTS_FILE_INPUT'));
  assert.ok(v2.includes('CENTINELA_CLOUD_URL_INPUT'));
});

test('release.yml and action.v2.yml pass Centinela workflow security checks with zero findings', () => {
  const releaseYml = readFileSync(new URL('.github/workflows/release.yml', ROOT), 'utf8');
  const actionV2Yml = readFileSync(new URL('action.v2.yml', ROOT), 'utf8');
  const findings = checkWorkflows([
    { path: '.github/workflows/release.yml', content: releaseYml },
    { path: 'action.v2.yml', content: actionV2Yml },
  ]);
  assert.deepEqual(findings, []);
});

test('pin-action-checksums --check verifies Homebrew formula and rejects missing CLI option values', () => {
  const dir = mkdtempSync(join(tmpdir(), 'centinela-pin-hb-'));
  try {
    const sumsPath = join(dir, 'SHA256SUMS.txt');
    const formulaOut = join(dir, 'centinela.rb');
    const templatePath = new URL('packaging/homebrew/centinela.rb.tmpl', ROOT).pathname;

    writeFileSync(sumsPath, `${buildSampleChecksums('v2.0.0-rc-1')}\n`, 'utf8');

    execFileSync(
      process.execPath,
      [
        PINNER_SCRIPT,
        '--checksums',
        sumsPath,
        '--homebrew-template',
        templatePath,
        '--homebrew-out',
        formulaOut,
      ],
      { stdio: 'pipe' },
    );

    // --check passes on matching formula.
    execFileSync(
      process.execPath,
      [
        PINNER_SCRIPT,
        '--checksums',
        sumsPath,
        '--homebrew-template',
        templatePath,
        '--homebrew-out',
        formulaOut,
        '--check',
      ],
      { stdio: 'pipe' },
    );

    // Tampering formula breaks --check.
    const formula = readFileSync(formulaOut, 'utf8');
    writeFileSync(formulaOut, formula.replace('1'.repeat(64), 'e'.repeat(64)), 'utf8');
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [
            PINNER_SCRIPT,
            '--checksums',
            sumsPath,
            '--homebrew-template',
            templatePath,
            '--homebrew-out',
            formulaOut,
            '--check',
          ],
          { stdio: 'pipe' },
        ),
      err => err.status !== 0 && /formula.*match|mismatch/i.test(String(err.stderr)),
    );

    // Missing value for --version fails cleanly instead of consuming --check.
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [PINNER_SCRIPT, '--checksums', sumsPath, '--version', '--check'],
          { stdio: 'pipe' },
        ),
      err => err.status !== 0 && /missing value/i.test(String(err.stderr)),
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('release.yml enforces version regex consistency, Cargo.toml sync, no --clobber, and publish-gated attestations', () => {
  const releaseYml = readFileSync(new URL('.github/workflows/release.yml', ROOT), 'utf8');
  const actionV2Yml = readFileSync(new URL('action.v2.yml', ROOT), 'utf8');

  const expectedRegex = '^v[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.-]+)?$';
  assert.ok(releaseYml.includes(expectedRegex), 'release.yml must use unified SemVer regex');
  assert.ok(actionV2Yml.includes(expectedRegex), 'action.v2.yml must use unified SemVer regex');
  // The floating `v1` tag moves on every release and must not start a build.
  assert.match(releaseYml, /tags:\n\s+- 'v\[0-9\]\+\.\[0-9\]\+\.\[0-9\]\+\*'\n/);
  assert.ok(!releaseYml.includes('--clobber'), 'release.yml must not overwrite published assets with --clobber');
  assert.ok(releaseYml.includes('rust/Cargo.toml'), 'release.yml must verify tag against rust/Cargo.toml version');
  assert.match(
    releaseYml,
    /name:\s*Attest build provenance\s*\n\s*if:\s*\$\{\{\s*github\.event_name == 'push' \|\| inputs\.publish == true\s*\}\}/,
    'dry-run workflow_dispatch must not publish attestations',
  );
});
