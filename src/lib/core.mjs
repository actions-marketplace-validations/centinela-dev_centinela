import { createHash } from 'node:crypto';

export const MARKER = 'centinela';
const FIRST_TIMERS = new Set(['FIRST_TIME_CONTRIBUTOR', 'FIRST_TIMER']);

/** Whether GitHub's author association marks a first contribution to the repository. */
export const isFirstTimer = association => FIRST_TIMERS.has(association);

const MAX_BRACE_GROUPS = 4;
const MAX_BRACE_OPTIONS = 16;
const MAX_STARS = 6;

const isEscape = (text, i) => text[i] === '\\' && i + 1 < text.length;
const literal = char => char.replace(/[.+*?^${}()|[\]\\]/g, '\\$&');
const runEnd = (glob, from) => {
  let end = from;
  while ((glob[end] === '*' || glob[end] === '?') && !(end > from && glob.startsWith('**/', end))) end++;
  return end;
};
const isStar = token => token === '.*' || token === '[^/]*';

/** Index of the `}` closing the `{` at `open`, or -1. */
function closingBrace(glob, open) {
  let depth = 0;
  for (let i = open; i < glob.length; i++) {
    if (isEscape(glob, i)) i++;
    else if (glob[i] === '{') depth++;
    else if (glob[i] === '}' && --depth === 0) return i;
  }
  return -1;
}

/** Comma-separated alternatives of a brace body, ignoring commas inside nested braces. */
function alternatives(body) {
  const parts = [];
  let depth = 0;
  let from = 0;
  for (let i = 0; i < body.length; i++) {
    if (isEscape(body, i)) i++;
    else if (body[i] === '{') depth++;
    else if (body[i] === '}') depth--;
    else if (body[i] === ',' && depth === 0) {
      parts.push(body.slice(from, i));
      from = i + 1;
    }
  }
  parts.push(body.slice(from));
  return parts;
}

/** A run of `*` and `?` as one expression with its unbounded quantifiers merged, and how many remain. */
function wildcardRun(run) {
  if (!run.includes('**')) {
    const fixed = [...run].filter(char => char === '?').length;
    return run.includes('*')
      ? { source: `[^/]{${fixed},}`, stars: 1 }
      : { source: '[^/]'.repeat(fixed), stars: 0 };
  }
  const tokens = [];
  for (let i = 0; i < run.length; i++) {
    const double = run[i] === '*' && run[i + 1] === '*';
    if (double) i++;
    const token = run[i] === '?' ? '[^/]' : double ? '.*' : '[^/]*';
    const last = tokens.at(-1);
    if (isStar(token) && isStar(last)) tokens[tokens.length - 1] = token === '.*' || last === '.*' ? '.*' : last;
    else tokens.push(token);
  }
  return { source: tokens.join(''), stars: tokens.filter(isStar).length };
}

class BudgetError extends Error {
  constructor(kind) {
    super(kind);
    this.kind = kind;
  }
}

function translate(glob, state) {
  let source = '';
  for (let i = 0; i < glob.length; i++) {
    const char = glob[i];
    if (char === '*' && glob[i + 1] === '*' && glob[i + 2] === '/') {
      if (!source.endsWith('(?:.*/)?')) source += '(?:.*/)?';
      i += 2;
    } else if (char === '*' || char === '?') {
      const end = runEnd(glob, i);
      const run = wildcardRun(glob.slice(i, end));
      state.starCount += run.stars;
      if (state.starCount > MAX_STARS) throw new BudgetError('stars');
      source += run.source;
      i = end - 1;
    } else if (isEscape(glob, i)) {
      source += literal(glob[++i]);
    } else if (state.braces && char === '{' && closingBrace(glob, i) > 0) {
      const end = closingBrace(glob, i);
      const options = alternatives(glob.slice(i + 1, end));
      if (options.length > 1) {
        state.groups++;
        state.options += options.length;
        if (state.groups > MAX_BRACE_GROUPS || state.options > MAX_BRACE_OPTIONS) throw new BudgetError('braces');
        const base = state.starCount;
        let most = base;
        const unique = [...new Set(options)].map(option => {
          state.starCount = base;
          const part = translate(option, state);
          most = Math.max(most, state.starCount);
          return part;
        });
        state.starCount = most;
        source += unique.length > 1 ? `(?:${unique.join('|')})` : unique[0];
        i = end;
      } else {
        source += '\\{';
      }
    } else {
      source += literal(char);
    }
  }
  return source;
}

/** Escapes a real file name so it matches only itself: no wildcard, alternation or escape survives. */
export const escapeGlob = name => name.replace(/[*?{}\\]/g, '\\$&');

// Keeps `*` from merging with a neighbouring `*` or `/` once an alternative is spliced in.
const JOIN = '\0';

