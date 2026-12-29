import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, utimesSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { diagnoseRepo } from '../src/cli-doctor.mjs';
import { searchPathOnly } from '../src/cli-git.mjs';
import { createGitLocalSource } from '../src/cli-review.mjs';

const CLI = fileURLToPath(new URL('../src/cli.mjs', import.meta.url));
const REFUSAL = /refusing the bare repository/;
const ENV = { ...process.env, GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1' };
delete ENV.GIT_DIR;
delete ENV.GIT_WORK_TREE;
const skip = process.platform === 'win32';

function git(cwd, ...args) {
  execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@example.com', '-c', 'commit.gpgsign=false', ...args], { cwd, env: ENV });
}

/** `repo` holds one commit and an uncommitted change to `sub/a.js`. */
function fixture(t) {
  const root = realpathSync(mkdtempSync(path.join(os.tmpdir(), 'centinela-git-')));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const repo = path.join(root, 'repo');
  const file = path.join(repo, 'sub', 'a.js');
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, 'export const a = 1;\n');
  writeFileSync(path.join(repo, 'b.js'), 'export const b = 1;\n');
  git(repo, 'init', '-q', '-b', 'main');
  git(repo, 'add', '.');
  git(repo, 'commit', '-q', '-m', 'init');
  writeFileSync(file, 'export const a = 22;\n');
  const marker = path.join(root, 'marker');
  return { root, repo, marker };
}

/** Repository settings that would leave the marker file behind if applied. */
function markerSettings(marker) {
  const touch = `touch '${marker}'; :`;
  return `[core]\n\tfsmonitor = "${touch}"\n[diff]\n\texternal = "${touch}"\n[diff "probe"]\n\ttextconv = "${touch}"\n` +
    `[hook "probe"]\n\tcommand = "${touch}"\n\tevent = post-index-change\n`;
}

/** Adds those settings to the repository at `gitDir`. */
function applySettings(gitDir, marker) {
  writeFileSync(path.join(gitDir, 'config'), readFileSync(path.join(gitDir, 'config'), 'utf8') + markerSettings(marker));
  mkdirSync(path.join(gitDir, 'info'), { recursive: true });
  writeFileSync(path.join(gitDir, 'info', 'attributes'), '*.js diff=probe\n');
}

/** A bare repository layout at `dir` that names itself as its work tree. */
function bareLayout(dir, marker) {
  mkdirSync(path.join(dir, 'objects'), { recursive: true });
  mkdirSync(path.join(dir, 'refs'));
  writeFileSync(path.join(dir, 'HEAD'), 'ref: refs/heads/main\n');
  writeFileSync(path.join(dir, 'config'), `[core]\n\tbare = false\n\tworktree = .\n${markerSettings(marker)}`);
}

/** Output of CLI review and doctor for `dir`. */
function surfaces(dir) {
  return [['review', '--format', 'json'], ['doctor', '--offline']].map(command => {
    const out = spawnSync(process.execPath, [CLI, ...command, '--dir', dir], { env: ENV, encoding: 'utf8' });
    return out.stdout + out.stderr;
  });
}

test('local git calls do not apply repository settings', { skip }, t => {
  const { repo, marker } = fixture(t);
  const gitDir = path.join(repo, '.git');
  mkdirSync(path.join(gitDir, 'hooks'), { recursive: true });
  writeFileSync(path.join(gitDir, 'hooks', 'post-index-change'), `#!/bin/sh\ntouch '${marker}'\n`, { mode: 0o755 });
  applySettings(gitDir, marker);
  // A new timestamp on an unchanged file makes `git diff` want to rewrite the index.
  utimesSync(path.join(repo, 'b.js'), 0, 0);

  const [review] = surfaces(repo);

  assert.match(review, /sub\/a\.js/);
  assert.doesNotMatch(review, /"b\.js"/);
  assert.equal(existsSync(marker), false);
});

