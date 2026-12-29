#!/usr/bin/env node
/**
 * Fail-closed supply-chain pinner for Centinela release archives.
 *
 * Parses a SHA256SUMS.txt file, validates that every required platform archive
 * is present with a well-formed 64-hex SHA-256 digest and consistent release
 * version, and atomically updates pinned checksums in action.v2.yml and/or
 * renders packaging/homebrew/centinela.rb.tmpl.
 */

import { readFileSync, renameSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const REQUIRED_TARGETS = Object.freeze([
  { target: 'x86_64-unknown-linux-musl', ext: 'tar.gz', envKey: 'SHA256_X86_64_UNKNOWN_LINUX_MUSL' },
  { target: 'aarch64-unknown-linux-musl', ext: 'tar.gz', envKey: 'SHA256_AARCH64_UNKNOWN_LINUX_MUSL' },
  { target: 'aarch64-apple-darwin', ext: 'tar.gz', envKey: 'SHA256_AARCH64_APPLE_DARWIN' },
  { target: 'x86_64-apple-darwin', ext: 'tar.gz', envKey: 'SHA256_X86_64_APPLE_DARWIN' },
  { target: 'x86_64-pc-windows-msvc', ext: 'zip', envKey: 'SHA256_X86_64_PC_WINDOWS_MSVC' },
]);

const HOMEBREW_TARGETS = Object.freeze([
  'aarch64-apple-darwin',
  'x86_64-apple-darwin',
  'aarch64-unknown-linux-musl',
  'x86_64-unknown-linux-musl',
]);

const SHA256_RE = /^[a-f0-9]{64}$/;
const VERSION_RE = /^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const TARGET_ALTERNATION = REQUIRED_TARGETS.map(t => t.target).join('|');
const ARCHIVE_RE = new RegExp(
  `^centinela-(v\\d+\\.\\d+\\.\\d+(?:-[0-9A-Za-z.-]+)?)-(${TARGET_ALTERNATION})\\.(tar\\.gz|zip)$`,
);

/**
 * Parses and validates SHA256SUMS.txt contents. Fails closed on empty input,
 * malformed digests, missing targets, duplicate conflicting entries, or
 * mismatched versions across archives.
 */
export function parseSha256Sums(rawText, { expectedVersion = null } = {}) {
  if (typeof rawText !== 'string' || rawText.trim().length === 0) {
    throw new Error('SHA256SUMS input is empty; refusing to pin checksums.');
  }

  if (expectedVersion !== null && !VERSION_RE.test(expectedVersion)) {
    throw new Error(`Invalid release version "${expectedVersion}"; expected semver tag like v2.0.0.`);
  }

  const byTarget = new Map();
  let detectedVersion = expectedVersion;

  const lines = rawText.split(/\r?\n/);
  let parsedEntries = 0;

  for (let i = 0; i < lines.length; i++) {
    const trimmed = lines[i].trim();
    if (!trimmed || trimmed.startsWith('#')) continue;

    const match = trimmed.match(/^([A-Fa-f0-9]+)\s+\*?(.+)$/);
    if (!match) {
      throw new Error(`Malformed SHA256SUMS line ${i + 1}: "${trimmed}"`);
    }

    const digest = match[1].toLowerCase();
    const rawFile = match[2].trim();
    const fileName = rawFile.replace(/^\.\//, '').split('/').pop();

    if (!SHA256_RE.test(digest)) {
      throw new Error(`Invalid SHA-256 digest on line ${i + 1} for "${fileName}": expected 64 hex chars.`);
    }

    const archiveMatch = fileName.match(ARCHIVE_RE);
    if (!archiveMatch) continue;

    parsedEntries++;
    const [, version, target, ext] = archiveMatch;
    const spec = REQUIRED_TARGETS.find(t => t.target === target);
    if (!spec) continue;

    if (spec.ext !== ext) {
      throw new Error(`Unexpected archive extension for ${target}: got .${ext}, expected .${spec.ext}.`);
    }

    if (detectedVersion === null) {
      detectedVersion = version;
    } else if (detectedVersion !== version) {
      throw new Error(
        `Version mismatch in SHA256SUMS: expected ${detectedVersion}, found ${version} (${fileName}).`,
      );
    }

    if (byTarget.has(target)) {
      const existing = byTarget.get(target);
      if (existing.digest !== digest) {
        throw new Error(`Conflicting SHA-256 digests for target ${target}.`);
      }
      continue;
    }

    byTarget.set(target, { target, ext, fileName, digest, envKey: spec.envKey });
  }

  if (parsedEntries === 0) {
    throw new Error('No centinela release archive entries found in SHA256SUMS input.');
  }

  const missing = REQUIRED_TARGETS.filter(spec => !byTarget.has(spec.target)).map(spec => spec.target);
  if (missing.length > 0) {
    throw new Error(`Missing required release targets in SHA256SUMS: ${missing.join(', ')}.`);
  }

  return {
    version: detectedVersion,
    checksums: Object.fromEntries(
      REQUIRED_TARGETS.map(spec => [spec.target, byTarget.get(spec.target).digest]),
    ),
    entries: REQUIRED_TARGETS.map(spec => byTarget.get(spec.target)),
  };
}

/**
 * Replaces the pinned release version and per-target SHA-256 values inside an
 * action YAML file. Fails closed if any expected pin marker is missing.
 */
export function updateActionChecksumsContent(actionYaml, { version, checksums }) {
  if (typeof actionYaml !== 'string' || actionYaml.trim().length === 0) {
    throw new Error('Action YAML content is empty.');
  }
  if (!VERSION_RE.test(version)) {
    throw new Error(`Invalid release version "${version}".`);
  }

  let next = actionYaml;

  const versionRe = /(CENTINELA_RELEASE_VERSION:\s*)([^\s#]+)(\s*#\s*pin:release-version)/g;
  const versionMatches = [...next.matchAll(versionRe)];
  if (versionMatches.length === 0) {
    throw new Error('Action YAML is missing CENTINELA_RELEASE_VERSION # pin:release-version marker.');
  }
  next = next.replace(versionRe, `$1${version}$3`);

  for (const spec of REQUIRED_TARGETS) {
    const digest = checksums[spec.target];
    if (!digest || !SHA256_RE.test(digest)) {
      throw new Error(`Missing or invalid SHA-256 digest for target ${spec.target}.`);
    }
    const marker = `pin:sha256:${spec.target}`;
    const lineRe = new RegExp(`(CENTINELA_${spec.envKey}:\\s*)([^\\s#]+)(\\s*#\\s*${marker})`, 'g');
    const matches = [...next.matchAll(lineRe)];
    if (matches.length === 0) {
      throw new Error(`Action YAML is missing marker "# ${marker}" for CENTINELA_${spec.envKey}.`);
    }
    next = next.replace(lineRe, `$1${digest}$3`);
  }

  return next;
}

/**
 * Renders the Homebrew formula template with concrete version and SHA-256 values.
 */
export function renderHomebrewFormula(templateText, { version, checksums }) {
  if (typeof templateText !== 'string' || templateText.trim().length === 0) {
    throw new Error('Homebrew template content is empty.');
  }
  if (!VERSION_RE.test(version)) {
    throw new Error(`Invalid release version "${version}".`);
  }

  const bareVersion = version.slice(1);
  let out = templateText.replaceAll('__VERSION__', bareVersion);

  for (const target of HOMEBREW_TARGETS) {
    const spec = REQUIRED_TARGETS.find(t => t.target === target);
    const digest = checksums[target];
    if (!digest || !SHA256_RE.test(digest)) {
      throw new Error(`Missing or invalid SHA-256 digest for Homebrew target ${target}.`);
    }
    const token = `__${spec.envKey}__`;
    if (!out.includes(token)) {
      throw new Error(`Homebrew template is missing placeholder ${token}.`);
    }
    out = out.replaceAll(token, digest);
  }

  const leftover = out.match(/__[A-Z0-9_]+__/g);
  if (leftover) {
    throw new Error(`Unresolved Homebrew template placeholders: ${leftover.join(', ')}.`);
  }

  return out;
}

function writeFileAtomic(filePath, content) {
  const tmpPath = join(dirname(filePath), `.${basename(filePath)}.tmp-${process.pid}`);
  writeFileSync(tmpPath, content, 'utf8');
  renameSync(tmpPath, filePath);
}

function requireOptionValue(argv, index, flag) {
  const value = argv[index + 1];
  if (value === undefined || value.startsWith('-')) {
    throw new Error(`Missing value for ${flag}.`);
  }
  return value;
}

function parseArgs(argv) {
  const opts = {
    checksumsPath: null,
    version: null,
    actionPath: null,
    homebrewTemplate: null,
    homebrewOut: null,
    checkOnly: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--checksums') {
      opts.checksumsPath = requireOptionValue(argv, i++, arg);
    } else if (arg === '--version') {
      opts.version = requireOptionValue(argv, i++, arg);
    } else if (arg === '--action') {
      opts.actionPath = requireOptionValue(argv, i++, arg);
    } else if (arg === '--homebrew-template') {
      opts.homebrewTemplate = requireOptionValue(argv, i++, arg);
    } else if (arg === '--homebrew-out') {
      opts.homebrewOut = requireOptionValue(argv, i++, arg);
    } else if (arg === '--check') opts.checkOnly = true;
    else if (arg === '--help' || arg === '-h') opts.help = true;
    else throw new Error(`Unknown argument: ${arg}`);
  }

  return opts;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    process.stdout.write(
      'Usage: node scripts/pin-action-checksums.mjs --checksums <SHA256SUMS.txt> [--version vX.Y.Z] [--action action.v2.yml] [--homebrew-template packaging/homebrew/centinela.rb.tmpl --homebrew-out centinela.rb] [--check]\n',
    );
    return;
  }

  if (!opts.checksumsPath) {
    throw new Error('Missing required --checksums <path> argument.');
  }
  if (!opts.actionPath && !opts.homebrewOut && !opts.checkOnly) {
    throw new Error('Specify at least one output target (--action, --homebrew-out, or --check).');
  }
  if (Boolean(opts.homebrewTemplate) !== Boolean(opts.homebrewOut)) {
    throw new Error('--homebrew-template and --homebrew-out must be provided together.');
  }

  const rawChecksums = readFileSync(opts.checksumsPath, 'utf8');
  const parsed = parseSha256Sums(rawChecksums, { expectedVersion: opts.version });

  if (opts.actionPath) {
    const current = readFileSync(opts.actionPath, 'utf8');
    const updated = updateActionChecksumsContent(current, parsed);
    if (opts.checkOnly) {
      if (updated !== current) {
        throw new Error(`${opts.actionPath} checksums do not match ${opts.checksumsPath}.`);
      }
    } else {
      writeFileAtomic(opts.actionPath, updated);
    }
  }

  if (opts.homebrewTemplate && opts.homebrewOut) {
    const template = readFileSync(opts.homebrewTemplate, 'utf8');
    const rendered = renderHomebrewFormula(template, parsed);
    if (opts.checkOnly) {
      const currentFormula = readFileSync(opts.homebrewOut, 'utf8');
      if (rendered !== currentFormula) {
        throw new Error(`${opts.homebrewOut} Homebrew formula does not match ${opts.checksumsPath}.`);
      }
    } else {
      writeFileAtomic(opts.homebrewOut, rendered);
    }
  }

  process.stdout.write(
    `Verified ${parsed.entries.length} release targets for ${parsed.version}.\n`,
  );
}

const isEntrypoint = process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1]);
if (isEntrypoint) {
  try {
    main();
  } catch (err) {
    process.stderr.write(`pin-action-checksums: ${err instanceof Error ? err.message : String(err)}\n`);
    process.exit(1);
  }
}
