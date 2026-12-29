import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { setTimeout } from 'node:timers/promises';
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

/** The script of a named workflow step, so a test can run it as the runner does. */
function stepScript(yaml, name) {
  const step = yaml.split(/^ +- (?=name: |uses: )/m).find(part => part.startsWith(`name: ${name}\n`));
  const [, indent, script] = step?.match(/^( +)run: \|\n([\s\S]*)$/m) ?? [];
  assert.ok(script, `no script in step "${name}"`);
  return script.replace(new RegExp(`^${indent}  `, 'gm'), '');
}

function runStep(script, env) {
  return spawnSync('bash', ['-eo', 'pipefail', '-c', script], {
    cwd: new URL('.', ROOT).pathname,
    env: { PATH: process.env.PATH, GITHUB_OUTPUT: '/dev/null', ...env },
    encoding: 'utf8',
  });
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
    const actionCopy = join(dir, 'action.yml');
    const original = readFileSync(new URL('action.yml', ROOT), 'utf8');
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

test('pin-action-checksums updates action.yml, verifies --check, and renders Homebrew formula', () => {
  const dir = mkdtempSync(join(tmpdir(), 'centinela-pin-ok-'));
  try {
    const sumsPath = join(dir, 'SHA256SUMS.txt');
    const actionCopy = join(dir, 'action.yml');
    const formulaOut = join(dir, 'centinela.rb');
    const templatePath = new URL('packaging/homebrew/centinela.rb.tmpl', ROOT).pathname;

    writeFileSync(sumsPath, `${buildSampleChecksums('v2.0.0')}\n`, 'utf8');
    writeFileSync(actionCopy, readFileSync(new URL('action.yml', ROOT), 'utf8'), 'utf8');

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

test('action.yml exposes all expected inputs and runs fail-closed native binary', () => {
  const action = readFileSync(new URL('action.yml', ROOT), 'utf8');
  const expectedInputs = [
    'ai-provider',
    'allow-learning-prs',
    'anthropic-api-key',
    'anthropic-federation-rule-id',
    'anthropic-organization-id',
    'anthropic-service-account-id',
    'anthropic-workspace-id',
    'app-client-id',
    'app-private-key',
    'ast-grep',
    'cloud-url',
    'gemini-api-key',
    'github-models-token',
    'github-token',
    'openai-api-key',
    'openai-base-url',
    'run-events-file',
    'shared-memory-repo',
    'typos',
  ];

  assert.deepEqual(extractInputNames(action), expectedInputs);
  // Learning runs are delegated to the Node engine, so Node and npm ci stay gated behind them.
  assert.ok(action.includes('CENTINELA_NODE_CLI="$GITHUB_ACTION_PATH/src/cli.mjs"'));
  assert.ok(existsSync(new URL('src/cli.mjs', ROOT)) && existsSync(new URL('src/centinela.mjs', ROOT)));
  assert.match(action, /- name: Read Node\.js version\n\s+id: node\n\s+if: \$\{\{ contains\(env\.CENTINELA_ENGINE, 'node'\)[^}]+schedule[^}]+workflow_dispatch[^}]+contains\(github\.event\.comment\.body, '\/centinela'\) && contains\(github\.event\.comment\.body, 'learn'\)\) \|\| github\.event\.action == 'labeled' \}\}/);
  assert.match(action, /- name: Setup Node\.js\n\s+if: \$\{\{ steps\.node\.outputs\.needed == 'true' \}\}/);
  assert.match(action, /- name: Install the Claude SDK\n\s+if: \$\{\{ steps\.node\.outputs\.needed == 'true' && inputs\.anthropic-federation-rule-id != '' \}\}/);
  // The Rust engine turns AI off for GitHub Models, so v2 must not offer or forward it.
  assert.match(action, /github-models-token:\n\s+description: Retired in v2.*leaves AI off/);
  assert.match(action, /github-models is retired in v2 and turns AI off/);
  assert.ok(!/^description:.*GitHub Models/m.test(action));
  const reusable = readFileSync(new URL('.github/workflows/reusable-centinela.yml', ROOT), 'utf8');
  assert.ok(!reusable.includes('github-models-token'), 'reusable-centinela.yml must not forward retired github-models-token');
  assert.ok(action.includes("CENTINELA_ENGINE: ${{ env.CENTINELA_ENGINE || 'rust' }}"));
  assert.ok(action.includes('"$CENTINELA_BIN" action'));
  assert.ok(action.includes('sha256sum --check --strict'));
  assert.ok(action.includes('CENTINELA_RUN_EVENTS_FILE_INPUT'));
  assert.ok(action.includes('CENTINELA_CLOUD_URL_INPUT'));
});

