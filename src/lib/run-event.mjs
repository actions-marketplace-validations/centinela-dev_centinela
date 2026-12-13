/** A metadata-only record of one review run: counts, rule ids and cost; never prose, paths or logins. */
import { fingerprint, isFirstTimer } from './core.mjs';
import { estimateCostUsd } from './providers.mjs';

export const RUN_EVENT_SCHEMA = 1;
export const RUN_EVENT_PHASES = ['triage', 'ai-review', 'ai-triage'];
export const RUN_EVENT_KINDS = ['pr', 'issue'];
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
export function summarizeUsage(calls = []) {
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
    const cost = estimateCostUsd({ model: call.model, provider: call.provider, usage: cleanUsage });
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

function findingRecord(finding) {
  const fp =
    typeof finding.fingerprint === 'string' && FINGERPRINT_RE.test(finding.fingerprint)
      ? finding.fingerprint
      : fingerprint(finding);
  return {
    id: shortText(finding.id) ?? 'unknown',
    severity: finding.severity,
    fingerprint: fp,
    new: finding.isNew === true,
  };
}

/**
 * Builds the event a reporter receives when a run publishes its result. `findings` are the
 * published ones; a finding may carry its own `fingerprint`, otherwise the comment marker's is used.
 */
export function buildRunEvent({
  phase,
  kind,
  number,
  headSha = null,
  repository = null,
  engine = {},
  author = {},
  language = null,
  mode = null,
  profile = null,
  state = null,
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
  if (
    !Number.isFinite(startedAt) ||
    !Number.isFinite(endedAt) ||
    endedAt < startedAt ||
    Number.isNaN(new Date(endedAt).getTime())
  ) {
    throw new TypeError('run event needs startedAt <= endedAt in milliseconds');
  }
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
    repository: repositoryIds(repository),
    number,
    headSha: typeof headSha === 'string' && SHA_RE.test(headSha) ? headSha : null,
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
    approved: approved === true,
    status: RUN_EVENT_STATUSES.filter(name => safeStatus.includes(name)),
    counts,
    findings: published.slice(0, MAX_FINDINGS).map(findingRecord),
    size:
      size && typeof size.label === 'string'
        ? { label: size.label.slice(0, 8), lines: count(size.lines) }
        : null,
    usage: summarizeUsage(usage),
  };
}