/** Brace-free globs equivalent to `glob`; throws a braces BudgetError when the groups or options go over budget. */
function expandBraces(glob, state) {
  for (let i = 0; i < glob.length; i++) {
    if (isEscape(glob, i)) {
      i++;
      continue;
    }
    if (glob[i] !== '{') continue;
    const end = closingBrace(glob, i);
    const options = end > 0 ? alternatives(glob.slice(i + 1, end)) : [];
    if (options.length < 2) {
      glob = `${glob.slice(0, i)}\\${glob.slice(i)}`;
      i++;
      continue;
    }
    state.groups++;
    state.options += options.length;
    if (state.groups > MAX_BRACE_GROUPS || state.options > MAX_BRACE_OPTIONS) throw new BudgetError('braces');
    const before = glob.slice(0, i);
    const after = glob.slice(end + 1);
    return [...new Set(options)].flatMap(option => expandBraces(`${before}${JOIN}${option}${JOIN}${after}`, state));
  }
  return [glob];
}

/** Tokens of a brace-free glob, split into runs exactly as `translate` does. */
function tokenize(glob) {
  const tokens = [];
  for (let i = 0; i < glob.length; i++) {
    const char = glob[i];
    if (char === '*' && glob[i + 1] === '*' && glob[i + 2] === '/') {
      tokens.push('dirs');
      i += 2;
    } else if (char === '*' || char === '?') {
      const end = runEnd(glob, i);
      for (; i < end; i++) {
        if (glob[i] === '?') tokens.push('one');
        else if (glob[i + 1] === '*' && i + 1 < end) {
          tokens.push('deep');
          i++;
        } else tokens.push('star');
      }
      i = end - 1;
    } else if (char !== JOIN) {
      tokens.push(isEscape(glob, i) ? glob[++i] : char);
    }
  }
  return tokens;
}

/** Matches one tokenized glob in O(tokens x length), however many wildcards it has. */
function matchTokens(tokens, file) {
  const n = file.length;
  let next = Array.from({ length: n + 1 }, (_, j) => j === n);
  for (let t = tokens.length - 1; t >= 0; t--) {
    const token = tokens[t];
    const cur = new Array(n + 1).fill(false);
    let seen = false;
    for (let j = n; j >= 0; j--) {
      const char = file[j];
      if (token === 'star') cur[j] = next[j] || (j < n && char !== '/' && cur[j + 1]);
      else if (token === 'deep') cur[j] = next[j] || (j < n && cur[j + 1]);
      else if (token === 'dirs') {
        seen = j < n && ((char === '/' && next[j + 1]) || seen);
        cur[j] = next[j] || seen;
      } else if (token === 'one') cur[j] = j < n && char !== '/' && next[j + 1];
      else cur[j] = j < n && char === token && next[j + 1];
    }
    next = cur;
  }
  return next[0];
}

/** Glob with too many `*` for a backtracking RegExp: same meaning, linear matcher, wildcards stay wildcards. */
function linearMatcher(glob, braces) {
  let globs = [glob];
  if (braces) {
    try {
      globs = expandBraces(glob, { groups: 0, options: 0 });
    } catch (error) {
      if (!(error instanceof BudgetError)) throw error;
    }
  }
  const all = globs.map(tokenize);
  return { test: file => all.some(tokens => matchTokens(tokens, file)) };
}

/**
 * Glob to a RegExp-like matcher with `test(file)`: `*`, `**`, `?` and `{a,b}` alternation; a backslash makes the
 * next character literal. Unclosed braces, or too many brace groups or options, keep those characters literal.
 * Too many `*` switch to a linear matcher, so wildcards never become literals.
 */
export function globToRegExp(glob) {
  const state = { braces: true };
  for (;;) {
    try {
      Object.assign(state, { groups: 0, options: 0, starCount: 0 });
      return new RegExp(`^${translate(glob, state)}$`);
    } catch (error) {
      if (!(error instanceof BudgetError)) throw error;
      if (error.kind === 'stars') return linearMatcher(glob, state.braces);
      state.braces = false;
    }
  }
}

export function matcher(globs = []) {
  const patterns = globs.map(globToRegExp);
  return file => patterns.some(pattern => pattern.test(file));
}

