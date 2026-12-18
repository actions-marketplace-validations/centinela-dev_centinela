#!/usr/bin/env node
/**
 * Local environment and repository diagnostics CLI:
 *   centinela doctor [--dir .] [--config <path>] [--repo owner/name] [--offline] [--json]
 */
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, realpathSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { parseConfig, resolveConfig } from './lib/config.mjs';
import { invalidProviderSetting, resolveProvider } from './lib/providers.mjs';

const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));

export const DOCTOR_USAGE = `Usage:
  centinela doctor [--dir .] [--config <path>] [--repo owner/name] [--offline] [--json]`;

export const EVENT_POLICY_DOCS =
  'https://github.com/centinela-dev/centinela#public-repositories-allow-pull_request_target';
const GH_TIMEOUT_MS = 10000;

const DOCTOR_CLI_OPTIONS = {
  dir: { type: 'string' },
  config: { type: 'string' },
  repo: { type: 'string' },
  offline: { type: 'boolean', default: false },
  json: { type: 'boolean', default: false },
  help: { type: 'boolean', short: 'h', default: false },
};

function isDirectExecution(metaUrl) {
  if (!process.argv[1]) return false;
  try {
    return realpathSync(process.argv[1]) === realpathSync(fileURLToPath(metaUrl));
  } catch {
    return path.resolve(process.argv[1]) === fileURLToPath(metaUrl);
  }
}

function parseSemver(raw = '') {
  const m = String(raw).match(/(\d+)(?:\.(\d+))?(?:\.(\d+))?/);
  return m ? [Number(m[1]), Number(m[2] ?? 0), Number(m[3] ?? 0)] : null;
}

function semverGte(current, minimum) {
  const a = parseSemver(current);
  const b = parseSemver(minimum);
  if (!a || !b) return false;
  for (let i = 0; i < 3; i++) {
    if (a[i] !== b[i]) return a[i] > b[i];
  }
  return true;
}

function defaultExec(bin, args, opts = {}) {
  return execFileSync(bin, args, {
    encoding: 'utf8',
    timeout: 3000,
    stdio: ['ignore', 'pipe', 'pipe'],
    ...opts,
  });
}

function probeBinary(bin, args, execImpl) {
  try {
    const out = execImpl(bin, args);
    return { ok: true, output: String(out ?? '').trim().split(/\r?\n/)[0] ?? '' };
  } catch (error) {
    return { ok: false, code: error?.code ?? null, output: String(error?.stdout ?? '').trim() };
  }
}

/** Strips YAML `#` comments outside single/double quotes so regex checks never match commented lines. */
function stripYamlComments(text = '') {
  return String(text)
    .split(/\r?\n/)
    .map(line => {
      let inSingle = false;
      let inDouble = false;
      for (let i = 0; i < line.length; i++) {
        const ch = line[i];
        if (ch === "'" && !inDouble) inSingle = !inSingle;
        else if (ch === '"' && !inSingle && line[i - 1] !== '\\') inDouble = !inDouble;
        else if (ch === '#' && !inSingle && !inDouble && (i === 0 || /\s/.test(line[i - 1]))) {
          return line.slice(0, i);
        }
      }
      return line;
    })
    .join('\n');
}