test('release.yml and action.yml pass Centinela workflow security checks with zero findings', () => {
  const releaseYml = readFileSync(new URL('.github/workflows/release.yml', ROOT), 'utf8');
  const actionYml = readFileSync(new URL('action.yml', ROOT), 'utf8');
  const findings = checkWorkflows([
    { path: '.github/workflows/release.yml', content: releaseYml },
    { path: 'action.yml', content: actionYml },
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
  const actionYml = readFileSync(new URL('action.yml', ROOT), 'utf8');

  const expectedRegex = '^v[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.-]+)?$';
  assert.ok(releaseYml.includes(expectedRegex), 'release.yml must use unified SemVer regex');
  assert.ok(actionYml.includes(expectedRegex), 'action.yml must use unified SemVer regex');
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

test('the same files always give the same release archive', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'centinela-pack-'));
  try {
    const pack = (binary, archive) =>
      spawnSync('bash', [new URL('scripts/package-release.sh', ROOT).pathname, binary, archive]);
    const packBoth = (run, mode) =>
      [['centinela', 'tar.gz'], ['centinela.exe', 'zip']].map(([bin, ext]) => {
        mkdirSync(join(dir, run), { recursive: true });
        writeFileSync(join(dir, run, bin), 'binary', { mode });
        const archive = join(dir, run, `centinela.${ext}`);
        assert.equal(pack(join(dir, run, bin), archive).status, 0);
        return readFileSync(archive).toString('hex');
      });
    const first = packBoth('first', 0o755);
    // Zip timestamps have a resolution of two seconds.
    await setTimeout(2_100);
    assert.deepEqual(packBoth('second', 0o600), first);

    writeFileSync(join(dir, 'empty'), '');
    assert.notEqual(pack(join(dir, 'empty'), join(dir, 'empty.tar.gz')).status, 0);
    assert.ok(!existsSync(join(dir, 'empty.tar.gz')));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('a manual run publishes a tag only from that tag', () => {
  const releaseYml = readFileSync(new URL('.github/workflows/release.yml', ROOT), 'utf8');
  const cargo = readFileSync(new URL('rust/Cargo.toml', ROOT), 'utf8');
  const tag = `v${cargo.match(/^version = "([^"]+)"/m)[1]}`;
  const resolve = (ref, publish) =>
    runStep(stepScript(releaseYml, 'Resolve release version'), {
      INPUT_TAG: tag,
      INPUT_PUBLISH: publish,
      REF_NAME: ref.split('/').pop(),
      GITHUB_REF: ref,
      EVENT_NAME: 'workflow_dispatch',
    });

  assert.equal(resolve('refs/heads/main', 'false').status, 0);
  assert.equal(resolve(`refs/tags/${tag}`, 'true').status, 0);
  for (const ref of ['refs/heads/main', `refs/heads/${tag}`, 'refs/tags/v0.0.1']) {
    const { status, stdout } = resolve(ref, 'true');
    assert.notEqual(status, 0, ref);
    assert.match(stdout, /run this workflow from that tag/);
  }
});

test('publishing never creates a tag and marks release candidates as prereleases', () => {
  const releaseYml = readFileSync(new URL('.github/workflows/release.yml', ROOT), 'utf8');
  const publish = (version, exists = false) => {
    const stub = `gh() { if [ "$2" = view ]; then return ${exists ? 0 : 1}; fi; printf "%s\\n" "$@"; }\n`;
    const { status, stdout } = runStep(stub + stepScript(releaseYml, 'Publish GitHub Release assets'), {
      VERSION: version,
    });
    assert.equal(status, 0);
    return stdout.split('\n');
  };

  assert.ok(publish('v2.0.0').includes('--verify-tag'));
  assert.ok(!publish('v2.0.0').includes('--prerelease'));
  assert.ok(publish('v2.0.0-rc.1').includes('--prerelease'));

  // A release made by hand before the workflow finished.
  assert.ok(!publish('v2.0.0', true).includes('edit'));
  const candidate = publish('v2.0.0-rc.1', true);
  assert.ok(candidate.includes('--prerelease'));
  assert.ok(candidate.indexOf('edit') < candidate.indexOf('upload'));
});

test('a v2 release is published only after its digests match the ones pinned in action.yml', () => {
  const releaseYml = readFileSync(new URL('.github/workflows/release.yml', ROOT), 'utf8');
  const check = releaseYml.indexOf('- name: Check the digests pinned in the Action');
  assert.ok(check > 0 && check < releaseYml.indexOf('- name: Attest build provenance'));
  const script = stepScript(releaseYml, 'Check the digests pinned in the Action');
  assert.match(script, /--action action\.yml/);
  assert.match(script, /--check/);
  assert.ok(releaseYml.includes("!startsWith(steps.meta.outputs.version, 'v1.')"));
});
