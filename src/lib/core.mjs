import { createHash } from 'node:crypto';

export const MARKER = 'centinela';
const FIRST_TIMERS = new Set(['FIRST_TIME_CONTRIBUTOR', 'FIRST_TIMER']);

/** Whether GitHub's author association marks a first contribution to the repository. */
export const isFirstTimer = association => FIRST_TIMERS.has(association);

const isEscape = (text, i) => text[i] === '\\' && i + 1 < text.length;
const runEnd = (glob, from) => {
  let end = from;
  while ((glob[end] === '*' || glob[end] === '?') && !(end > from && glob.startsWith('**/', end))) end++;
  return end;
};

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

/** Escapes a real file name so it matches only itself: no wildcard, alternation or escape survives. */
export const escapeGlob = name => name.replace(/[*?{}\\]/g, '\\$&');

/** Tokens of a glob: literal characters, `one`, `star`, `deep`, `dirs` and `{ options }` for `{a,b}`. */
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
    } else if (isEscape(glob, i)) {
      tokens.push(glob[++i]);
    } else if (char === '{' && closingBrace(glob, i) > 0) {
      const end = closingBrace(glob, i);
      const options = alternatives(glob.slice(i + 1, end));
      if (options.length > 1) {
        tokens.push({ options: options.map(tokenize) });
        i = end;
      } else tokens.push(char);
    } else {
      tokens.push(char);
    }
  }
  return tokens;
}

/** Positions reachable from the `from` set after `tokens`, in O(tokens x length) with no backtracking. */
function advance(tokens, file, from) {
  const n = file.length;
  let at = from;
  for (const token of tokens) {
    let out = new Uint8Array(n + 1);
    if (typeof token === 'object') {
      for (const option of token.options) {
        const reached = advance(option, file, at);
        for (let j = 0; j <= n; j++) out[j] |= reached[j];
      }
    } else if (token === 'star' || token === 'deep') {
      for (let j = 0; j <= n; j++) out[j] = at[j] || (j > 0 && out[j - 1] && (token === 'deep' || file[j - 1] !== '/'));
    } else if (token === 'dirs') {
      let seen = 0;
      for (let j = 0; j <= n; j++) {
        out[j] = at[j] || (j > 0 && file[j - 1] === '/' && seen);
        seen ||= at[j];
      }
    } else {
      for (let j = 0; j < n; j++) {
        if (at[j] && (token === 'one' ? file[j] !== '/' : file[j] === token)) out[j + 1] = 1;
      }
    }
    at = out;
  }
  return at;
}

/**
 * Glob to a matcher with `test(file)`: `*`, `**`, `?` and `{a,b}` alternation (nested too); a backslash makes the
 * next character literal. Unclosed braces and `{a}` stay literal. It never backtracks, so no glob can stall a run
 * or lose its wildcards, and `*` and `**` also span newlines in file names.
 */
