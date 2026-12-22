#!/usr/bin/env node
/**
 * Unified Centinela CLI (`npx github:centinela-dev/centinela <command>`):
 *   centinela init [flags]          Scaffold .github/centinela.json and workflow
 *   centinela review [flags]        Review local git changes (text, json, or agent prompt)
 *   centinela doctor [flags]        Diagnose config, provider credentials, binaries, and workflow
 *   centinela check-config [path]   Validate a Centinela config file locally
 */
import { existsSync, readFileSync, realpathSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { parseConfig } from './lib/config.mjs';
import { runDoctorCli } from './cli-doctor.mjs';
import { runInitCli } from './cli-init.mjs';
import { runReviewCli } from './cli-review.mjs';

const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));

const USAGE = `centinela v${pkg.version}

Usage:
  centinela init [--dir .] [--mode external|team|all] [--provider auto|anthropic|openai|gemini|github-models|wif|none]
                 [--formality usted|tu] [--output auto|en|es] [--maintainer <login>]
                 [--shared <owner/repo@ref>] [--extends <owner/repo/path.json@ref>] [--schedule] [--write]
  centinela review [--dir .] [--staged | --base <ref>] [--format text|json|prompt] [--ai] [--config <path>] [--no-fail]
  centinela doctor [--dir .] [--config <path>] [--repo owner/name] [--offline] [--json]
  centinela check-config [path]   Validate .github/centinela.json (or a given file)
  centinela --version
  centinela --help`;

const CHECK_CONFIG_USAGE = `Usage:
  centinela check-config [path]   Validate .github/centinela.json (or a given file)`;

function isDirectExecution(metaUrl) {
  if (!process.argv[1]) return false;
  try {
    return realpathSync(process.argv[1]) === realpathSync(fileURLToPath(metaUrl));
  } catch {
    return path.resolve(process.argv[1]) === fileURLToPath(metaUrl);
  }
}

export function checkConfigFile(filePath = '.github/centinela.json', { warn = null } = {}) {
  const resolved = path.resolve(filePath);
  if (!existsSync(resolved)) {
    throw new Error(`centinela: config file not found: ${filePath}`);
  }
  if (!statSync(resolved).isFile()) {
    throw new Error(`centinela: not a config file: ${filePath}`);
  }
  const text = readFileSync(resolved, 'utf8');
  return parseConfig(text, { warn });
}

export function runCli(argv = process.argv.slice(2), log = console.log) {
  const [cmd, ...rest] = argv;
  if (!cmd || cmd === '--help' || cmd === '-h' || cmd === 'help') {
    log(USAGE);
    return 0;
  }
  if (cmd === '--version' || cmd === '-v' || cmd === 'version') {
    log(pkg.version);
    return 0;
  }
  if (cmd === 'init') {
    runInitCli(rest, log);
    return 0;
  }
  if (cmd === 'review') {
    return runReviewCli(rest, log);
  }
  if (cmd === 'doctor') {
    return runDoctorCli(rest, log);
  }
  if (cmd === 'check-config') {
    let parsed;
    try {
      parsed = parseArgs({
        args: rest,
        strict: true,
        allowPositionals: true,
        options: {
          help: { type: 'boolean', short: 'h', default: false },
        },
      });
    } catch (error) {
      throw new Error(`centinela check-config: ${error.message}`);
    }
    if (parsed.values.help) {
      log(CHECK_CONFIG_USAGE);
      return 0;
    }
    if (parsed.positionals.length > 1) {
      throw new Error('centinela check-config: expected at most one config file path');
    }
    const target = parsed.positionals[0] || '.github/centinela.json';
    const config = checkConfigFile(target, { warn: log });
    log(`OK ${target} (mode=${config.mode}, ai.provider=${config.ai.provider}, ai.autoReview=${config.ai.autoReview})`);
    return 0;
  }
  throw new Error(`centinela: unknown command "${cmd}". Run "centinela --help".`);
}

if (isDirectExecution(import.meta.url)) {
  Promise.resolve()
    .then(() => runCli())
    .then(code => process.exit(code ?? 0))
    .catch(error => {
      console.error(error.message);
      process.exit(1);
    });
}
