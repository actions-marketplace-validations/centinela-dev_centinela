/** A metadata-only record of one review run: counts, rule ids and cost; never prose, paths or logins. */
import { isFirstTimer, sha256 } from './core.mjs';
import { estimateCostUsd } from './providers.mjs';

export const RUN_EVENT_SCHEMA = 1;
export const RUN_EVENT_PHASES = ['triage', 'ai-review', 'ai-triage'];
export const RUN_EVENT_KINDS = ['pr', 'issue'];
export const RUN_EVENT_OUTCOMES = ['ok', 'too-large', 'refusal', 'truncated', 'unreadable'];
export const RUN_EVENT_SEVERITIES = ['blocking', 'maintainer', 'suggestion'];
export const RUN_EVENT_STATUSES = [
  'waiting-on-author',
  'needs-maintainer',
  'ready-for-maintainer',
  'needs-info',
];
const MAX_FINDINGS = 200;
const MAX_ID = 80;
const SHA_RE = /^[a-f0-9]{7,64}$/;
const FINGERPRINT_RE = /^[a-f0-9]{8,64}$/;

const positiveInt = value => (Number.isSafeInteger(value) && value > 0 ? value : null);
const count = value => (Number.isSafeInteger(value) && value > 0 ? value : 0);
const tokenCount = value =>
  Number.isFinite(value) && value > 0 ? Math.min(Math.trunc(value), Number.MAX_SAFE_INTEGER) : 0;
const shortText = value => (typeof value === 'string' && value ? value.slice(0, MAX_ID) : null);

function parsePositiveId(value) {
  if (typeof value === 'number') return positiveInt(value);
  if (typeof value === 'string' && /^\d+$/.test(value.trim())) {
    return positiveInt(Number(value.trim()));
  }
  return null;
}

/** Immutable GitHub ids for the repository, or null unless both are known; names can be renamed. */
function repositoryIds(repository) {
  const id = parsePositiveId(repository?.id);
  const ownerId = parsePositiveId(repository?.ownerId);
  return id && ownerId ? { id, ownerId } : null;
}

/** Token totals and estimated USD across every model call of the run, or null when none was made. */
export function summarizeUsage(calls = [], { now = Date.now() } = {}) {
  if (!Array.isArray(calls)) return null;
  const totals = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
  const models = new Set();
  let usd = 0;
  let provider = null;
  let made = false;
  for (const call of calls) {
    const raw = call?.usage;
    if (!raw || typeof raw !== 'object') continue;
    const cleanUsage = {
      input: tokenCount(Number(raw.input ?? raw.input_tokens ?? 0)),
      output: tokenCount(Number(raw.output ?? raw.output_tokens ?? 0)),
      cacheRead: tokenCount(Number(raw.cacheRead ?? raw.cache_read_input_tokens ?? 0)),
      cacheWrite: tokenCount(Number(raw.cacheWrite ?? raw.cache_creation_input_tokens ?? 0)),
    };
    if (!(cleanUsage.input || cleanUsage.output || cleanUsage.cacheRead || cleanUsage.cacheWrite)) {
      continue;
    }
    const cost = estimateCostUsd({ model: call.model, provider: call.provider, usage: cleanUsage, now });
    made = true;
    for (const field of Object.keys(totals)) totals[field] += cleanUsage[field];
    if (call.model) models.add(String(call.model).slice(0, MAX_ID));
    provider ??= shortText(call.provider);
    const callUsd =
      typeof cost?.usd === 'number' && Number.isFinite(cost.usd) && cost.usd >= 0 ? cost.usd : null;
    // One call without a known price makes the total unknown rather than understated.
    usd = usd === null || callUsd === null ? null : usd + callUsd;
  }
  if (!made) return null;
  return {
    ...totals,
    usd: usd === null ? null : Number(usd.toFixed(6)),
    models: [...models].sort(),
    provider,
  };
}