export function globToRegExp(glob) {
  const tokens = tokenize(glob);
  return {
    test(file) {
      const start = new Uint8Array(file.length + 1);
      start[0] = 1;
      return advance(tokens, file, start)[file.length] === 1;
    },
  };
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
const MAX_CHAR = 0x10ffff;
const MAX_FINITE_BRANCHING = 1000;
const ALL_RANGES = [[0, MAX_CHAR]];
const DIGIT_RANGES = [[0x30, 0x39]];
const WORD_RANGES = [[0x30, 0x39], [0x41, 0x5a], [0x5f, 0x5f], [0x61, 0x7a]];
const SPACE_RANGES = [
  [0x09, 0x0d],
  [0x20, 0x20],
  [0xa0, 0xa0],
  [0x1680, 0x1680],
  [0x2000, 0x200a],
  [0x2028, 0x2029],
  [0x202f, 0x202f],
  [0x205f, 0x205f],
  [0x3000, 0x3000],
  [0xfeff, 0xfeff],
];
const LINE_TERMINATOR_RANGES = [[0x0a, 0x0a], [0x0d, 0x0d], [0x2028, 0x2029]];
const SIMPLE_ESCAPES = { n: 0x0a, r: 0x0d, t: 0x09, f: 0x0c, v: 0x0b, b: 0x08, '0': 0x00 };

function normalizeRanges(ranges) {
  if (!ranges.length) return [];
  const sorted = [...ranges].sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const merged = [[sorted[0][0], sorted[0][1]]];
  for (let i = 1; i < sorted.length; i++) {
    const last = merged[merged.length - 1];
    const [lo, hi] = sorted[i];
    if (lo <= last[1] + 1) {
      if (hi > last[1]) last[1] = hi;
    } else {
      merged.push([lo, hi]);
    }
  }
  return merged;
}

function negateRanges(ranges) {
  const norm = normalizeRanges(ranges);
  const out = [];
  let cursor = 0;
  for (const [lo, hi] of norm) {
    if (lo > cursor) out.push([cursor, lo - 1]);
    cursor = hi + 1;
  }
  if (cursor <= MAX_CHAR) out.push([cursor, MAX_CHAR]);
  return out;
}

function foldAsciiRanges(ranges) {
  const extra = [];
  for (const [lo, hi] of ranges) {
    const upLo = Math.max(lo, 0x41);
    const upHi = Math.min(hi, 0x5a);
    if (upLo <= upHi) extra.push([upLo + 0x20, upHi + 0x20]);
    const dnLo = Math.max(lo, 0x61);
    const dnHi = Math.min(hi, 0x7a);
    if (dnLo <= dnHi) extra.push([dnLo - 0x20, dnHi - 0x20]);
    if (lo === hi && lo > 0x7f) {
      const ch = String.fromCodePoint(lo);
      const lower = ch.toLowerCase();
      const upper = ch.toUpperCase();
      if (lower.length === 1) extra.push([lower.codePointAt(0), lower.codePointAt(0)]);
      if (upper.length === 1) extra.push([upper.codePointAt(0), upper.codePointAt(0)]);
    }
  }
  return extra.length ? normalizeRanges([...ranges, ...extra]) : ranges;
}

function rangesIntersect(a, b) {
  let i = 0;
  let j = 0;
  while (i < a.length && j < b.length) {
    if (a[i][1] < b[j][0]) i++;
    else if (b[j][1] < a[i][0]) j++;
    else return true;
  }
  return false;
}

function charSetForEscape(ch, ignoreCase) {
  let ranges;
  if (ch === 'd') ranges = DIGIT_RANGES;
  else if (ch === 'D') ranges = negateRanges(DIGIT_RANGES);
  else if (ch === 'w') ranges = WORD_RANGES;
  else if (ch === 'W') ranges = negateRanges(WORD_RANGES);
  else if (ch === 's') ranges = SPACE_RANGES;
  else if (ch === 'S') ranges = negateRanges(SPACE_RANGES);
  else if (ch === 'p' || ch === 'P') ranges = ALL_RANGES;
  else return null;
  return ignoreCase ? foldAsciiRanges(ranges) : ranges;
}

function readEscapeUnit(pattern, i, ignoreCase, inClass) {
  const next = pattern[i + 1];
  if (next === undefined) return { end: i + 1, ranges: null, literal: null, isBackref: false };
  if (next === 'p' || next === 'P') {
    const close = pattern[i + 2] === '{' ? pattern.indexOf('}', i + 3) : -1;
    return {
      end: close >= 0 ? close + 1 : i + 2,
      ranges: ALL_RANGES,
      literal: null,
      isBackref: false,
    };
  }
  if (next === 'x' && /^[0-9a-fA-F]{2}$/.test(pattern.slice(i + 2, i + 4))) {
    const cp = parseInt(pattern.slice(i + 2, i + 4), 16);
    const ranges = ignoreCase ? foldAsciiRanges([[cp, cp]]) : [[cp, cp]];
    return { end: i + 4, ranges, literal: String.fromCodePoint(cp), isBackref: false };
  }
  if (next === 'u') {
    if (pattern[i + 2] === '{') {
      const close = pattern.indexOf('}', i + 3);
      if (close > i + 3) {
        const cp = parseInt(pattern.slice(i + 3, close), 16);
        if (Number.isFinite(cp) && cp <= MAX_CHAR) {
          const ranges = ignoreCase ? foldAsciiRanges([[cp, cp]]) : [[cp, cp]];
          return { end: close + 1, ranges, literal: String.fromCodePoint(cp), isBackref: false };
        }
      }
    } else if (/^[0-9a-fA-F]{4}$/.test(pattern.slice(i + 2, i + 6))) {
      const cp = parseInt(pattern.slice(i + 2, i + 6), 16);
      const ranges = ignoreCase ? foldAsciiRanges([[cp, cp]]) : [[cp, cp]];
      return { end: i + 6, ranges, literal: String.fromCodePoint(cp), isBackref: false };
    }
  }
  if (!inClass && next >= '1' && next <= '9') {
    return { end: i + 2, ranges: null, literal: null, isBackref: true };
  }
  if (!inClass && next === 'k' && pattern[i + 2] === '<') {
    const close = pattern.indexOf('>', i + 3);
    return { end: close >= 0 ? close + 1 : i + 2, ranges: null, literal: null, isBackref: true };
  }
  if (!inClass && (next === 'b' || next === 'B')) {
    return { end: i + 2, ranges: [], literal: null, isAssertion: true, isBackref: false };
  }
  const classRanges = charSetForEscape(next, ignoreCase);
  if (classRanges) {
    return { end: i + 2, ranges: classRanges, literal: null, isBackref: false };
  }
  if (next === 'c' && pattern[i + 2]) {
    const cp = pattern.charCodeAt(i + 2) % 32;
    return { end: i + 3, ranges: [[cp, cp]], literal: String.fromCodePoint(cp), isBackref: false };
  }
  if (Object.hasOwn(SIMPLE_ESCAPES, next)) {
    const cp = SIMPLE_ESCAPES[next];
    return { end: i + 2, ranges: [[cp, cp]], literal: String.fromCodePoint(cp), isBackref: false };
  }
  const cp = next.codePointAt(0);
  const step = cp > 0xffff ? 2 : 1;
  const ranges = ignoreCase ? foldAsciiRanges([[cp, cp]]) : [[cp, cp]];
  return { end: i + 1 + step, ranges, literal: next, isBackref: false };
}

function parseCharClass(pattern, start, ignoreCase, vMode) {
  let i = start + 1;
  const negated = pattern[i] === '^';
  if (negated) i++;
  let ranges = [];
  let hasNestedOp = false;
  let depth = 1;
  let pendingCode = null;
  while (i < pattern.length && depth > 0) {
    const ch = pattern[i];
    if (ch === '\\') {
      const esc = readEscapeUnit(pattern, i, false, true);
      i = esc.end;
      if (esc.literal !== null && esc.literal.length === 1) {
        const cp = esc.literal.codePointAt(0);
        if (pendingCode !== null && pattern[i] === '-') {
          ranges.push([pendingCode, pendingCode]);
        }
        pendingCode = cp;
        if (pattern[i] !== '-') {
          ranges.push([cp, cp]);
          pendingCode = null;
        }
      } else if (esc.ranges) {
        if (pendingCode !== null) {
          ranges.push([pendingCode, pendingCode]);
          pendingCode = null;
        }
        ranges.push(...esc.ranges);
      }
      continue;
    }
    if (vMode && ch === '[') {
      hasNestedOp = true;
      depth++;
      i++;
      continue;
    }
    if (ch === ']') {
      depth--;
      i++;
      if (depth === 0) break;
      continue;
    }
    if (ch === '-' && pendingCode !== null && pattern[i + 1] !== ']' && pattern[i + 1] !== undefined) {
      if (vMode && pattern[i + 1] === '-') {
        hasNestedOp = true;
        i += 2;
        continue;
      }
      let endCp;
      if (pattern[i + 1] === '\\') {
        const esc = readEscapeUnit(pattern, i + 1, false, true);
        i = esc.end;
        endCp = esc.literal?.codePointAt(0) ?? pendingCode;
      } else {
        endCp = pattern.codePointAt(i + 1);
        i += endCp > 0xffff ? 3 : 2;
      }
      const lo = Math.min(pendingCode, endCp);
      const hi = Math.max(pendingCode, endCp);
      ranges.push([lo, hi]);
      pendingCode = null;
      continue;
    }
    if (vMode && ch === '&' && pattern[i + 1] === '&') {
      hasNestedOp = true;
      i += 2;
      continue;
    }
    if (pendingCode !== null) {
      ranges.push([pendingCode, pendingCode]);
      pendingCode = null;
    }
    const cp = pattern.codePointAt(i);
    i += cp > 0xffff ? 2 : 1;
    if (pattern[i] === '-' && pattern[i + 1] !== ']' && !(vMode && pattern[i + 1] === '-')) {
      pendingCode = cp;
    } else {
      ranges.push([cp, cp]);
    }
  }
  if (pendingCode !== null) ranges.push([pendingCode, pendingCode]);
  let resolved = hasNestedOp ? ALL_RANGES : normalizeRanges(ranges);
  if (negated && !hasNestedOp) resolved = negateRanges(resolved);
  if (ignoreCase) resolved = foldAsciiRanges(resolved);
  return { end: i, ranges: resolved };
}

function readQuantifier(pattern, i) {
  const ch = pattern[i];
  if (ch === '?') return { min: 0, max: 1, end: i + 1 + (pattern[i + 1] === '?' ? 1 : 0) };
  if (ch === '*') return { min: 0, max: Infinity, end: i + 1 + (pattern[i + 1] === '?' ? 1 : 0) };
  if (ch === '+') return { min: 1, max: Infinity, end: i + 1 + (pattern[i + 1] === '?' ? 1 : 0) };
  if (ch === '{') {
    const match = pattern.slice(i).match(/^\{(\d+)(,(\d*))?\}\??/);
    if (match) {
      const min = Number(match[1]);
      const max = match[2] ? (match[3] === '' ? Infinity : Number(match[3])) : min;
      return { min, max, end: i + match[0].length };
    }
  }
  return { min: 1, max: 1, end: i };
}

function parseRegexBranches(pattern, start, flags) {
  const ignoreCase = flags.includes('i');
  const dotAll = flags.includes('s');
  const vMode = flags.includes('v');
  const branches = [];
  let current = [];
  let i = start;

  while (i < pattern.length) {
    const ch = pattern[i];
    if (ch === ')' && start > 0) {
      branches.push(current);
      return { branches, end: i + 1 };
    }
    if (ch === '|') {
      branches.push(current);
      current = [];
      i++;
      continue;
    }
    let atom;
    if (ch === '\\') {
      const esc = readEscapeUnit(pattern, i, ignoreCase, false);
      if (esc.isBackref) {
        return { error: 'contains a backreference', end: esc.end };
      }
      i = esc.end;
      if (esc.isAssertion) {
        atom = { kind: 'assertion', ranges: [], literal: null, min: 1, max: 1 };
      } else {
        atom = {
          kind: 'char',
          ranges: esc.ranges ?? [],
          literal: esc.literal,
          min: 1,
          max: 1,
        };
      }
    } else if (ch === '^' || ch === '$') {
      i++;
      atom = { kind: 'assertion', ranges: [], literal: null, min: 1, max: 1 };
    } else if (ch === '.') {
      i++;
      atom = {
        kind: 'char',
        ranges: dotAll ? ALL_RANGES : negateRanges(LINE_TERMINATOR_RANGES),
        literal: null,
        min: 1,
        max: 1,
      };
    } else if (ch === '[') {
      const cls = parseCharClass(pattern, i, ignoreCase, vMode);
      i = cls.end;
      atom = { kind: 'char', ranges: cls.ranges, literal: null, min: 1, max: 1 };
    } else if (ch === '(') {
      let headerEnd = i + 1;
      let isAssertion = false;
      if (pattern[headerEnd] === '?') {
        if (pattern[headerEnd + 1] === ':') {
          headerEnd += 2;
        } else if (pattern[headerEnd + 1] === '=' || pattern[headerEnd + 1] === '!') {
          isAssertion = true;
          headerEnd += 2;
        } else if (pattern[headerEnd + 1] === '<') {
          if (pattern[headerEnd + 2] === '=' || pattern[headerEnd + 2] === '!') {
            isAssertion = true;
            headerEnd += 3;
          } else {
            const close = pattern.indexOf('>', headerEnd + 2);
            headerEnd = close >= 0 ? close + 1 : headerEnd + 2;
          }
        }
      }
      const rawStart = i;
      const inner = parseRegexBranches(pattern, headerEnd, flags);
      if (inner.error) return inner;
      i = inner.end;
      atom = {
        kind: isAssertion ? 'assertion' : 'group',
        branches: inner.branches,
        raw: pattern.slice(rawStart, i),
        min: 1,
        max: 1,
      };
    } else {
      const cp = pattern.codePointAt(i);
      const step = cp > 0xffff ? 2 : 1;
      const lit = pattern.slice(i, i + step);
      i += step;
      const ranges = ignoreCase ? foldAsciiRanges([[cp, cp]]) : [[cp, cp]];
      atom = { kind: 'char', ranges, literal: lit, min: 1, max: 1 };
    }
    const q = readQuantifier(pattern, i);
    atom.min = q.min;
    atom.max = q.max;
    i = q.end;
    current.push(atom);
  }
  branches.push(current);
  return { branches, end: i };
}

function isAtomNullable(atom) {
  if (atom.kind === 'assertion' || atom.min === 0) return true;
  if (atom.kind === 'group') return atom.branches.some(isBranchNullable);
  return false;
}

function isBranchNullable(branch) {
  return branch.every(isAtomNullable);
}

function firstCharRanges(atom) {
  if (atom.kind === 'assertion') return [];
  if (atom.kind === 'char') return atom.ranges;
  const out = [];
  for (const branch of atom.branches) {
    out.push(...branchFirstRanges(branch));
  }
  return normalizeRanges(out);
}

function branchFirstRanges(branch) {
  const out = [];
  for (const atom of branch) {
    if (atom.kind === 'assertion') continue;
    out.push(...firstCharRanges(atom));
    if (!isAtomNullable(atom)) break;
  }
  return normalizeRanges(out);
}

function literalTextOf(branch, ignoreCase) {
  let text = '';
  for (const atom of branch) {
    if (atom.kind !== 'char' || atom.literal === null || atom.min !== 1 || atom.max !== 1) {
      return null;
    }
    text += atom.literal;
  }
  return ignoreCase ? text.toLowerCase() : text;
}

function branchSignature(branch, ignoreCase) {
  if (!branch.length) return '';
  return branch
    .map(atom => {
      const q = atom.min === 1 && atom.max === 1 ? '' : `{${atom.min},${atom.max}}`;
      if (atom.kind === 'char') {
        const key = atom.literal !== null ? (ignoreCase ? atom.literal.toLowerCase() : atom.literal) : JSON.stringify(atom.ranges);
        return `c:${key}${q}`;
      }
      if (atom.kind === 'group') {
        return `g:(${atom.branches.map(b => branchSignature(b, ignoreCase)).join('|')})${q}`;
      }
      return `a${q}`;
    })
    .join(',');
}

function findNestedQuantifierReason(branches, outerMax) {
  for (const branch of branches) {
    for (const atom of branch) {
      if (atom.kind === 'assertion') continue;
      if (atom.max > 1) {
        const innerVariable = atom.min !== atom.max;
        const outerVariable = outerMax === Infinity || atom.outerVariable;
        if (innerVariable || outerVariable) {
          const boundedSafe =
            Number.isFinite(atom.max) &&
            Number.isFinite(outerMax) &&
            (atom.max - atom.min + 1) ** outerMax <= MAX_FINITE_BRANCHING;
          if (!boundedSafe) {
            return 'contains nested quantifiers inside a repeated group';
          }
        }
      }
      if (atom.kind === 'group') {
        const nested = findNestedQuantifierReason(atom.branches, outerMax);
        if (nested) return nested;
      }
    }
  }
  return null;
}

function checkAlternationOverlap(branches, ignoreCase) {
  if (branches.length < 2) return null;
  for (let i = 0; i < branches.length; i++) {
    const a = branches[i];
    const sigA = branchSignature(a, ignoreCase);
    const litA = literalTextOf(a, ignoreCase);
    const firstA = branchFirstRanges(a);
    for (let j = i + 1; j < branches.length; j++) {
      const b = branches[j];
      if (sigA === branchSignature(b, ignoreCase)) {
        return 'contains duplicate alternation branches inside a repeated group';
      }
      const litB = literalTextOf(b, ignoreCase);
      if (litA !== null && litB !== null && (litA.startsWith(litB) || litB.startsWith(litA))) {
        return 'contains overlapping alternation prefixes inside a repeated group';
      }
      const firstB = branchFirstRanges(b);
      if (firstA.length && firstB.length && rangesIntersect(firstA, firstB)) {
        return 'contains overlapping alternation branches inside a repeated group';
      }
    }
  }
  return null;
}

function checkBranchAtoms(branch, ignoreCase, insideRepeatedGroup) {
  // Track overlapping unbounded quantifiers separated only by nullable atoms.
  let unboundedRun = [];
  for (let i = 0; i < branch.length; i++) {
    const atom = branch[i];
    if (atom.kind === 'group') {
      const groupRepeated = atom.max > 1;
      if (groupRepeated) {
        const outerVariable = atom.min !== atom.max;
        if (atom.branches.some(isBranchNullable)) {
          return 'contains a repeated group with a nullable branch';
        }
        const altReason = checkAlternationOverlap(atom.branches, ignoreCase);
        if (altReason) return altReason;
        // Propagate whether the outer quantifier is variable when checking inner repeaters.
        for (const sub of atom.branches) {
          for (const innerAtom of sub) {
            if (innerAtom.kind !== 'assertion' && innerAtom.max > 1) {
              const innerVariable = innerAtom.min !== innerAtom.max;
              if (innerVariable || outerVariable) {
                const boundedSafe =
                  Number.isFinite(innerAtom.max) &&
                  Number.isFinite(atom.max) &&
                  (innerAtom.max - innerAtom.min + 1) ** atom.max <= MAX_FINITE_BRANCHING;
                if (!boundedSafe) {
                  return 'contains nested quantifiers inside a repeated group';
                }
              }
            } else if (innerAtom.kind === 'group') {
              const tagged = innerAtom.branches.map(b =>
                b.map(a => (a.kind === 'assertion' ? a : { ...a, outerVariable }))
              );
              const nested = findNestedQuantifierReason(tagged, atom.max);
              if (nested) return nested;
            }
          }
          // Reject optional atom overlapping the immediately following required atom.
          for (let k = 0; k < sub.length - 1; k++) {
            const cur = sub[k];
            const next = sub[k + 1];
            if (cur.kind !== 'assertion' && cur.min === 0 && cur.max === 1 && next.kind !== 'assertion' && next.min >= 1) {
              const curRanges = firstCharRanges(cur);
              const nextRanges = firstCharRanges(next);
              if (curRanges.length && nextRanges.length && rangesIntersect(curRanges, nextRanges)) {
                return 'contains an optional atom overlapping the next atom inside a repeated group';
              }
            }
          }
        }
      }
      for (const sub of atom.branches) {
        const subReason = checkBranchAtoms(sub, ignoreCase, insideRepeatedGroup || groupRepeated);
        if (subReason) return subReason;
      }
    }

    if (atom.kind === 'assertion') continue;
    if (atom.max === Infinity) {
      const ranges = firstCharRanges(atom);
      const overlapping = unboundedRun.filter(prev => rangesIntersect(prev, ranges));
      unboundedRun = [...overlapping, ranges];
      if (unboundedRun.length >= 3) {
        return 'contains three or more overlapping unbounded quantifiers';
      }
    } else if (!isAtomNullable(atom)) {
      unboundedRun = [];
    }
  }
  return null;
}

/**
 * Statically rejects regexes prone to exponential backtracking, backreferences, and
 * sequences of 3+ overlapping unbounded quantifiers. Does not execute the pattern.
 */
export function checkLinearSafeRegex(pattern, flags = '') {
  if (typeof pattern !== 'string') {
    return { safe: false, reason: 'pattern must be a string' };
  }
  const cleanFlags = String(flags ?? '').replace(/[gy]/g, '');
  try {
    new RegExp(pattern, cleanFlags);
  } catch (error) {
    return { safe: false, reason: `invalid regular expression: ${error.message}` };
  }
  const parsed = parseRegexBranches(pattern, 0, cleanFlags);
  if (parsed.error) return { safe: false, reason: parsed.error };
  const ignoreCase = cleanFlags.includes('i');
  for (const branch of parsed.branches) {
    const reason = checkBranchAtoms(branch, ignoreCase, false);
    if (reason) return { safe: false, reason };
  }
  return { safe: true, reason: null };
}

/** Convenience boolean wrapper around `checkLinearSafeRegex`. */
export function isLinearSafeRegex(pattern, flags = '') {
  return checkLinearSafeRegex(pattern, flags).safe;
}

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
