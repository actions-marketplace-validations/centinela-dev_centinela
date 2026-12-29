/**
 * The one way the CLI runs git on a local repository: settings the repository supplies are
 * overridden, and a bare repository that git would only find by discovery is refused.
 */

import { closeSync, existsSync, lstatSync, openSync, readlinkSync, readSync, realpathSync, statSync } from 'node:fs';
import path from 'node:path';

// The command line outranks repository config. git before 2.38 ignores `safe.bareRepository`.
const OVERRIDES = ['-c', 'safe.bareRepository=explicit', '-c', 'core.fsmonitor=false', '-c', 'core.hooksPath=/dev/null'];

function readStart(file, length) {
  const fd = openSync(file, 'r');
  try {
    const buffer = Buffer.alloc(length);
    return buffer.toString('latin1', 0, readSync(fd, buffer, 0, length, 0));
  } finally {
    closeSync(fd);
  }
}

/** A valid `.git` directory, or a `gitdir:` file, so that a stray `.git` marks no root. */
function hasGitEntry(at) {
  const git = path.join(at, '.git');
  try {
    const stat = statSync(git);
    if (stat.isFile()) return readStart(git, 7) === 'gitdir:';
    const head = path.join(git, 'HEAD');
    const validHead = lstatSync(head).isSymbolicLink()
      ? readlinkSync(head).startsWith('refs/')
      : /^(ref:[\t\n\r ]*refs\/|[0-9a-fA-F]{40})/.test(readStart(head, 256));
    return validHead && statSync(path.join(git, 'objects')).isDirectory() && statSync(path.join(git, 'refs')).isDirectory();
  } catch {
    return false;
  }
}

// Looser than the `.git` test, so nothing git would accept as a bare repository slips through.
function looksBare(at) {
  const has = name => existsSync(path.join(at, name));
  return Boolean(lstatSync(path.join(at, 'HEAD'), { throwIfNoEntry: false })) &&
    (has('commondir') || (has('objects') && has('refs')));
}

/**
 * Why git must not run in `dir`, or `null`: discovery from there would reach a bare repository
 * before any `.git` entry. A repository named by `GIT_DIR` is the caller's choice, not discovered.
 */
export function gitRefusal(dir, env = process.env) {
  if (env.GIT_DIR !== undefined) return null;
  let at;
  try {
    at = realpathSync(dir);
  } catch {
    return null;
  }
  for (;;) {
    // Paths inside a `.git` directory belong to the work tree above it.
    if (!at.split(path.sep).includes('.git')) {
      if (hasGitEntry(at)) return null;
      if (looksBare(at)) {
        return `centinela: refusing the bare repository at ${at}: use a work tree with a .git entry, or set GIT_DIR`;
      }
    }
    const parent = path.dirname(at);
    if (parent === at) return null;
    at = parent;
  }
}

/** The full git argument list for `args`. */
export function gitArgs(args) {
  // The subcommand is the first argument after any `-c key=value` pairs.
  let at = 0;
  while (args[at] === '-c') at += 2;
  const patchFlags = ['diff', 'show', 'log'].includes(args[at]) ? ['--no-ext-diff', '--no-textconv'] : [];
  return [...OVERRIDES, ...args.slice(0, at + 1), ...patchFlags, ...args.slice(at + 1)];
}
