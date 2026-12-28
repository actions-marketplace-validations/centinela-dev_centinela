/** Metadata-only run event contract builders and validators (zero prose, paths, or logins). */
import { createHash } from 'node:crypto';
import { estimateCostUsd } from './pricing.mjs';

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

const FIRST_TIMERS = new Set(['FIRST_TIME_CONTRIBUTOR', 'FIRST_TIMER']);
const MAX_FINDINGS = 200;
const MAX_ID = 80;
const SHA_RE = /^[a-f0-9]{7,64}$/;
const FINGERPRINT_RE = /^[a-f0-9]{8,64}$/;
const RFC3339_RE =
  /^\d{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12]\d|3[01])[Tt](?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d{1,9})?(?:[Zz]|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/;
const ALLOWED_TOP_KEYS = new Set([
  'schema',
  'phase',
  'kind',
  'at',
  'durationMs',
  'repository',
  'number',
  'headSha',
  'defaultBranch',
  'engine',
  'author',
  'language',
  'mode',
  'profile',
  'state',
  'outcome',
  'approved',
  'status',
  'counts',
  'findings',
  'size',
  'usage',
]);
const ALLOWED_REPO_KEYS = new Set(['id', 'ownerId']);
const ALLOWED_ENGINE_KEYS = new Set(['version', 'rules']);
const ALLOWED_AUTHOR_KEYS = new Set(['firstTime', 'bot', 'maintainer']);
const ALLOWED_COUNTS_KEYS = new Set(['blocking', 'maintainer', 'suggestion', 'new', 'resolved']);
const ALLOWED_FINDING_KEYS = new Set(['id', 'severity', 'fingerprint', 'new']);
const ALLOWED_SIZE_KEYS = new Set(['label', 'lines']);
const ALLOWED_USAGE_KEYS = new Set([
  'input',
  'output',
  'cacheRead',
  'cacheWrite',
  'usd',
  'models',
  'provider',
]);
const ALLOWED_STATES = new Set(['success', 'failure', 'pending']);

const sha256 = value => createHash('sha256').update(value).digest('hex');
const isFirstTimer = association => FIRST_TIMERS.has(association);
const positiveInt = value => (Number.isSafeInteger(value) && value > 0 ? value : null);
const nonNegInt = value => Number.isSafeInteger(value) && value >= 0;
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

/** Builds a metadata-only run event matching schema/run-event.schema.json. */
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

function isPlainObject(value) {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

function checkAllowedKeys(obj, allowed, scope, errors) {
  for (const key of Object.keys(obj)) {
    if (!allowed.has(key)) {
      errors.push(scope ? `unexpected property in ${scope}: ${key}` : `unexpected property: ${key}`);
    }
  }
}

function checkRequiredNullableString(obj, key, maxLen, scope, errors) {
  const label = scope ? `${scope}.${key}` : key;
  if (!Object.hasOwn(obj, key)) {
    errors.push(`${label} is required`);
    return;
  }
  const value = obj[key];
  if (value !== null && (typeof value !== 'string' || value.length > maxLen)) {
    errors.push(`${label} must be null or a string of at most ${maxLen} chars`);
  }
}

function isValidRfc3339(value) {
  if (typeof value !== 'string' || !RFC3339_RE.test(value)) return false;
  const year = Number(value.slice(0, 4));
  const month = Number(value.slice(5, 7));
  const day = Number(value.slice(8, 10));
  const maxDay = new Date(Date.UTC(year, month, 0)).getUTCDate();
  return day <= maxDay && !Number.isNaN(Date.parse(value));
}

/** Validates an already-serialized run event against schema/run-event.schema.json invariants. */
export function validateRunEvent(event) {
  const errors = [];
  if (!isPlainObject(event)) {
    return { valid: false, errors: ['event must be a JSON object'] };
  }
  checkAllowedKeys(event, ALLOWED_TOP_KEYS, '', errors);
  if (event.schema !== RUN_EVENT_SCHEMA) errors.push('schema must be 1');
  if (!RUN_EVENT_PHASES.includes(event.phase)) errors.push('invalid phase');
  if (!RUN_EVENT_KINDS.includes(event.kind)) errors.push('invalid kind');
  if (!isValidRfc3339(event.at)) errors.push('invalid at timestamp');
  if (!nonNegInt(event.durationMs)) errors.push('durationMs must be a non-negative integer');
  if (!Object.hasOwn(event, 'repository')) {
    errors.push('repository is required');
  } else if (event.repository !== null) {
    if (!isPlainObject(event.repository)) {
      errors.push('repository must be null or { id, ownerId } positive integers');
    } else {
      checkAllowedKeys(event.repository, ALLOWED_REPO_KEYS, 'repository', errors);
      if (!positiveInt(event.repository.id) || !positiveInt(event.repository.ownerId)) {
        errors.push('repository must be null or { id, ownerId } positive integers');
      }
    }
  }
  if (!positiveInt(event.number)) errors.push('number must be a positive integer');
  if (!Object.hasOwn(event, 'headSha')) {
    errors.push('headSha is required');
  } else if (event.headSha !== null && (typeof event.headSha !== 'string' || !SHA_RE.test(event.headSha))) {
    errors.push('headSha must be null or 7-64 lowercase hex chars');
  }
  if (
    Object.hasOwn(event, 'defaultBranch') &&
    event.defaultBranch !== null &&
    typeof event.defaultBranch !== 'boolean'
  ) {
    errors.push('defaultBranch must be null or boolean');
  }
  if (!isPlainObject(event.engine)) {
    errors.push('engine must be an object');
  } else {
    checkAllowedKeys(event.engine, ALLOWED_ENGINE_KEYS, 'engine', errors);
    checkRequiredNullableString(event.engine, 'version', MAX_ID, 'engine', errors);
    checkRequiredNullableString(event.engine, 'rules', MAX_ID, 'engine', errors);
  }
  if (!isPlainObject(event.author)) {
    errors.push('author must be an object');
  } else {
    checkAllowedKeys(event.author, ALLOWED_AUTHOR_KEYS, 'author', errors);
    for (const field of ['firstTime', 'bot', 'maintainer']) {
      if (typeof event.author[field] !== 'boolean') {
        errors.push(`author.${field} must be boolean`);
      }
    }
  }
  checkRequiredNullableString(event, 'language', MAX_ID, '', errors);
  checkRequiredNullableString(event, 'mode', MAX_ID, '', errors);
  checkRequiredNullableString(event, 'profile', MAX_ID, '', errors);
  if (!Object.hasOwn(event, 'state')) {
    errors.push('state is required');
  } else if (event.state !== null && !ALLOWED_STATES.has(event.state)) {
    errors.push('state must be success, failure, pending, or null');
  }
  if (!RUN_EVENT_OUTCOMES.includes(event.outcome)) errors.push('invalid outcome');
  if (typeof event.approved !== 'boolean') errors.push('approved must be boolean');
  if (!Array.isArray(event.status)) {
    errors.push('invalid status array');
  } else {
    const seenStatus = new Set();
    for (const s of event.status) {
      if (!RUN_EVENT_STATUSES.includes(s)) {
        errors.push('invalid status array');
        break;
      }
      if (seenStatus.has(s)) {
        errors.push(`duplicate status value: ${s}`);
        break;
      }
      seenStatus.add(s);
    }
  }
  if (!isPlainObject(event.counts)) {
    errors.push('invalid counts object');
  } else {
    checkAllowedKeys(event.counts, ALLOWED_COUNTS_KEYS, 'counts', errors);
    if (!['blocking', 'maintainer', 'suggestion', 'new', 'resolved'].every(k => nonNegInt(event.counts[k]))) {
      errors.push('invalid counts object');
    }
  }
  if (!Array.isArray(event.findings) || event.findings.length > MAX_FINDINGS) {
    errors.push('findings must be an array of at most 200 items');
  } else {
    for (let i = 0; i < event.findings.length; i++) {
      const f = event.findings[i];
      if (!isPlainObject(f)) {
        errors.push(`invalid finding at index ${i}`);
        continue;
      }
      checkAllowedKeys(f, ALLOWED_FINDING_KEYS, `findings[${i}]`, errors);
      if (
        typeof f.id !== 'string' ||
        !f.id ||
        f.id.length > MAX_ID ||
        !RUN_EVENT_SEVERITIES.includes(f.severity) ||
        typeof f.fingerprint !== 'string' ||
        !FINGERPRINT_RE.test(f.fingerprint) ||
        typeof f.new !== 'boolean'
      ) {
        errors.push(`invalid finding at index ${i}`);
      }
    }
  }
  if (!Object.hasOwn(event, 'size')) {
    errors.push('size is required');
  } else if (event.size !== null) {
    if (!isPlainObject(event.size)) {
      errors.push('size must be null or { label, lines }');
    } else {
      checkAllowedKeys(event.size, ALLOWED_SIZE_KEYS, 'size', errors);
      if (typeof event.size.label !== 'string' || event.size.label.length > 8 || !nonNegInt(event.size.lines)) {
        errors.push('invalid size object');
      }
    }
  }
  if (!Object.hasOwn(event, 'usage')) {
    errors.push('usage is required');
  } else if (event.usage !== null) {
    if (!isPlainObject(event.usage)) {
      errors.push('usage must be null or an object');
    } else {
      checkAllowedKeys(event.usage, ALLOWED_USAGE_KEYS, 'usage', errors);
      for (const field of ['input', 'output', 'cacheRead', 'cacheWrite']) {
        if (!nonNegInt(event.usage[field])) errors.push(`usage.${field} must be a non-negative integer`);
      }
      if (!Object.hasOwn(event.usage, 'usd')) {
        errors.push('usage.usd is required');
      } else if (
        event.usage.usd !== null &&
        (typeof event.usage.usd !== 'number' || !Number.isFinite(event.usage.usd) || event.usage.usd < 0)
      ) {
        errors.push('usage.usd must be null or a non-negative finite number');
      }
      if (
        !Array.isArray(event.usage.models) ||
        event.usage.models.some(m => typeof m !== 'string' || m.length > MAX_ID)
      ) {
        errors.push(`usage.models must be an array of strings of at most ${MAX_ID} chars`);
      }
      checkRequiredNullableString(event.usage, 'provider', MAX_ID, 'usage', errors);
    }
  }
  return { valid: errors.length === 0, errors };
}