function checkWorkflowFile({ root, config }) {
  const wfDir = path.join(root, '.github/workflows');
  const candidateNames = ['centinela.yml', 'centinela.yaml'];
  let wfPath = null;
  for (const name of candidateNames) {
    const candidate = path.join(wfDir, name);
    try {
      if (existsSync(candidate) && statSync(candidate).isFile()) {
        wfPath = candidate;
        break;
      }
    } catch (error) {
      return { check: { name: 'workflow', status: 'fail', detail: `could not inspect ${name}: ${error.message}` } };
    }
  }
  if (!wfPath) {
    return {
      check: {
        name: 'workflow',
        status: 'warn',
        detail: 'No .github/workflows/centinela.yml found (run `centinela init --write` to scaffold one).',
      },
    };
  }
  let rawText;
  try {
    rawText = readFileSync(wfPath, 'utf8');
  } catch (error) {
    return { check: { name: 'workflow', status: 'fail', detail: `could not read workflow: ${error.message}` } };
  }
  const text = stripYamlComments(rawText);
  const rel = path.relative(root, wfPath).split(path.sep).join('/');
  const warnings = [];
  const errors = [];

  const usesReusable = /(?:^|\s)uses\s*:\s*\S*reusable-centinela\.yml\b/.test(text);
  const grantsIdToken =
    /(?:^|[\s,{])id-token\s*:\s*write(?=[\s,}]|$)/m.test(text) || /(?:^|\s)permissions\s*:\s*write-all(?=\s|$)/m.test(text);
  if (usesReusable && !grantsIdToken) {
    errors.push('calls reusable-centinela.yml without `id-token: write` permission (Actions will reject startup)');
  }
  if (config?.mode === 'team' && /\bpull_request_target\b/.test(text)) {
    warnings.push('uses `pull_request_target` with `mode: "team"`; prefer standard `pull_request` for internal repos');
  }
  if (config?.ai?.provider === 'github-models' && !/(?:^|\s)models\s*:\s*read(?=\s|$)/.test(text)) {
    warnings.push('`ai.provider` is `github-models` but workflow is missing `models: read` permission');
  }
  if ((config?.rules?.astGrep?.length ?? 0) > 0) {
    const hasQuotedTrue = /(?:^|\s)ast-grep\s*:\s*['"]true['"](?=\s|$)/i.test(text);
    const hasUnquotedTrue = /(?:^|\s)ast-grep\s*:\s*true(?=\s|$)/i.test(text);
    if (usesReusable && !hasQuotedTrue) {
      warnings.push(
        hasUnquotedTrue
          ? '`rules.astGrep` is configured, but `reusable-centinela.yml` requires string `ast-grep: \'true\'` (quoted)'
          : '`rules.astGrep` is configured but workflow does not pass `ast-grep: \'true\'`'
      );
    } else if (!usesReusable && !hasQuotedTrue && !hasUnquotedTrue) {
      warnings.push('`rules.astGrep` is configured but workflow does not pass `ast-grep: \'true\'`');
    }
  }
  const workflow = { rel, text };
  if (errors.length) {
    return { workflow, check: { name: 'workflow', status: 'fail', detail: `${rel}: ${[...errors, ...warnings].join('; ')}` } };
  }
  if (warnings.length) {
    return { workflow, check: { name: 'workflow', status: 'warn', detail: `${rel}: ${warnings.join('; ')}` } };
  }
  return { workflow, check: { name: 'workflow', status: 'ok', detail: `${rel} looks aligned with config.` } };
}

/** Extracts the inner body of a balanced YAML flow collection (`[...]` or `{...}`), respecting quotes. */
function extractFlowBody(text) {
  const open = text[0];
  const close = open === '[' ? ']' : '}';
  let depth = 0;
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (inSingle) {
      if (ch === "'") {
        if (text[i + 1] === "'") i++;
        else inSingle = false;
      }
      continue;
    }
    if (inDouble) {
      if (ch === '\\') i++;
      else if (ch === '"') inDouble = false;
      continue;
    }
    if (ch === "'") inSingle = true;
    else if (ch === '"') inDouble = true;
    else if (ch === open) depth++;
    else if (ch === close) {
      depth--;
      if (depth === 0) return text.slice(1, i);
    }
  }
  return text.slice(1);
}

