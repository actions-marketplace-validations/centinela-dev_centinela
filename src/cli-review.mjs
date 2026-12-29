#!/usr/bin/env node
/**
 * Local pre-PR review CLI and AI-agent bridge:
 *   centinela review [--dir .] [--staged | --base <ref>] [--format text|json|prompt]
 *                    [--ai] [--config <path>] [--no-fail]
 */
import { execFileSync } from 'node:child_process';
import { existsSync, lstatSync, readFileSync, realpathSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { gitArgs, gitEnv, gitRefusal, searchPathOnly } from './cli-git.mjs';
import {
  aiConfigured,
  askClaude,
  buildPrompt,
  createModel,
  loadFileContents,
  loadProjectRules,
  loadRelatedFiles,
  validFindings,
  verifyFindings,
} from './lib/ai.mjs';
import {
  checkDependencies,
  checkLanguage,
  checkPatterns,
  checkSensitive,
  checkSize,
} from './lib/checks.mjs';
import { parseConfig, resolveConfig } from './lib/config.mjs';
import { dependencyChanges, findAstGrepFindings, findTypos, localeGaps } from './lib/enrich.mjs';
import { applyStack, detectStack } from './lib/packs.mjs';
import { resolveUiLanguage } from './lib/render.mjs';
import { buildAgentPrompt, buildWalkthrough, estimateEffort } from './lib/walkthrough.mjs';
import { checkWorkflows, isWorkflowOrAction } from './lib/workflows.mjs';

export const REVIEW_USAGE = `Usage:
  centinela review [--dir .] [--staged | --base <ref>] [--format text|json|prompt]
                   [--ai] [--config <path>] [--no-fail]`;

const REVIEW_CLI_OPTIONS = {
  dir: { type: 'string' },
  staged: { type: 'boolean', default: false },
  base: { type: 'string' },
  format: { type: 'string' },
  config: { type: 'string' },
  ai: { type: 'boolean', default: false },
  'no-fail': { type: 'boolean', default: false },
  help: { type: 'boolean', short: 'h', default: false },
};

const VALID_FORMATS = new Set(['text', 'json', 'prompt']);
const MAX_LOCAL_FILE_BYTES = 1024 * 1024;

function isDirectExecution(metaUrl) {
  if (!process.argv[1]) return false;
  try {
    return realpathSync(process.argv[1]) === realpathSync(fileURLToPath(metaUrl));
  } catch {
    return path.resolve(process.argv[1]) === fileURLToPath(metaUrl);
  }
}

const GIT_ESCAPES = { a: 7, b: 8, t: 9, n: 10, v: 11, f: 12, r: 13, '"': 34, '\\': 92 };

/** Decodes a git C-quoted path (`"a\tb"`, octal UTF-8 bytes) back to the real file name. */
export function unquoteGitPath(raw = '') {
  const trimmed = String(raw).trim();
  if (!(trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"'))) return trimmed;
  const inner = Array.from(trimmed.slice(1, -1));
  const bytes = [];
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch !== '\\' || i === inner.length - 1) {
      bytes.push(...Buffer.from(ch, 'utf8'));
      continue;
    }
    const next = inner[i + 1];
    const octal = inner.slice(i + 1, i + 4).join('');
    if (/^[0-7]{3}$/.test(octal)) {
      bytes.push(parseInt(octal, 8));
      i += 3;
    } else {
      bytes.push(...(next in GIT_ESCAPES ? [GIT_ESCAPES[next]] : Buffer.from(`\\${next}`, 'utf8')));
      i += 1;
    }
  }
  return Buffer.from(bytes).toString('utf8');
}

function parseDiffHeaderPaths(header = '') {
  // Handle quoted paths or unquoted paths containing spaces by locating the ` b/` delimiter.
  const quoted = header.match(/^"a\/((?:[^"\\]|\\.)+)"\s+"b\/((?:[^"\\]|\\.)+)"$/);
  if (quoted) return { previous: unquoteGitPath(`"${quoted[1]}"`), filename: unquoteGitPath(`"${quoted[2]}"`) };
  if (header.startsWith('a/')) {
    const sep = header.lastIndexOf(' b/');
    if (sep > 2) {
      return {
        previous: header.slice(2, sep),
        filename: header.slice(sep + 3),
      };
    }
  }
  return null;
}

/** Parses `git diff --unified=3 --no-color` into the same file objects GitHub `pullFiles` returns. */
export function parseUnifiedDiff(diffText = '') {
  if (!diffText || !diffText.trim()) return [];
  const sections = String(diffText).split(/^diff --git /m).slice(1);
  const files = [];
  for (const section of sections) {
    const lines = section.split(/\r?\n/);
    const parsedHeader = parseDiffHeaderPaths(lines[0] ?? '');
    let previous = parsedHeader?.previous ?? null;
    let filename = parsedHeader?.filename ?? null;
    let status = 'modified';
    let isBinary = false;
    let hunkStart = -1;

    for (let i = 1; i < lines.length; i++) {
      const line = lines[i];
      if (line.startsWith('@@ ')) {
        hunkStart = i;
        break;
      }
      if (line.startsWith('new file mode ')) status = 'added';
      else if (line.startsWith('deleted file mode ')) status = 'removed';
      else if (line.startsWith('rename from ')) {
        status = 'renamed';
        previous = unquoteGitPath(line.slice('rename from '.length));
      } else if (line.startsWith('rename to ')) {
        status = 'renamed';
        filename = unquoteGitPath(line.slice('rename to '.length));
      } else if (line.startsWith('--- a/') || line.startsWith('--- "a/')) {
        previous = unquoteGitPath(line.slice(4)).slice(2);
      } else if (line.startsWith('+++ b/') || line.startsWith('+++ "b/')) {
        filename = unquoteGitPath(line.slice(4)).slice(2);
      } else if (line.startsWith('Binary files ') || line.startsWith('GIT binary patch')) {
        isBinary = true;
      }
    }
    if (!filename) continue;

    const patch = hunkStart >= 0 ? lines.slice(hunkStart).join('\n').trimEnd() : '';
    let additions = 0;
    let deletions = 0;
    if (patch) {
      for (const line of patch.split(/\r?\n/)) {
        if (line.startsWith('@@ ')) continue;
        if (line.startsWith('+')) additions++;
        else if (line.startsWith('-')) deletions++;
      }
    }
    files.push({
      filename,
      ...(status === 'renamed' && previous && previous !== filename ? { previous_filename: previous } : {}),
      status,
      additions,
      deletions,
      changes: additions + deletions,
      ...(isBinary ? { binary: true } : {}),
      ...(patch ? { patch } : {}),
    });
  }
  return files;
}

/** A `pullFiles` entry for an untracked file: every line added, or no patch when unreadable or binary. */
function untrackedEntry(filename, content) {
  if (typeof content !== 'string' || content.includes('\0')) {
    return { filename, status: 'added', additions: 0, deletions: 0, changes: 0, binary: true };
  }
  const lines = content.replace(/\r?\n$/, '').split(/\r?\n/);
  const additions = content.length ? lines.length : 0;
  return {
    filename,
    status: 'added',
    additions,
    deletions: 0,
    changes: additions,
    ...(additions ? { patch: `@@ -0,0 +1,${additions} @@\n${lines.map(l => `+${l}`).join('\n')}` } : {}),
  };
}

function runGit(dir, args) {
  const refusal = gitRefusal(dir);
  if (refusal) throw new Error(refusal);
  searchPathOnly();
  return execFileSync('git', gitArgs(args), {
    cwd: dir,
    env: gitEnv(),
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

function safeGitShow(dir, spec) {
  try {
    return runGit(dir, ['show', spec]);
  } catch {
    return null;
  }
}

function isSafeRef(ref) {
  return typeof ref === 'string' && ref.trim().length > 0 && !ref.trim().startsWith('-') && !/[\0\r\n]/.test(ref);
}

/**
 * Local Git ReviewSource exposing the same read-only contract as the GitHub API client.
 * In `--staged` mode, file reads come strictly from the git index (`git show :<path>`),
 * never mixing unstaged working-tree edits.
 */
export function createGitLocalSource({ dir = '.', staged = false, base = null } = {}) {
  const startDir = realpathSync(path.resolve(dir));
  if (base !== null && !isSafeRef(base)) {
    throw new Error(`centinela review: invalid --base ref "${base}"`);
  }
  // Checked here too, so a refusal is reported instead of reading as "not a repository".
  const refusal = gitRefusal(startDir);
  if (refusal) throw new Error(refusal);
  let root = startDir;
  try {
    root = realpathSync(runGit(startDir, ['rev-parse', '--show-toplevel']).trim());
  } catch {
    root = startDir;
  }
  let hasHead = true;
  try {
    runGit(root, ['rev-parse', '--verify', 'HEAD']);
  } catch {
    hasHead = false;
  }
  let baseCommit = base;
  if (base && hasHead) {
    try {
      baseCommit = runGit(root, ['merge-base', base, 'HEAD']).trim() || base;
    } catch {
      baseCommit = base;
    }
  }

  const mode = staged ? 'staged' : base ? 'base' : 'worktree';

  const readWorktreeFile = filePath => {
    if (!filePath || filePath.includes('\0') || path.isAbsolute(filePath)) return null;
    const target = path.resolve(root, filePath);
    if (!target.startsWith(`${root}${path.sep}`)) return null;
    try {
      const stat = lstatSync(target);
      if (!stat.isFile() || stat.isSymbolicLink() || stat.size > MAX_LOCAL_FILE_BYTES) return null;
      // Verify realpath as well so symlinked parent directories cannot escape the repository root.
      if (!realpathSync(target).startsWith(`${root}${path.sep}`)) return null;
      return readFileSync(target, 'utf8');
    } catch {
      return null;
    }
  };

  const untrackedFiles = () => {
    try {
      const raw = runGit(root, ['-c', 'core.quotepath=false', 'ls-files', '--others', '--exclude-standard', '-z']);
      return raw.split('\0').filter(Boolean);
    } catch {
      return [];
    }
  };

  return {
    root,
    mode,
    async tree() {
      try {
        const raw = runGit(root, ['-c', 'core.quotepath=false', 'ls-files', '-z']);
        return raw.split('\0').filter(Boolean);
      } catch {
        return [];
      }
    },
    async pullFiles() {
      const diffPrefix = [
        '-c',
        'core.quotepath=false',
        '-c',
        'diff.noprefix=false',
        '-c',
        'diff.mnemonicPrefix=false',
        'diff',
        '--src-prefix=a/',
        '--dst-prefix=b/',
        '--unified=3',
        '--no-color',
      ];
      let args;
      if (staged) {
        args = [...diffPrefix, '--cached'];
      } else if (base) {
        args = [...diffPrefix, `${base}...HEAD`];
      } else if (hasHead) {
        args = [...diffPrefix, 'HEAD'];
      } else {
        args = [...diffPrefix, '--cached'];
      }
      const files = parseUnifiedDiff(runGit(root, args));
      if (staged || base) return files;
      // `git diff` never lists untracked files, yet they are part of the uncommitted change.
      const known = new Set(files.map(f => f.filename));
      for (const filename of untrackedFiles()) {
        if (known.has(filename)) continue;
        files.push(untrackedEntry(filename, readWorktreeFile(filename)));
      }
      return files;
    },
    async fileAt(filePath, ref = 'head') {
      const clean = String(filePath ?? '').replace(/^\/+/, '');
      if (
        !clean ||
        clean.includes('\0') ||
        clean.split(/[\\/]/).some(segment => segment === '..' || segment === '.')
      ) {
        return null;
      }
      if (ref === 'base') {
        if (baseCommit) return safeGitShow(root, `${baseCommit}:${clean}`);
        return hasHead ? safeGitShow(root, `HEAD:${clean}`) : null;
      }
      if (staged) return safeGitShow(root, `:${clean}`);
      if (base) return safeGitShow(root, `HEAD:${clean}`);
      return readWorktreeFile(clean);
    },
    async repository() {
      return { default_branch: base || 'HEAD' };
    },
  };
}

function loadLocalConfig({ dir, configFile = null, warn = console.warn }) {
  const target = configFile ? path.resolve(configFile) : path.join(dir, '.github/centinela.json');
  if (configFile && !existsSync(target)) {
    throw new Error(`centinela review: config file not found: ${configFile}`);
  }
  if (!existsSync(target)) return resolveConfig({}, { warn });
  return parseConfig(readFileSync(target, 'utf8'), { warn });
}

function normalizeDeterministicFinding(f) {
  const custom = f.params?.message;
  const detail =
    typeof custom === 'string'
      ? custom
      : custom && typeof custom === 'object'
        ? (custom.en ?? Object.values(custom)[0] ?? '')
        : f.id === 'ast-grep-unchecked'
          ? 'Structural rules (ast-grep) could not check this: it is too large, past the 40-file limit, missing from the diff, or ast-grep failed. A maintainer should review it by hand.'
          : f.id === 'pattern-line-too-long'
            ? `Project rules (${f.params.rules.map(rule => rule.id).join(', ')}) did not run on ${f.params.count} line(s) longer than ${f.params.maxLength} characters. Check by hand.`
            : f.id === 'typo'
          ? `Possible typo "${f.params?.typo}"${f.params?.corrections?.length ? ` (suggestions: ${f.params.corrections.join(', ')})` : ''}.`
          : `Deterministic rule "${f.id}" matched.`;
  return {
    id: f.id,
    category: f.id,
    severity: f.severity,
    file: f.file ?? null,
    line: f.line ?? null,
    title: f.id,
    detail,
    source: 'deterministic',
  };
}

/**
 * Reviews a local git repository (`--staged`, `--base <ref>`, or uncommitted changes)
 * using Centinela's exact deterministic checks, optional local binaries (`typos`, `sg`),
 * and optional BYOK AI review.
 */
export async function reviewLocalRepo({
  dir = '.',
  staged = false,
  base = null,
  configFile = null,
  ai = false,
  env = process.env,
  model = null,
  source = null,
  warn = console.warn,
} = {}) {
  const localSource = source ?? createGitLocalSource({ dir, staged, base });
  const config = loadLocalConfig({ dir: localSource.root, configFile, warn });
  const files = await localSource.pullFiles();
  if (!files.length) {
    return {
      mode: localSource.mode,
      files: [],
      effort: estimateEffort({ files: [], config }),
      walkthrough: null,
      findings: [],
      aiFindings: [],
    };
  }

  const stack = await detectStack({
    client: localSource,
    ref: 'base',
    setting: config.stack,
    legacy: config.rules,
  });
  const { config: effective, rules } = applyStack(config, stack);
  const fileAt = (file, ref) => localSource.fileAt(file, ref);
  const workflows = [];
  for (const file of files.filter(f => isWorkflowOrAction(f.filename) && f.status !== 'removed')) {
    const content = workflows.length < 30 ? await fileAt(file.filename, 'head') : null;
    workflows.push({ file: file.filename, content });
  }

  const [gaps, dependencies, typos, astGrepFindings] = await Promise.all([
    localeGaps({ files, fileAt, headSha: 'head', parity: effective.language.localeParity }),
    dependencyChanges({ files, fileAt, baseSha: 'base', headSha: 'head' }),
    effective.language.typos
      ? findTypos({
          files,
          exclude: effective.language.typosExclude,
          ignoreWords: effective.language.typosIgnoreWords ?? [],
          spanishEnabled: Boolean(effective.language.spanishRegister),
          required: false,
        })
      : [],
    effective.rules?.astGrep?.length
      ? findAstGrepFindings({
          files,
          fileAt,
          headSha: 'head',
          rules: effective.rules.astGrep,
        })
      : [],
  ]);

  const ctx = {
    totals: { files: files.length, commits: 1 },
    title: '',
    body: '',
    author: 'local',
    files,
    commits: [],
    config: effective,
    rules,
    workflows,
    repo: '',
    localeGaps: gaps,
    glossary: null,
    dependencies,
    typos: typos ?? [],
    warn,
  };

  const deterministicRaw = [
    ...checkSize(ctx),
    ...checkLanguage(ctx),
    ...checkSensitive(ctx),
    ...checkPatterns(ctx),
    ...(effective.rules.workflows === false ? [] : checkWorkflows({ ...ctx, owner: '' })),
    ...checkDependencies(ctx),
    ...(astGrepFindings ?? []),
  ];
  const deterministic = deterministicRaw.map(normalizeDeterministicFinding);

  let aiFindings = [];
  if (ai) {
    const activeModel =
      model ?? (aiConfigured(env, effective) ? await createModel(env, fetch, effective) : null);
    if (!activeModel) {
      throw new Error(
        'centinela review --ai: no AI provider credentials configured (set ANTHROPIC_API_KEY, GEMINI_API_KEY, OPENAI_API_KEY, or GITHUB_MODELS_TOKEN)'
      );
    }
    const language = resolveUiLanguage({ title: '', body: '', config: effective });
    const projectRules = await loadProjectRules({
      client: localSource,
      ref: 'base',
      paths: effective.ai.rules,
    });
    const providerMaxTokens = activeModel?.capabilities?.maxInputTokens ?? null;
    const effectiveMaxTokens = Math.min(
      effective.ai.maxInputTokens,
      providerMaxTokens ?? effective.ai.maxInputTokens
    );
    const contents = await loadFileContents({
      client: localSource,
      files,
      head: 'head',
      config: effective,
      budget: Math.min(effective.ai.maxFileTokens, Math.floor(effectiveMaxTokens * 0.5)) * 2.3,
    });
    const tracked = stack.paths?.length ? stack.paths : await localSource.tree();
    const related = await loadRelatedFiles({
      client: localSource,
      contents,
      files,
      tracked,
      head: 'head',
      config: effective,
    });
    const prompt = buildPrompt({
      pr: { title: `Local ${localSource.mode} review`, body: '' },
      files,
      rules: projectRules,
      contents,
      related,
      stack: stack.packs,
      language,
      maxInputTokens: effectiveMaxTokens,
      config: effective,
    });
    if (prompt.tooLarge) {
      throw new Error(
        `centinela review --ai: diff (~${prompt.tokens} tokens) exceeds ai.maxInputTokens (${effectiveMaxTokens})`
      );
    }
    const outcome = await askClaude({ model: activeModel, prompt, config: effective, tier: 'fast' });
    if (outcome.error) {
      throw new Error(`centinela review --ai: model returned "${outcome.error}"`);
    }
    if (outcome.result) {
      let verified = validFindings(outcome.result, prompt.files);
      if (verified.length) {
        const audit = await verifyFindings({
          model: activeModel,
          prompt,
          findings: verified,
          files,
          contents,
          rules: projectRules,
          config: effective,
        });
        if (audit.unusable) warn(`verifier answer was ${audit.unusable}, keeping every finding`);
        verified = audit.findings;
      }
      aiFindings = verified.map(f => ({ ...f, source: 'ai' }));
    }
  }

  const allFindings = [...deterministic, ...aiFindings];
  const effort = estimateEffort({ files, config: effective });
  const walkthrough = buildWalkthrough({
    files,
    config: effective,
    language: resolveUiLanguage({ title: '', body: '', config: effective }),
  });
  return {
    mode: localSource.mode,
    files: files.map(f => f.filename),
    effort,
    walkthrough,
    findings: allFindings,
    aiFindings,
  };
}

export function formatReviewOutput(result, format = 'text') {
  if (format === 'json') {
    return JSON.stringify(result, null, 2);
  }
  if (format === 'prompt') {
    if (!result.findings.length) return 'No findings.';
    return buildAgentPrompt({ findings: result.findings });
  }
  if (!result.files.length) {
    return `centinela review (${result.mode}): no changed files.`;
  }
  const lines = [
    `centinela review (${result.mode}) · ${result.files.length} file(s), ${result.effort.lines} line(s) · effort ${result.effort.score}/5`,
  ];
  if (!result.findings.length) {
    lines.push('OK: no findings.');
    return lines.join('\n');
  }
  for (const sev of ['blocking', 'maintainer', 'suggestion']) {
    const items = result.findings.filter(f => f.severity === sev);
    if (!items.length) continue;
    lines.push('', `[${sev}] (${items.length})`);
    for (const f of items) {
      const loc = f.file ? (f.line ? `${f.file}:${f.line}` : f.file) : 'general';
      lines.push(`- ${loc} (${f.category}): ${f.title}${f.detail && f.detail !== f.title ? ` — ${f.detail}` : ''}`);
    }
  }
  return lines.join('\n');
}

export async function runReviewCli(argv = process.argv.slice(2), log = console.log, extra = {}) {
  let values;
  try {
    ({ values } = parseArgs({
      args: argv,
      strict: true,
      allowPositionals: false,
      options: REVIEW_CLI_OPTIONS,
    }));
  } catch (error) {
    throw new Error(`centinela review: ${error.message}`);
  }
  if (values.help) {
    log(REVIEW_USAGE);
    return 0;
  }
  if (values.staged && values.base) {
    throw new Error('centinela review: pass either --staged or --base, not both');
  }
  const format = values.format || 'text';
  if (!VALID_FORMATS.has(format)) {
    throw new Error(`centinela review: invalid --format "${format}" (expected text, json, or prompt)`);
  }
  const result = await reviewLocalRepo({
    dir: path.resolve(values.dir || '.'),
    staged: Boolean(values.staged),
    base: values.base ?? null,
    configFile: values.config ?? null,
    ai: Boolean(values.ai),
    ...extra,
  });
  log(formatReviewOutput(result, format));
  const hasBlocking = result.findings.some(f => f.severity === 'blocking');
  return hasBlocking && !values['no-fail'] ? 1 : 0;
}

if (isDirectExecution(import.meta.url)) {
  runReviewCli()
    .then(code => process.exit(code))
    .catch(error => {
      console.error(error.message);
      process.exit(1);
    });
}