/** Added lines of a unified diff patch with their line numbers in the new file. */
export function addedLines(patch) {
  if (!patch) return [];
  const lines = [];
  let next = 0;
  for (const raw of patch.split('\n')) {
    const hunk = raw.match(/^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
    if (hunk) {
      next = Number(hunk[1]);
      continue;
    }
    if (raw.startsWith('+')) lines.push({ line: next++, text: raw.slice(1) });
    else if (!raw.startsWith('-') && !raw.startsWith('\\')) next++;
  }
  return lines;
}

const MAX_HEADING = 200;

/** HTML comments removed with a linear scan; an unclosed comment hides the rest. */
export function stripComments(text = '') {
  let out = '';
  let index = 0;
  while (index < text.length) {
    const open = text.indexOf('<!--', index);
    if (open < 0) return out + text.slice(index);
    out += text.slice(index, open);
    const close = text.indexOf('-->', open + 4);
    if (close < 0) return out;
    index = close + 3;
  }
  return out;
}

/** The text of a `##` or `###` Markdown heading, or null; parsed without backtracking regexes. */
export function headingOf(line) {
  let level = 0;
  while (line[level] === '#') level++;
  if (level < 2 || level > 3 || !/[ \t]/.test(line[level] ?? '')) return null;
  const text = line.slice(level).trim();
  return text ? text.slice(0, MAX_HEADING) : null;
}

/** A heading reduced to what decides a match: "What (v2)?" and "what" are the same section. */
export function normalizeHeading(text) {
  const trimPunctuation = value => {
    let end = value.length;
    while (end > 0 && '?:.'.includes(value[end - 1])) end--;
    return value.slice(0, end).trim();
  };
  let value = trimPunctuation(text.slice(0, MAX_HEADING).trim().toLowerCase());
  if (value.endsWith(')')) {
    const open = value.lastIndexOf('(');
    if (open > 0) value = value.slice(0, open).trim();
  }
  return trimPunctuation(value);
}

/** Markdown section bodies keyed by lowercased heading, HTML comments removed. */
export function sections(body = '') {
  const result = new Map();
  let current = null;
  const clean = stripComments(body).replace(/\r\n/g, '\n');
  for (const line of clean.split('\n')) {
    const heading = headingOf(line);
    if (heading) {
      current = heading.toLowerCase();
      result.set(current, '');
    } else if (current) {
      result.set(current, `${result.get(current)}${line}\n`);
    }
  }
  for (const [key, value] of result) result.set(key, value.trim());
  return result;
}

export function section(parsed, names) {
  const wanted = new Set(names.map(normalizeHeading));
  // Bilingual issue-form headings look like "Steps to reproduce / Pasos para reproducir".
  for (const [heading, content] of parsed) {
    if (heading.split(' / ').some(part => wanted.has(normalizeHeading(part)))) return content;
  }
  return null;
}

/** Whole-word, case-insensitive regex that treats accented letters as word characters. */
export function words(list) {
  return new RegExp(`(?<!\\p{L})(?:${list.join('|')})(?!\\p{L})`, 'giu');
}

const SPANISH = words(
  'el la los las que para con por una del cuando pero como esto está cómo qué porque también pasos'.split(
    ' '
  )
);
const ENGLISH = words(
  'the and for with when this that but from should steps because what how why'.split(' ')
);

export function detectLanguage(...texts) {
  const text = texts.join(' ');
  const es = text.match(SPANISH)?.length ?? 0;
  const en = text.match(ENGLISH)?.length ?? 0;
  return es > en ? 'es' : 'en';
}

export function sha256(value) {
  return createHash('sha256').update(value).digest('hex');
}

export function reviewKey({ rulesVersion, kind, headSha = '', title, body, labels = [] }) {
  return sha256(
    JSON.stringify([rulesVersion, kind, headSha, title ?? '', body ?? '', [...labels].sort()])
  ).slice(0, 32);
}

const MARKER_LINE = new RegExp(`^<!-- ${MARKER} key=([a-f0-9]+)((?: [a-z]+=[a-f0-9,]*)*) -->`);

/** The hidden first line of the comment: review key, approval, approved tree and finding fingerprints. */
export function markerFor(key, { approved = null, tree = null, seen = [] } = {}) {
  const fields = [`key=${key}`];
  if (approved) fields.push(`approved=${approved}`);
  if (approved && tree) fields.push(`tree=${tree}`);
  fields.push(`seen=${seen.join(',')}`);
  return `<!-- ${MARKER} ${fields.join(' ')} -->`;
}

/** The fields of a Centinela marker, or null when the text does not start with one. */
export function parseMarker(text = '') {
  const match = text.match(MARKER_LINE);
  if (!match) return null;
  const fields = Object.fromEntries(
    match[2]
      .trim()
      .split(' ')
      .filter(Boolean)
      .map(pair => pair.split('='))
  );
  return {
    key: match[1],
    approved: fields.approved || null,
    tree: fields.tree || null,
    seen: fields.seen === undefined ? null : fields.seen.split(',').filter(Boolean),
  };
}

export function readMarker(text = '') {
  return parseMarker(text)?.key ?? null;
}

export function readApproval(text = '') {
  return parseMarker(text)?.approved ?? null;
}

const MAX_SEEN = 100;

/** A short id for a finding that survives line shifts: the rule, the file and its subject. */
export function fingerprint(finding) {
  const subject = finding.params?.sha ?? finding.params?.name ?? finding.params?.key ?? '';
  return sha256([finding.id, finding.file ?? '', subject].join('\0')).slice(0, 8);
}

/**
 * Compares this review with the previous one: marks findings it did not have and counts the
 * ones that are gone. Without a previous list nothing is new.
 */
export function compareFindings(findings, previousSeen) {
  const seen = [...new Set(findings.map(fingerprint))].slice(0, MAX_SEEN);
  if (!previousSeen) return { findings, seen, resolved: 0 };
  const before = new Set(previousSeen);
  const now = new Set(findings.map(fingerprint));
  return {
    findings: findings.map(f => (before.has(fingerprint(f)) ? f : { ...f, isNew: true })),
    seen,
    resolved: previousSeen.filter(id => !now.has(id)).length,
  };
}