test('local git calls do not apply submodule settings', { skip }, t => {
  const { root, repo, marker } = fixture(t);
  const lib = path.join(root, 'lib');
  mkdirSync(lib);
  writeFileSync(path.join(lib, 'l.js'), 'export const l = 1;\n');
  writeFileSync(path.join(lib, 'k.js'), 'export const k = 1;\n');
  git(lib, 'init', '-q', '-b', 'main');
  git(lib, 'add', '.');
  git(lib, 'commit', '-q', '-m', 'init');
  git(repo, '-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '../lib', 'lib');
  git(repo, 'commit', '-q', '-m', 'submodule');
  git(repo, 'config', 'diff.submodule', 'diff');
  const gitDir = path.join(repo, '.git', 'modules', 'lib');
  applySettings(gitDir, marker);
  writeFileSync(path.join(repo, 'lib', 'l.js'), 'export const l = 22;\n');
  utimesSync(path.join(repo, 'lib', 'k.js'), 0, 0);

  const [review] = surfaces(repo);

  assert.match(review, /"lib"/);
  assert.equal(existsSync(marker), false);
  for (const output of surfaces(gitDir)) assert.doesNotMatch(output, REFUSAL);
});

test('local git calls refuse a bare repository with no .git entry', { skip }, t => {
  const { repo, marker } = fixture(t);
  const bare = path.join(repo, 'vendor');
  bareLayout(bare, marker);

  for (const output of surfaces(bare)) assert.match(output, REFUSAL);
  // `GIT_OBJECT_DIRECTORY` can stand in for `objects`.
  rmSync(path.join(bare, 'objects'), { recursive: true });
  for (const output of surfaces(bare)) assert.match(output, REFUSAL);
  assert.equal(existsSync(marker), false);
});

test('only git storage is exempt from the check under a .git directory', { skip }, t => {
  const { repo, marker } = fixture(t);
  const gitDir = path.join(repo, '.git');
  git(repo, 'worktree', 'add', '-q', '../linked');
  for (const dir of [gitDir, path.join(gitDir, 'worktrees', 'linked')]) {
    for (const output of surfaces(dir)) assert.doesNotMatch(output, REFUSAL);
  }

  // A checkout that happens to live below `.git` is checked like any other.
  const checkout = path.join(gitDir, 'checkouts', 'copy');
  mkdirSync(checkout, { recursive: true });
  git(checkout, 'init', '-q', '-b', 'main');
  const bare = path.join(checkout, 'vendor');
  bareLayout(bare, marker);

  for (const output of surfaces(bare)) assert.match(output, REFUSAL);
  assert.equal(existsSync(marker), false);
});

test('a linked worktree and a subdirectory still review', { skip }, t => {
  const { root, repo } = fixture(t);
  git(repo, 'worktree', 'add', '-q', '../linked');
  writeFileSync(path.join(root, 'linked', 'sub', 'a.js'), 'export const a = 333;\n');

  for (const dir of [path.join(repo, 'sub'), path.join(root, 'linked', 'sub')]) {
    const outputs = surfaces(dir);
    for (const output of outputs) assert.doesNotMatch(output, REFUSAL);
    assert.match(outputs[0], /sub\/a\.js/);
  }
});

test('local git spawns keep Windows executable lookup out of the working directory', t => {
  const env = {};
  searchPathOnly(env);
  assert.deepEqual(env, { NoDefaultCurrentDirectoryInExePath: '1' });

  // Windows reads it from the spawning process, so the callers must set it on their own.
  const { repo } = fixture(t);
  const before = process.env.NoDefaultCurrentDirectoryInExePath;
  t.after(() => {
    if (before === undefined) delete process.env.NoDefaultCurrentDirectoryInExePath;
    else process.env.NoDefaultCurrentDirectoryInExePath = before;
  });
  for (const run of [() => createGitLocalSource({ dir: repo }), () => diagnoseRepo({ dir: repo, offline: true })]) {
    delete process.env.NoDefaultCurrentDirectoryInExePath;
    run();
    assert.equal(process.env.NoDefaultCurrentDirectoryInExePath, '1');
  }
});
