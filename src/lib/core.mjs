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

const REGEX_ATOM =
  /\\(?:u\{[^}]*\}|u[\da-fA-F]{4}|x[\da-fA-F]{2}|c[a-zA-Z]|[pPq]\{[^}]*\}|k<[^>]*>|[^])|[^]/uy;
const REGEX_GROUP = /\((?:\?(?:(<?[=!])|<[^>]*>|[ims-]*:))?/y;
const REGEX_QUANTIFIER = /(?:([*+?])|\{(\d+)(?:(,)(\d*))?\})\??/y;
const MAX_REGEX_ATOMS = 500;
const MAX_REGEX_STEPS = 1e9;
const UNBOUNDED_SPAN = 2000;

function matchAt(sticky, text, index) {
  sticky.lastIndex = index;
  return sticky.exec(text);
}

function classEnd(pattern, start, nested) {
  let depth = 0;
  for (let i = start; i < pattern.length; i++) {
    if (pattern[i] === '\\') i++;
    else if (pattern[i] === '[' && (depth === 0 || nested)) depth++;
    else if (pattern[i] === ']' && --depth === 0) return i + 1;
  }
  return pattern.length;
}

/**
 * Position automaton of a valid regex: one node per character atom, and in `next` how many ways
 * (capped at 2) the engine can go from one to another. `loop` is the outermost repeated group.
 */
function regexPositions(pattern, flags) {
  const nodes = [];
  let atoms = 0;
  let loops = 0;
  const connect = (from, to) => {
    for (const [p, m] of from) {
      for (const [q, n] of to) {
        nodes[p].next.set(q, Math.min(2, (nodes[p].next.get(q) ?? 0) + m * n));
      }
    }
  };
  const weigh = (entries, ways) => (ways ? entries.map(([p, n]) => [p, Math.min(2, n * ways)]) : []);
  const concat = (a, b) => {
    connect(a.last, b.first);
    return {
      empty: Math.min(2, a.empty * b.empty),
      first: [...a.first, ...weigh(b.first, a.empty)],
      last: [...weigh(a.last, b.empty), ...b.last],
    };
  };
  const nothing = { empty: 1, first: [], last: [] };

  function parseAtom(start) {
    if (++atoms > MAX_REGEX_ATOMS) throw new Error('it is too large to check');
    const ch = pattern[start];
    if (ch === '(') {
      const [header, assertion] = matchAt(REGEX_GROUP, pattern, start);
      const group = parseGroup(start + header.length);
      return assertion ? { ...nothing, end: group.end } : group;
    }
    const end =
      ch === '['
        ? classEnd(pattern, start, flags.includes('v'))
        : start + matchAt(REGEX_ATOM, pattern, start)[0].length;
    const source = pattern.slice(start, end);
    if (/^\\(?:[1-9]|k<)/.test(source)) throw new Error('it has a backreference');
    if (/^(?:[$^]|\\b)$/i.test(source)) return { ...nothing, end };
    const id = nodes.push({ source, next: new Map(), span: 1, loop: 0 }) - 1;
    return { empty: 0, first: [[id, 1]], last: [[id, 1]], end };
  }

  /** `x{m,n}` becomes m copies of x followed by an optional or repeated x. */
  function parseTerm(start) {
    let from = nodes.length;
    let atom = parseAtom(start);
    const quantifier = matchAt(REGEX_QUANTIFIER, pattern, atom.end);
    if (!quantifier) return atom;
    const [text, symbol, low, comma, high] = quantifier;
    const min = symbol ? Number(symbol === '+') : Number(low);
    const max = symbol ? (symbol === '?' ? 1 : Infinity) : comma ? Number(high || Infinity) : min;
    const end = atom.end + text.length;
    let result = nothing;
    for (let copy = 0; copy < min; copy++) {
      result = concat(result, atom);
      if (copy + 1 === min && max === min) return { ...result, end };
      from = nodes.length;
      atom = parseAtom(start);
    }
    if (max === 0) return { ...nothing, end };
    const last = new Set(atom.last.map(([p]) => p));
    for (const [p] of atom.first) {
      if (last.has(p)) nodes[p].span = Math.max(nodes[p].span, Math.min(max - min + 1, UNBOUNDED_SPAN));
    }
    if (max - min > 1) {
      connect(atom.last, atom.first);
      loops++;
      for (const node of nodes.slice(from)) node.loop = loops;
    }
    // An optional or repeated group never keeps an empty iteration, so there is one way to skip it.
    return { ...concat(result, { ...atom, empty: 1 }), end };
  }

  function parseGroup(start) {
    let i = start;
    let branch = nothing;
    let union = { empty: 0, first: [], last: [] };
    for (;;) {
      const ch = pattern[i];
      if (ch === undefined || ch === '|' || ch === ')') {
        union = {
          empty: Math.min(2, union.empty + branch.empty),
          first: [...union.first, ...branch.first],
          last: [...union.last, ...branch.last],
        };
        if (ch !== '|') return { ...union, end: i + 1 };
        branch = nothing;
        i++;
      } else {
        const term = parseTerm(i);
        branch = concat(branch, term);
        i = term.end;
      }
    }
  }

  parseGroup(0);
  return nodes;
}

/** Fills `node.chars` using the engine itself; returns one character per distinct set of nodes. */
function classifyChars(nodes, pattern, flags) {
  const codes = [...pattern.matchAll(/\\(?:x|u\{?)([\da-f]+)/gi)].map(m => parseInt(m[1], 16));
  for (const ch of [...pattern, ...pattern.split('')]) codes.push(ch.codePointAt(0));
  const sample = new Set([...'\u2028\u3042\u4e00\uac00']);
  for (let code = 0; code < 0x500; code++) sample.add(String.fromCodePoint(code));
  for (const code of codes) {
    for (const near of [code - 1, code, code + 1]) {
      if (near >= 0 && near <= 0x10ffff) sample.add(String.fromCodePoint(near));
    }
  }
  const sources = new Map(nodes.map(node => [node.source, new Set()]));
  const tests = [...sources.keys()].map(source => new RegExp(`^(?:${source})$`, flags));
  const kinds = new Map();
  for (const ch of sample) kinds.set(tests.map(re => Number(re.test(ch))).join(''), ch);
  for (const [kind, ch] of kinds) {
    [...sources.values()].forEach((chars, i) => kind[i] === '1' && chars.add(ch));
  }
  for (const node of nodes) node.chars = sources.get(node.source);
  return [...kinds.values()];
}

/** True when a repeated group can match the same text in two ways: exponential backtracking. */
function hasAmbiguousLoop(nodes) {
  const seen = new Set();
  const queue = [];
  const visit = (p, q) => {
    const key = p * nodes.length + q;
    if (seen.has(key) || nodes[p].chars.isDisjointFrom(nodes[q].chars)) return;
    seen.add(key);
    queue.push([p, q]);
  };
  const within = node => [...node.next].filter(([q]) => node.loop && nodes[q].loop === node.loop);
  for (const node of nodes) {
    for (const [p, ways] of within(node)) {
      if (ways > 1) return true;
      for (const [q] of within(node)) if (p < q) visit(p, q);
    }
  }
  for (const [p, q] of queue) {
    for (const [a] of within(nodes[p])) {
      for (const [b] of within(nodes[q])) {
        if (a === b && nodes[a].chars.size) return true;
        if (a !== b) visit(Math.min(a, b), Math.max(a, b));
      }
    }
  }
  return false;
}

/** Upper bound of the ways to split a run of one character among consecutive quantifiers. */
function maxSplits(nodes, chars) {
  let worst = 1;
  for (const ch of chars) {
    const splits = nodes.map(node => (node.chars.has(ch) ? node.span : 0));
    nodes.forEach((node, p) => {
      worst = Math.max(worst, splits[p]);
      if (!splits[p]) return;
      for (const q of node.next.keys()) {
        if (q > p && nodes[q].chars.has(ch)) splits[q] = Math.max(splits[q], splits[p] * nodes[q].span);
      }
    });
  }
  return worst;
}

/** Why a regex can stall on a crafted line, or null when no risk is found. Never runs the pattern. */
export function regexRisk(pattern, flags = '') {
  flags = flags.replace(/[gy]/g, '');
  try {
    new RegExp(pattern, flags);
    const nodes = regexPositions(pattern, flags);
    const chars = classifyChars(nodes, pattern, flags);
    if (hasAmbiguousLoop(nodes)) return 'a repeated group can match the same text in several ways';
    if (maxSplits(nodes, chars) > MAX_REGEX_STEPS) {
      return 'too many consecutive quantifiers can match the same text';
    }
    return null;
  } catch (error) {
    return error.message;
  }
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
