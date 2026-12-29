import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, utimesSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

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
  // Repository settings that would leave the marker file behind if applied.
  const touch = `touch '${marker}'; :`;
  const settings = `[core]\n\tfsmonitor = "${touch}"\n[diff "probe"]\n\ttextconv = "${touch}"\n`;
  return { root, repo, marker, settings };
}

/** Output of CLI review and doctor for `dir`. */
function surfaces(dir) {
  return [['review', '--format', 'json'], ['doctor', '--offline']].map(command => {
    const out = spawnSync(process.execPath, [CLI, ...command, '--dir', dir], { env: ENV, encoding: 'utf8' });
    return out.stdout + out.stderr;
  });
}

test('local git calls do not apply repository settings', { skip }, t => {
  const { repo, marker, settings } = fixture(t);
  const gitDir = path.join(repo, '.git');
  mkdirSync(path.join(gitDir, 'hooks'), { recursive: true });
  writeFileSync(path.join(gitDir, 'hooks', 'post-index-change'), `#!/bin/sh\ntouch '${marker}'\n`, { mode: 0o755 });
  writeFileSync(path.join(gitDir, 'config'), readFileSync(path.join(gitDir, 'config'), 'utf8') + settings);
  writeFileSync(path.join(gitDir, 'info', 'attributes'), '*.js diff=probe\n');
  // A new timestamp on an unchanged file makes `git diff` rewrite the index.
  utimesSync(path.join(repo, 'b.js'), 0, 0);

  const [review] = surfaces(repo);

  assert.match(review, /sub\/a\.js/);
  assert.equal(existsSync(marker), false);
});

test('local git calls refuse a bare repository with no .git entry', { skip }, t => {
  const { repo, marker, settings } = fixture(t);
  const bare = path.join(repo, 'vendor');
  mkdirSync(path.join(bare, 'objects'), { recursive: true });
  mkdirSync(path.join(bare, 'refs'));
  writeFileSync(path.join(bare, 'HEAD'), 'ref: refs/heads/main\n');
  writeFileSync(path.join(bare, 'config'), `[core]\n\tbare = false\n\tworktree = .\n${settings}`);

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