function findingRecord(finding, repo) {
  const id = shortText(finding.id) ?? 'unknown';
  // Keyed by the rule alone: a hashed path or package name could be guessed back.
  const baseFp =
    typeof finding.fingerprint === 'string' && FINGERPRINT_RE.test(finding.fingerprint)
      ? finding.fingerprint
      : sha256(id).slice(0, 8);
  return {
    id,
    severity: finding.severity,
    fingerprint: repo ? sha256(`${repo.id}:${repo.ownerId}\0${baseFp}`).slice(0, 12) : baseFp,
    new: finding.isNew === true,
  };
}

/**
 * Builds the event a reporter receives when a run publishes its result or a paid call fails.
 * `findings` are the published ones; an AI finding carries its own `fingerprint`.
 */
export function buildRunEvent({
  phase,
  kind,
  number,
  headSha = null,
  repository = null,
  defaultBranch = null,
  engine = {},
  author = {},
  language = null,
  mode = null,
  profile = null,
  state = null,
  outcome = 'ok',
  approved = false,
  status = [],
  findings = [],
  resolved = 0,
  size = null,
  usage = [],
  startedAt,
  endedAt,
}) {
  if (!RUN_EVENT_PHASES.includes(phase)) throw new TypeError(`unknown run event phase: ${phase}`);
  if (!RUN_EVENT_KINDS.includes(kind)) throw new TypeError(`unknown run event kind: ${kind}`);
  if (!positiveInt(number)) throw new TypeError('run event number must be a positive integer');
  const resolvedOutcome = outcome ?? 'ok';
  if (!RUN_EVENT_OUTCOMES.includes(resolvedOutcome)) {
    throw new TypeError(`unknown run event outcome: ${resolvedOutcome}`);
  }
  if (
    !Number.isFinite(startedAt) ||
    !Number.isFinite(endedAt) ||
    endedAt < startedAt ||
    Number.isNaN(new Date(endedAt).getTime())
  ) {
    throw new TypeError('run event needs startedAt <= endedAt in milliseconds');
  }
  const repo = repositoryIds(repository);
  const safeEngine = engine ?? {};
  const safeAuthor = author ?? {};
  const safeStatus = Array.isArray(status) ? status : [];
  const safeFindings = Array.isArray(findings) ? findings : [];
  const published = safeFindings.filter(f => RUN_EVENT_SEVERITIES.includes(f?.severity));
  const counts = { blocking: 0, maintainer: 0, suggestion: 0, new: 0, resolved: count(resolved) };
  for (const finding of published) {
    counts[finding.severity]++;
    if (finding.isNew === true) counts.new++;
  }
  return {
    schema: RUN_EVENT_SCHEMA,
    phase,
    kind,
    at: new Date(endedAt).toISOString(),
    durationMs: Math.round(endedAt - startedAt),
    repository: repo,
    number,
    headSha: typeof headSha === 'string' && SHA_RE.test(headSha) ? headSha : null,
    defaultBranch: typeof defaultBranch === 'boolean' ? defaultBranch : null,
    engine: { version: shortText(safeEngine.version), rules: shortText(safeEngine.rules) },
    author: {
      firstTime: isFirstTimer(safeAuthor.association),
      bot: safeAuthor.type === 'Bot' || String(safeAuthor.login ?? '').endsWith('[bot]'),
      maintainer: safeAuthor.maintainer === true,
    },
    language: shortText(language),
    mode: shortText(mode),
    profile: shortText(profile),
    state: ['success', 'failure', 'pending'].includes(state) ? state : null,
    outcome: resolvedOutcome,
    approved: approved === true,
    status: RUN_EVENT_STATUSES.filter(name => safeStatus.includes(name)),
    counts,
    findings: published.slice(0, MAX_FINDINGS).map(finding => findingRecord(finding, repo)),
    size:
      size && typeof size.label === 'string'
        ? { label: size.label.slice(0, 8), lines: count(size.lines) }
        : null,
    usage: summarizeUsage(usage, { now: endedAt }),
  };
}
