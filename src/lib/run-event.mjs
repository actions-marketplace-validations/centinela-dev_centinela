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

const positiveInt = value => (Number.isSafeInteger(value) && value > 0 ? value : null);
const count = value => (Number.isSafeInteger(value) && value > 0 ? value : 0);
const shortText = value => (typeof value === 'string' && value ? value.slice(0, MAX_ID) : null);

/** Immutable GitHub ids for the repository, or null unless both are known; names can be renamed. */
function repositoryIds(repository) {
  const id = positiveInt(Number(repository?.id));
  const ownerId = positiveInt(Number(repository?.ownerId));
  return id && ownerId ? { id, ownerId } : null;
}

/** Token totals and estimated USD across every model call of the run, or null when none was made. */
export function summarizeUsage(calls = []) {
  const totals = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
  const models = new Set();
  let usd = 0;
  let provider = null;
  let made = false;
  for (const call of calls) {
    const cost = estimateCostUsd(call ?? {});
    if (!cost || !(cost.input || cost.output || cost.cacheRead || cost.cacheWrite)) continue;
    made = true;
    for (const field of Object.keys(totals)) totals[field] += cost[field];
    if (call.model) models.add(String(call.model).slice(0, MAX_ID));
    provider ??= shortText(call.provider);
    // One call without a known price makes the total unknown rather than understated.
    usd = usd === null || cost.usd === null ? null : usd + cost.usd;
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
  return {
    id: shortText(finding.id) ?? 'unknown',
    severity: finding.severity,
    fingerprint: shortText(finding.fingerprint) ?? fingerprint(finding),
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
  if (!Number.isFinite(startedAt) || !Number.isFinite(endedAt) || endedAt < startedAt) {
    throw new TypeError('run event needs startedAt <= endedAt in milliseconds');
  }
  const published = findings.filter(f => RUN_EVENT_SEVERITIES.includes(f?.severity));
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
    headSha: /^[a-f0-9]{7,64}$/.test(headSha ?? '') ? headSha : null,
    engine: { version: shortText(engine.version), rules: shortText(engine.rules) },
    author: {
      firstTime: isFirstTimer(author.association),
      bot: author.type === 'Bot' || String(author.login ?? '').endsWith('[bot]'),
      maintainer: author.maintainer === true,
    },
    language: shortText(language),
    mode: shortText(mode),
    profile: shortText(profile),
    state: ['success', 'failure', 'pending'].includes(state) ? state : null,
    approved: approved === true,
    status: RUN_EVENT_STATUSES.filter(name => status.includes(name)),
    counts,
    findings: published.slice(0, MAX_FINDINGS).map(findingRecord),
    size:
      size && typeof size.label === 'string'
        ? { label: size.label.slice(0, 8), lines: count(size.lines) }
        : null,
    usage: summarizeUsage(usage),
  };
}