/** Splits a YAML flow collection body on top-level commas, respecting quotes and nested brackets. */
function splitFlow(body) {
  const parts = [];
  let depth = 0;
  let inSingle = false;
  let inDouble = false;
  let current = '';
  for (let i = 0; i < body.length; i++) {
    const ch = body[i];
    if (inSingle) {
      current += ch;
      if (ch === "'") {
        if (body[i + 1] === "'") current += body[++i];
        else inSingle = false;
      }
      continue;
    }
    if (inDouble) {
      current += ch;
      if (ch === '\\' && i + 1 < body.length) current += body[++i];
      else if (ch === '"') inDouble = false;
      continue;
    }
    if (ch === "'") {
      inSingle = true;
      current += ch;
    } else if (ch === '"') {
      inDouble = true;
      current += ch;
    } else if (ch === '[' || ch === '{') {
      depth++;
      current += ch;
    } else if (ch === ']' || ch === '}') {
      depth = Math.max(0, depth - 1);
      current += ch;
    } else if (ch === ',' && depth === 0) {
      parts.push(current);
      current = '';
    } else {
      current += ch;
    }
  }
  parts.push(current);
  return parts;
}

/** Lists the trigger events of a workflow's `on:` key (scalar, flow list/map, or block map/list). */
export function workflowEvents(text = '') {
  const lines = stripYamlComments(text).split(/\r?\n/);
  const onKey = /^(?:on|"on"|'on')\s*:/;
  const idx = lines.findIndex(line => onKey.test(line));
  if (idx === -1) return [];
  const unquote = value => value.trim().replace(/^['"]|['"]$/g, '');
  const parseFlow = source => [
    ...new Set(splitFlow(extractFlowBody(source)).map(part => unquote(part.split(':')[0])).filter(Boolean)),
  ];
  const inline = lines[idx].replace(onKey, '').trim();
  if (inline) {
    if (/^[[{]/.test(inline)) return parseFlow([inline, ...lines.slice(idx + 1)].join('\n'));
    return [unquote(inline.split(':')[0])].filter(Boolean);
  }
  const rest = lines.slice(idx + 1);
  const firstIdx = rest.findIndex(line => line.trim());
  if (firstIdx === -1) return [];
  const firstTrimmed = rest[firstIdx].trim();
  const firstLead = rest[firstIdx].match(/^\s*/)[0].length;
  if (firstLead > 0 && /^[[{]/.test(firstTrimmed)) {
    return parseFlow(rest.slice(firstIdx).join('\n').trimStart());
  }
  const events = [];
  let indent = null;
  for (const line of rest.slice(firstIdx)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const lead = line.match(/^\s*/)[0].length;
    if (lead === 0 && !/^-(?:\s|$)/.test(trimmed)) break;
    indent ??= lead;
    if (lead !== indent) continue;
    const match = trimmed.match(/^(?:-\s*)?([^\s:]+)/);
    if (match) events.push(unquote(match[1]));
  }
  return [...new Set(events)];
}

const VALID_REPO_SEGMENT = /^[A-Za-z0-9._-]+$/;
const VALID_HOST = /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$/i;
const VALID_REMOTE_PROTOCOLS = new Set(['https:', 'http:', 'ssh:', 'git:']);

function isValidRepo(repo) {
  if (typeof repo !== 'string') return false;
  const parts = repo.split('/');
  if (parts.length !== 2) return false;
  const [owner, name] = parts;
  if (!owner || !name || owner === '.' || owner === '..' || name === '.' || name === '..') return false;
  if (owner.startsWith('-')) return false;
  return VALID_REPO_SEGMENT.test(owner) && VALID_REPO_SEGMENT.test(name);
}

function normalizeGitHubHost(host) {
  const lower = String(host ?? '').toLowerCase();
  if (!VALID_HOST.test(lower)) return null;
  return lower === 'ssh.github.com' ? 'github.com' : lower;
}

/** Parses a GitHub remote URL (https, ssh://, git:// or scp-like) into `{ host, repo }`. */
export function parseGitHubRemote(url = '') {
  const raw = String(url).trim();
  const scp = raw.match(/^[^@\s/]+@([^:/\s]+):(.+)$/);
  if (scp) {
    const host = normalizeGitHubHost(scp[1]);
    const repo = scp[2].replace(/\/$/, '').replace(/\.git$/, '');
    return host && isValidRepo(repo) ? { host, repo } : null;
  }
  if (!/^[a-z+]+:\/\//i.test(raw)) return null;
  try {
    const parsed = new URL(raw);
    if (!VALID_REMOTE_PROTOCOLS.has(parsed.protocol) || parsed.search || parsed.hash) return null;
    const host = normalizeGitHubHost(parsed.hostname);
    const repo = parsed.pathname.replace(/^\/|\/$/g, '').replace(/\.git$/, '');
    return host && isValidRepo(repo) ? { host, repo } : null;
  } catch {
    return null;
  }
}

function globToRegExp(glob) {
  let re = '';
  for (let i = 0; i < glob.length; i++) {
    const ch = glob[i];
    if (ch === '*' && glob[i + 1] === '*') {
      if (glob[i + 2] === '/') {
        re += '(?:.*/)?';
        i += 2;
      } else {
        re += '.*';
        i += 1;
      }
    } else if (ch === '*') re += '[^/]*';
    else if (ch === '?') re += '[^/]';
    else re += ch.replace(/[.+^${}()|[\]\\]/g, '\\$&');
  }
  return new RegExp(`^${re}$`);
}

/** True when a policy's `workflow_path` condition applies to the workflow file (empty include means every workflow). */
export function policyCoversWorkflow(policy, rel) {
  const condition = policy?.conditions?.workflow_path;
  if (!condition) return true;
  const matches = glob => glob === '~ALL' || globToRegExp(String(glob)).test(rel);
  if ((condition.exclude ?? []).some(matches)) return false;
  const include = condition.include ?? [];
  return include.length === 0 || include.some(matches);
}

function ghFailure(error) {
  if (error?.code === 'ENOENT') return '`gh` is not installed';
  if (error?.code === 'ETIMEDOUT') return '`gh api` timed out';
  const stderr = String(error?.stderr ?? '');
  const http = stderr.match(/HTTP (\d{3})/);
  if (http) return `GitHub answered HTTP ${http[1]}`;
  if (/auth login|not logged/i.test(stderr)) return '`gh` is not signed in';
  return '`gh api` failed';
}

/**
 * Public repositories block `pull_request_target` unless an Actions policy allows it; a blocked run ends in
 * `startup_failure` with no logs. Never reports a pass it could not verify.
 */
export function checkEventPolicy({ workflow, repo, gh }) {
  const name = 'event-policy';
  const events = workflowEvents(workflow?.text ?? '');
  if (!events.includes('pull_request_target')) return null;
  const see = `See ${EVENT_POLICY_DOCS}`;
  if (!repo) {
    return {
      name,
      status: 'warn',
      detail: `could not tell which GitHub repository this is; pass --repo owner/name to check whether GitHub blocks pull_request_target. ${see}`,
    };
  }
  if (!isValidRepo(repo)) {
    return {
      name,
      status: 'warn',
      detail: `invalid repository "${repo}" (expected owner/name), so whether GitHub blocks pull_request_target was not checked. ${see}`,
    };
  }
  let meta;
  try {
    meta = gh(`repos/${repo}`);
  } catch (error) {
    return {
      name,
      status: 'warn',
      detail: `could not read ${repo} (${ghFailure(error)}), so whether GitHub blocks pull_request_target is unknown. ${see}`,
    };
  }
  const visibility =
    meta?.visibility === 'public' || meta?.visibility === 'private' || meta?.visibility === 'internal'
      ? meta.visibility
      : typeof meta?.private === 'boolean'
        ? meta.private
          ? 'private'
          : 'public'
        : null;
  if (!visibility) {
    return {
      name,
      status: 'warn',
      detail: `could not determine the visibility of ${repo}, so whether GitHub blocks pull_request_target is unknown. ${see}`,
    };
  }
  if (visibility !== 'public') {
    return {
      name,
      status: 'ok',
      detail: `${repo} is ${visibility}; GitHub blocks pull_request_target by default only in public repositories.`,
    };
  }

  const problems = [];
  const allowedBy = [];
  let policies = null;
  try {
    const first = gh(`repos/${repo}/actions/policies?per_page=100`);
    if (!Array.isArray(first?.policies)) {
      problems.push(`unexpected Actions policies response from ${repo}, so whether pull_request_target is allowed is unknown`);
    } else {
      policies = [...first.policies];
      const seenIds = new Set(policies.filter(p => p?.id != null).map(p => String(p.id)));
      const total = typeof first.total_count === 'number' ? first.total_count : null;
      let page = 2;
      let pageLen = first.policies.length;
      while (page <= 10 && pageLen > 0 && (total !== null ? policies.length < total : pageLen === 100)) {
        const next = gh(`repos/${repo}/actions/policies?per_page=100&page=${page}`);
        if (!Array.isArray(next?.policies)) {
          problems.push(`unexpected Actions policies response on page ${page} of ${repo}, so not all policies were checked`);
          break;
        }
        pageLen = next.policies.length;
        let added = 0;
        for (const item of next.policies) {
          const key = item?.id != null ? String(item.id) : null;
          if (key !== null && seenIds.has(key)) continue;
          if (key !== null) seenIds.add(key);
          policies.push(item);
          added++;
        }
        if (added === 0) break;
        page++;
      }
      if (total !== null && policies.length < total) {
        problems.push(
          `could not read all Actions policies of ${repo} (read ${policies.length} of ${total}), so whether another policy restricts ${workflow.rel} is unknown`
        );
      } else if (total === null && pageLen === 100) {
        problems.push(
          `stopped after reading ${policies.length} Actions policies of ${repo}, so whether another policy restricts ${workflow.rel} is unknown`
        );
      }
    }
  } catch (error) {
    problems.push(
      `could not read the Actions policies of ${repo} (${ghFailure(error)}; reading them needs admin access), so whether pull_request_target is allowed is unknown`
    );
  }
  if (policies) {
    const unreadable = [];
    const covering = [];
    for (const policy of policies.filter(p => p?.enforcement === 'active')) {
      const label = `"${policy.name ?? policy.id ?? 'unknown'}"`;
      let full = policy;
      if (!Array.isArray(policy.rules)) {
        const id = policy?.id == null ? '' : String(policy.id);
        if (!/^[A-Za-z0-9_-]+$/.test(id)) {
          unreadable.push(`${label} (invalid policy id)`);
          continue;
        }
        try {
          full = gh(`repos/${repo}/actions/policies/${id}`);
        } catch (error) {
          unreadable.push(`${label} (${ghFailure(error)})`);
          continue;
        }
      }
      if (policyCoversWorkflow(full, workflow.rel)) covering.push(full);
    }
    for (const policy of covering) {
      const label = `"${policy.name ?? policy.id ?? 'unknown'}"`;
      const eventRules = (policy.rules ?? [])
        .filter(r => r?.type === 'restrict_action_events')
        .map(r => r?.parameters?.allowed_events)
        .filter(Array.isArray);
      if (!eventRules.length) continue;
      if (eventRules.every(allowed => allowed.includes('pull_request_target'))) {
        allowedBy.push(label);
      }
      const missing = events.filter(event => eventRules.some(allowed => !allowed.includes(event)));
      if (missing.length) {
        problems.push(
          `policy ${label} does not list ${missing.map(e => `\`${e}\``).join(', ')}, so those runs of ${workflow.rel} are blocked too (it must list every event the workflow uses)`
        );
      }
    }
    if (!allowedBy.length) {
      problems.push(
        unreadable.length
          ? `could not read policy ${unreadable.join(', ')}, and no other active policy allows pull_request_target for ${workflow.rel}`
          : `${repo} is public and no active Actions policy allows pull_request_target for ${workflow.rel}, so GitHub blocks pull request reviews`
      );
    } else if (unreadable.length) {
      problems.push(
        `could not read policy ${unreadable.join(', ')}, so whether another active policy restricts ${workflow.rel} is unknown`
      );
    }
  }

  let runsNote = '';
  try {
    const file = encodeURIComponent(workflow.rel.split('/').pop());
    const runs = gh(`repos/${repo}/actions/workflows/${file}/runs?event=pull_request_target&per_page=20`)?.workflow_runs ?? [];
    const latest = runs.find(run => run?.status === 'completed');
    if (latest?.conclusion === 'startup_failure') {
      problems.push(
        `the latest pull_request_target run (${String(latest.created_at ?? '').slice(0, 10)}) ended in startup_failure, which is how a blocked event shows up`
      );
    }
  } catch (error) {
    // 404 means the workflow is not on the default branch yet, so there are no runs to read.
    if (!/HTTP 404/.test(String(error?.stderr ?? ''))) runsNote = ` Recent runs not checked (${ghFailure(error)}).`;
  }

  if (problems.length) return { name, status: 'warn', detail: `${problems.join('; ')}.${runsNote} ${see}` };
  return {
    name,
    status: 'ok',
    detail: `${repo} is public and policy ${allowedBy.join(', ')} allows pull_request_target for ${workflow.rel}.${runsNote}`,
  };
}

/**
 * Runs deterministic diagnostics for a repository and local environment without reading or printing secrets.
 */
export function diagnoseRepo({
  dir = '.',
  configFile = null,
  env = process.env,
  nodeVersion = process.versions.node,
  execImpl = defaultExec,
  repo = null,
  offline = false,
} = {}) {
  const checks = [];
  const runExec = (bin, args, opts = {}) => execImpl(bin, args, { env, ...opts });

  // 1. Node.js version against package.json engines floor.
  const floor = pkg.engines?.node ?? '>=26.13.1';
  const nodeOk = semverGte(nodeVersion, floor);
  checks.push({
    name: 'node',
    status: nodeOk ? 'ok' : 'fail',
    detail: nodeOk
      ? `v${nodeVersion} satisfies ${floor}`
      : `v${nodeVersion} does not satisfy required ${floor}`,
  });

  // Validate target directory upfront so nonexistent or non-directory paths fail cleanly.
  const targetDir = path.resolve(dir);
  let resolvedDir = null;
  try {
    if (!existsSync(targetDir) || !statSync(targetDir).isDirectory()) {
      checks.push({ name: 'dir', status: 'fail', detail: `not a directory: ${dir}` });
    } else {
      resolvedDir = realpathSync(targetDir);
    }
  } catch (error) {
    checks.push({ name: 'dir', status: 'fail', detail: `cannot inspect directory "${dir}": ${error.message}` });
  }
  if (!resolvedDir) {
    return { version: pkg.version, ok: false, checks };
  }

  // 2. Git repository detection.
  let repoRoot = resolvedDir;
  const gitCheck = probeBinary('git', ['rev-parse', '--show-toplevel'], (bin, args) =>
    runExec(bin, args, { cwd: resolvedDir })
  );
  if (gitCheck.ok && gitCheck.output) {
    try {
      repoRoot = realpathSync(gitCheck.output);
    } catch {
      repoRoot = gitCheck.output;
    }
    checks.push({ name: 'git', status: 'ok', detail: `repository root ${repoRoot}` });
  } else {
    checks.push({
      name: 'git',
      status: 'warn',
      detail: 'not inside a git repository (`centinela review` requires git).',
    });
  }

  // 3. Centinela config validation.
  let config = resolveConfig({});
  const explicitConfig = configFile !== null && configFile !== undefined;
  if (explicitConfig && String(configFile).trim() === '') {
    checks.push({ name: 'config', status: 'fail', detail: 'config file path is empty' });
  } else {
    const targetConfig = explicitConfig
      ? path.resolve(configFile)
      : path.join(repoRoot, '.github/centinela.json');
    try {
      if (existsSync(targetConfig) && statSync(targetConfig).isFile()) {
        config = parseConfig(readFileSync(targetConfig, 'utf8'));
        const relCfg = path.relative(repoRoot, targetConfig) || path.basename(targetConfig);
        checks.push({
          name: 'config',
          status: 'ok',
          detail: `${relCfg} valid (mode=${config.mode}, ai.provider=${config.ai.provider}, ai.profile=${config.ai.profile}, astGrep=${config.rules.astGrep?.length ?? 0})`,
        });
      } else if (explicitConfig) {
        checks.push({ name: 'config', status: 'fail', detail: `config file not found: ${configFile}` });
      } else {
        checks.push({
          name: 'config',
          status: 'warn',
          detail: 'No .github/centinela.json found (using built-in defaults).',
        });
      }
    } catch (error) {
      checks.push({ name: 'config', status: 'fail', detail: error.message });
    }
  }

  // 4. AI provider resolution (never echoes secret values).
  const badEnv = invalidProviderSetting(env);
  const resolvedProvider = resolveProvider(env, config);
  if (badEnv && (!config.ai?.provider || config.ai.provider === 'auto')) {
    checks.push({
      name: 'ai-provider',
      status: 'fail',
      detail: `invalid CENTINELA_AI_PROVIDER "${badEnv}" (expected auto, anthropic, openai, gemini, or github-models)`,
    });
  } else if (resolvedProvider) {
    checks.push({
      name: 'ai-provider',
      status: 'ok',
      detail: `active provider: ${resolvedProvider}`,
    });
  } else if (config.ai?.autoReview === 'off') {
    checks.push({
      name: 'ai-provider',
      status: 'ok',
      detail: 'AI auto-review is off (deterministic checks only).',
    });
  } else {
    checks.push({
      name: 'ai-provider',
      status: 'warn',
      detail: 'no local BYOK credentials in env (set ANTHROPIC_API_KEY, GEMINI_API_KEY, OPENAI_API_KEY, or GITHUB_MODELS_TOKEN for `centinela review --ai`; CI uses GitHub secrets).',
    });
  }

  // 5. Optional local `typos` binary.
  const typosBin = env.TYPOS_BIN || 'typos';
  const typosProbe = probeBinary(typosBin, ['--version'], runExec);
  if (typosProbe.ok) {
    checks.push({ name: 'typos', status: 'ok', detail: typosProbe.output || typosBin });
  } else if (env.TYPOS_BIN) {
    checks.push({
      name: 'typos',
      status: config.language?.typos === false ? 'warn' : 'fail',
      detail: `TYPOS_BIN "${env.TYPOS_BIN}" could not be executed.`,
    });
  } else {
    checks.push({
      name: 'typos',
      status: config.language?.typos === false ? 'ok' : 'warn',
      detail:
        config.language?.typos === false
          ? 'disabled in config'
          : `binary "${typosBin}" not found on PATH (local typo checks will be skipped).`,
    });
  }

  // 6. Optional local `ast-grep` binary (guarding against Linux shadow-utils `/usr/bin/sg`).
  const astNeeded = (config.rules?.astGrep?.length ?? 0) > 0;
  const astBin = env.AST_GREP_BIN || 'ast-grep';
  const astProbe = probeBinary(astBin, ['--version'], runExec);
  if (astProbe.ok && /ast-grep/i.test(astProbe.output)) {
    checks.push({ name: 'ast-grep', status: 'ok', detail: astProbe.output });
  } else if (!env.AST_GREP_BIN) {
    const sgProbe = probeBinary('sg', ['--version'], runExec);
    if (sgProbe.ok && /ast-grep/i.test(sgProbe.output)) {
      checks.push({ name: 'ast-grep', status: 'ok', detail: sgProbe.output });
    } else {
      checks.push({
        name: 'ast-grep',
        status: astNeeded ? 'warn' : 'ok',
        detail: astNeeded
          ? 'ast-grep not found on PATH (rules.astGrep configured; install ast-grep or set AST_GREP_BIN).'
          : 'not installed (optional; no rules.astGrep configured).',
      });
    }
  } else {
    checks.push({
      name: 'ast-grep',
      status: astNeeded ? 'fail' : 'warn',
      detail: astProbe.ok
        ? `AST_GREP_BIN "${env.AST_GREP_BIN}" did not identify as ast-grep.`
        : `AST_GREP_BIN "${env.AST_GREP_BIN}" could not be executed.`,
    });
  }

  // 7. Workflow alignment check.
  const { check: workflowCheck, workflow } = checkWorkflowFile({ root: repoRoot, config });
  checks.push(workflowCheck);

  // 8. Event policy for pull_request_target (read-only GitHub API calls through `gh`).
  if (workflow && !offline && workflowEvents(workflow.text).includes('pull_request_target')) {
    let target = null;
    if (repo) {
      target = { host: null, repo };
    } else {
      const remote = probeBinary('git', ['remote', 'get-url', 'origin'], (bin, args) =>
        runExec(bin, args, { cwd: repoRoot })
      );
      if (remote.ok) target = parseGitHubRemote(remote.output);
    }
    const hostArgs = target?.host && target.host !== 'github.com' ? ['--hostname', target.host] : [];
    const gh = apiPath => JSON.parse(runExec('gh', ['api', ...hostArgs, apiPath], { timeout: GH_TIMEOUT_MS }));
    const policyCheck = checkEventPolicy({ workflow, repo: target?.repo ?? null, gh });
    if (policyCheck) checks.push(policyCheck);
  }

  const ok = checks.every(c => c.status !== 'fail');
  return { version: pkg.version, ok, checks };
}

export function formatDoctorReport(report, asJson = false) {
  if (asJson) return JSON.stringify(report, null, 2);
  const icons = { ok: 'OK  ', warn: 'WARN', fail: 'FAIL' };
  const lines = [`centinela doctor v${report.version}`];
  for (const c of report.checks) {
    lines.push(`[${icons[c.status] ?? c.status}] ${c.name}: ${c.detail}`);
  }
  const fails = report.checks.filter(c => c.status === 'fail').length;
  const warns = report.checks.filter(c => c.status === 'warn').length;
  lines.push(
    '',
    fails
      ? `Result: ${fails} failure(s), ${warns} warning(s).`
      : warns
        ? `Result: ready with ${warns} warning(s).`
        : 'Result: all checks passed.'
  );
  return lines.join('\n');
}

export function runDoctorCli(argv = process.argv.slice(2), log = console.log, extra = {}) {
  let values;
  try {
    ({ values } = parseArgs({
      args: argv,
      strict: true,
      allowPositionals: false,
      options: DOCTOR_CLI_OPTIONS,
    }));
  } catch (error) {
    throw new Error(`centinela doctor: ${error.message}`);
  }
  if (values.help) {
    log(DOCTOR_USAGE);
    return 0;
  }
  if (values.repo !== undefined && !isValidRepo(values.repo)) {
    throw new Error(`centinela doctor: invalid --repo "${values.repo}" (expected owner/name)`);
  }
  const report = diagnoseRepo({
    dir: values.dir || '.',
    configFile: values.config ?? null,
    repo: values.repo ?? null,
    offline: Boolean(values.offline),
    ...extra,
  });
  log(formatDoctorReport(report, Boolean(values.json)));
  return report.ok ? 0 : 1;
}

if (isDirectExecution(import.meta.url)) {
  try {
    process.exit(runDoctorCli());
  } catch (error) {
    console.error(error.message);
    process.exit(1);
  }
}
