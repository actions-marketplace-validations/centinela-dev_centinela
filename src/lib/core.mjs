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

/** Finding severities, highest first. */
export const SEVERITIES = ['blocking', 'maintainer', 'suggestion'];

export function highestSeverity(items) {
  return SEVERITIES.find(severity => items.some(item => item.severity === severity));
}

/** Longest added line that project and suggestion patterns run on. */
export const MAX_PATTERN_LINE_LENGTH = 2000;
const LEGACY_ATOM = /\\(?:u[\da-fA-F]{4}|x[\da-fA-F]{2}|c[a-zA-Z]|[^])|[^]/y;
const UNICODE_ATOM =
  /\\(?:u\{[^}]*\}|u[\da-fA-F]{4}|x[\da-fA-F]{2}|c[a-zA-Z]|[pP]\{[^}]*\}|[^])|[^]/uy;
const REGEX_GROUP = /\((?:\?(?:(<?)([=!])|<[^>]*>|([a-z-]*):))?/y;
const REGEX_QUANTIFIER = /(?:([*+?])|\{(\d+)(?:(,)(\d*))?\})\??/y;
const MAX_REGEX_ATOMS = 500;
const MAX_REGEX_COPIES = 4;
const MAX_REGEX_SEARCH = 200_000;
const MAX_REGEX_STEPS = 1e8;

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
 * (capped) the engine can go from one to another. Node 0 is the search start. `loop` is the
 * outermost repeated group and `span` the most characters it can take. Throws on unmodeled syntax.
 */
function regexNodes(pattern, flags) {
  const unicode = /[uv]/.test(flags);
  if (unicode && /\\u[dD][89a-fA-F]/.test(pattern)) throw new Error('it has an escaped surrogate');
  if (flags.includes('v') && /\\[pPq]\{/.test(pattern)) throw new Error('it has a set of strings');
  const nodes = [];
  let atoms = 0;
  let loops = 0;
  const addNode = source =>
    nodes.push({ source, next: new Map(), loop: 0, span: 0, sealed: false }) - 1;
  const repeat = (from, span) => {
    loops++;
    for (const node of nodes.slice(from)) if (!node.sealed) Object.assign(node, { loop: loops, span });
  };
  const connect = (from, to, ways = 1) => {
    for (const [p, m] of from) {
      for (const [q, n] of to) {
        nodes[p].next.set(q, Math.min(MAX_REGEX_STEPS, (nodes[p].next.get(q) ?? 0) + m * n * ways));
      }
    }
  };
  const weigh = (entries, ways) => (ways ? entries.map(([p, n]) => [p, Math.min(MAX_REGEX_STEPS, n * ways)]) : []);
  const concat = (a, b) => {
    connect(a.last, b.first);
    return {
      empty: Math.min(MAX_REGEX_STEPS, a.empty * b.empty),
      first: [...a.first, ...weigh(b.first, a.empty)],
      last: [...weigh(a.last, b.empty), ...b.last],
      length: Math.min(MAX_PATTERN_LINE_LENGTH, a.length + b.length),
    };
  };
  const nothing = { empty: 1, first: [], last: [], length: 0 };

  function parseAtom(start) {
    if (++atoms > MAX_REGEX_ATOMS) throw new Error('it is too large to check');
    if (pattern[start] === '(') {
      const [header, behind, assertion, modifiers] = matchAt(REGEX_GROUP, pattern, start);
      if (modifiers) throw new Error('it has inline flags');
      const from = nodes.length;
      const group = parseGroup(start + header.length);
      if (!assertion) return group;
      // An assertion is a side path: entered from what precedes it, never continued.
      for (const node of nodes.slice(from)) {
        if (behind && node.loop) throw new Error('it has a quantifier in a lookbehind');
        node.sealed = true;
      }
      return { ...nothing, first: group.first, end: group.end };
    }
    const end =
      pattern[start] === '['
        ? classEnd(pattern, start, flags.includes('v'))
        : start + matchAt(unicode ? UNICODE_ATOM : LEGACY_ATOM, pattern, start)[0].length;
    const source = pattern.slice(start, end);
    if (/^\\[1-9k]/.test(source)) throw new Error('it has a backreference');
    if (source === '\\0' && /\d/.test(pattern[end])) throw new Error('it has an octal escape');
    if (/^(?:[$^]|\\[bB])$/.test(source)) return { ...nothing, end };
    const entry = [[addNode(source), 1]];
    return { empty: 0, first: entry, last: entry, length: 1, end };
  }

  /** `x{m,n}` becomes m copies of x and an optional or repeated x; a large m is just a repeat. */
  function parseTerm(start) {
    let from = nodes.length;
    let atom = parseAtom(start);
    const quantifier = matchAt(REGEX_QUANTIFIER, pattern, atom.end);
    if (!quantifier) return atom;
    const [text, symbol, low, comma, high] = quantifier;
    const min = symbol ? Number(symbol === '+') : Number(low);
    const max = symbol ? (symbol === '?' ? 1 : Infinity) : comma ? Number(high || Infinity) : min;
    const end = atom.end + text.length;
    if (max === 0) return { ...nothing, end };
    const folded = min > MAX_REGEX_COPIES;
    let result = nothing;
    for (let copy = 1; !folded && copy <= min; copy++) {
      result = concat(result, atom);
      if (copy === max) return { ...result, end };
      from = nodes.length;
      atom = parseAtom(start);
    }
    const count = folded ? max : max - min;
    const length = atom.length && Math.min(MAX_PATTERN_LINE_LENGTH, atom.length * count);
    if (count > 1) {
      // Required iterations may be empty, so a folded nullable x has more than one way around.
      connect(atom.last, atom.first, folded && atom.empty ? 2 : 1);
      repeat(from, length);
    }
    return { ...concat(result, { ...atom, length, empty: folded ? atom.empty : 1 }), end };
  }

  function parseGroup(start) {
    let i = start;
    let branch = nothing;
    let union = { empty: 0, first: [], last: [], length: 0, branches: 0 };
    for (;;) {
      const ch = pattern[i];
      if (ch === undefined || ch === '|' || ch === ')') {
        union = {
          empty: Math.min(MAX_REGEX_STEPS, union.empty + branch.empty),
          first: [...union.first, ...branch.first],
          last: [...union.last, ...branch.last],
          length: Math.max(union.length, branch.length),
          branches: union.branches + 1,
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

  const search = [[addNode('[^]'), 1]];
  const root = parseGroup(0);
  connect(search, root.first);
  if (pattern[0] !== '^' || root.branches > 1 || flags.includes('m')) {
    connect(search, search);
    Object.assign(nodes[0], { loop: -1, span: MAX_PATTERN_LINE_LENGTH });
  }
  return nodes;
}

/** Sets `node.chars` to a bitmask over sampled characters, one bit per distinct set of atoms. */
function classifyChars(nodes, pattern, flags) {
  const codes = [...pattern, ...pattern.split('')].map(ch => ch.codePointAt(0));
  for (const [, ...hex] of pattern.matchAll(/\\(?:u\{([\da-f]+)\}|u([\da-f]{4})|x([\da-f]{2}))/gi)) {
    codes.push(parseInt(hex.find(Boolean), 16));
  }
  const sample = new Set([...'\u2028\u3042\u4e00\uac00']);
  for (let code = 0; code < 0x500; code++) sample.add(String.fromCodePoint(code));
  for (const code of codes) {
    for (const near of [code - 1, code, code + 1]) {
      if (near < 0 || near > 0x10ffff) continue;
      const ch = String.fromCodePoint(near);
      for (const variant of [ch, ch.toLowerCase(), ch.toUpperCase()]) sample.add(variant);
    }
  }
  const sources = [...new Set(nodes.map(node => node.source))];
  const tests = sources.map(source => new RegExp(`^(?:${source})$`, flags.replace('m', '')));
  const kinds = [...new Set([...sample].map(ch => tests.map(re => Number(re.test(ch))).join('')))];
  const all = (1n << BigInt(kinds.length)) - 1n;
  for (const node of nodes) {
    const at = sources.indexOf(node.source);
    // The sample cannot tell property classes apart, so they overlap everything.
    node.chars = kinds.reduce((mask, kind, bit) => mask | (BigInt(kind[at]) << BigInt(bit)), 0n);
    if (flags.includes('u') && /\\[pP]\{/.test(node.source)) node.chars = all;
    if (!node.chars) throw new Error(`it cannot check ${node.source}`);
  }
  return kinds.length;
}

/** True when a repeated group can match the same text in two ways: exponential backtracking. */
function hasAmbiguousLoop(nodes, within, spend) {
  const seen = new Set();
  const queue = [];
  const visit = (p, q) => {
    const key = p < q ? p * nodes.length + q : q * nodes.length + p;
    if (seen.has(key) || !(nodes[p].chars & nodes[q].chars)) return;
    seen.add(key);
    queue.push([p, q]);
  };
  for (const inner of within) {
    for (const [p, ways] of inner) {
      if (ways > 1) return true;
      for (const [q] of inner) if (p < q) visit(p, q);
    }
  }
  for (const [p, q] of queue) {
    for (const [a] of within[p]) {
      for (const [b] of within[q]) {
        spend();
        if (a === b) return true;
        visit(a, b);
      }
    }
  }
  return false;
}

/** True when some text loops in p, loops in q and also leads from p to q: each use is a split. */
function sharesText(nodes, within, p, q, spend) {
  const seen = new Set();
  const queue = [[p, p, q]];
  for (const [x, y, z] of queue) {
    for (const [a] of within[x]) {
      for (const [c] of within[z]) {
        const chars = nodes[a].chars & nodes[c].chars;
        if (!chars) continue;
        for (const b of nodes[y].next.keys()) {
          spend();
          if (!(chars & nodes[b].chars)) continue;
          if (a === p && b === q && c === q) return true;
          const key = (a * nodes.length + b) * nodes.length + c;
          if (seen.has(key)) continue;
          seen.add(key);
          queue.push([a, b, c]);
        }
      }
    }
  }
  return false;
}

/** Estimated steps to fail on the worst line, counting every start offset. */
function worstSteps(nodes, kinds, within, spend) {
  const groups = Map.groupBy(nodes.keys(), p => nodes[p].loop || `node ${p}`);
  const groupOf = p => groups.get(nodes[p].loop || `node ${p}`);
  // Exits that accept the same character are all tried, so their costs add up.
  const exitCost = p => {
    const exits = [...nodes[p].next].filter(([q]) => groupOf(q) !== groupOf(p));
    const costs = exits.map(([q, ways]) => [nodes[q].chars, ways * costOf(groupOf(q))]);
    let most = 1;
    for (let bit = 0n; costs.length && bit < kinds; bit++) {
      const tried = costs.filter(([chars]) => (chars >> bit) & 1n);
      most = Math.max(most, tried.reduce((sum, [, cost]) => sum + cost, 0));
    }
    return most;
  };
  const loops = [...groups.values()].filter(([p]) => nodes[p].loop);
  const linksOf = group =>
    loops.filter(
      other =>
        other !== group &&
        nodes[group[0]].loop &&
        group.some(p => other.some(q => sharesText(nodes, within, p, q, spend)))
    );
  const memo = new Map();
  // Linked loops split one run of text: each can end anywhere, except that the longest is fixed.
  const costOf = (group, longest = nodes[group[0]].span) => {
    if (!memo.has(group)) {
      memo.set(group, { exit: Math.max(...group.map(exitCost)), links: linksOf(group), costs: {} });
    }
    const { exit, links, costs } = memo.get(group);
    costs[longest] ??= Math.max(
      exit,
      ...links.map(other => {
        const { span } = nodes[other[0]];
        return Math.min(longest, span) * costOf(other, Math.max(longest, span));
      })
    );
    return costs[longest];
  };
  return MAX_PATTERN_LINE_LENGTH * costOf(groupOf(0));
}

/**
 * Why a regex can stall on a crafted line, or null when no risk is found. Never runs the pattern;
 * anything it cannot model is a risk.
 */
export function regexRisk(pattern, flags = '') {
  flags = flags.replace(/[dgy]/g, '');
  let budget = MAX_REGEX_SEARCH;
  const spend = () => {
    if (--budget < 0) throw new Error('it is too large to check');
  };
  try {
    new RegExp(pattern, flags);
    // Nothing can fail after a final `.*`, so it adds no backtracking.
    pattern = pattern.replace(/(?<!\\)\.\*\??$/, '');
    const nodes = regexNodes(pattern, flags);
    const kinds = classifyChars(nodes, pattern, flags);
    const within = nodes.map(node =>
      [...node.next].filter(([q]) => node.loop && nodes[q].loop === node.loop)
    );
    if (hasAmbiguousLoop(nodes, within, spend)) {
      return 'a repeated group can match the same text in several ways';
    }
    if (worstSteps(nodes, kinds, within, spend) > MAX_REGEX_STEPS) {
      return 'several quantifiers or branches can match the same text';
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

const neutralize = text =>
  text
    // GitHub decodes character references before it links mentions, so none may give `@` or a letter.
    .replace(/&(#\d+|#x[\da-f]+|commat|fjlig);/gi, (reference, name) => {
      const code = name[0] === '#' ? Number(name.slice(1).replace(/^x/i, '0x')) : 64;
      return code < 128 && /[\w@]/.test(String.fromCharCode(code)) ? `&amp;${name};` : reference;
    })
    .replace(/@(?=\w)/g, '@\u200b')
    // The whole run of `!`: removing only one would turn `!![` into a live image.
    .replace(/!+\[/g, '[')
    .replace(/</g, '&lt;');

/** Escapes model prose for a comment, code spans included, and keeps its line breaks. */
export const escapeProse = (text, max) => neutralize(String(text ?? '').slice(0, max)).trim();

const MAX_BACKTICK_RUN = 80; // GitHub never opens a code span with a longer run.

/** Wraps untrusted text in a one-line code span that nothing inside it can close. */
export function inlineCode(text, max = 200) {
  const clean = String(text ?? '')
    .replace(/[\x00-\x1f\x7f]/g, ' ')
    .slice(0, max)
    .trim();
  if (!clean) return '';
  const longest = Math.max(0, ...(clean.match(/`+/g) ?? []).map(run => run.length));
  if (longest >= MAX_BACKTICK_RUN) return `\`${clean.replace(/`/g, "'")}\``;
  const fence = '`'.repeat(longest + 1);
  const pad = clean.startsWith('`') || clean.endsWith('`') ? ' ' : '';
  return `${fence}${pad}${clean}${pad}${fence}`;
}

const blankAt = (text, from) => {
  const at = text.slice(from).search(/[ \t]/);
  return at < 0 ? text.length : from + at;
};

/** Where a link target that starts after `](` closes, title included, or -1 when it stays open. */
function linkTargetEnd(text, start) {
  const skipBlanks = from => {
    while (text[from] === ' ' || text[from] === '\t') from++;
    return from;
  };
  let i = skipBlanks(start);
  const blank = blankAt(text, i);
  for (let depth = 0; i < blank; i++) {
    if (text[i] === '\\' && i + 1 < blank) i++;
    else if (text[i] === '(') depth++;
    else if (text[i] === ')' && depth-- === 0) return i + 1;
  }
  i = skipBlanks(blank);
  const quote = { '"': '"', "'": "'", '(': ')' }[text[i]];
  const close = quote ? text.indexOf(quote, i + 1) : -1;
  if (close < 0 || text[close - 1] === '\\') return -1;
  const end = skipBlanks(close + 1);
  return text[end] === ')' ? end + 1 : -1;
}

// A definition such as `[x]: url` can make a later `][x]` a link, with any backtick in its label.
const REFERENCE_DEFINITION =
  /^((?:[ \t>]|[-+*][ \t]|\d{1,9}[.)][ \t])*)(?=\[(?:\\[\s\S]|[^\\\]])*\]:)/;

/**
 * Flattens model prose to one line and neutralizes mentions, images and HTML outside code spans.
 * Nothing stays open at the end, so the text is also safe next to other text on the same line.
 */
export function sanitizeProse(text, max) {
  const flat = String(text ?? '')
    .slice(0, max)
    .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g, ' ')
    .replace(/[ \t]*[\r\n][ \t\r\n]*/g, ' ');
  const tokens = /`+|\\[\\`]|\]\(|(?:https?|ftp):\/\/|www\./gi;
  let out = '';
  let from = 0;
  // GitHub reads a backtick in a bare URL or a link target as text, not code.
  let targetEnd = 0;
  for (let match; (match = tokens.exec(flat)); ) {
    const token = match[0];
    const end = tokens.lastIndex;
    if (token === '](') {
      const close = linkTargetEnd(flat, end);
      if (close < 0) {
        out += `${neutralize(flat.slice(from, match.index))}]\\(`;
        from = end;
      }
      targetEnd = Math.max(targetEnd, close);
    } else if (/^\w/.test(token)) targetEnd = Math.max(targetEnd, blankAt(flat, end));
    if (!token.startsWith('`')) continue;
    out += neutralize(flat.slice(from, match.index));
    from = end;
    if (match.index >= targetEnd && token.length <= MAX_BACKTICK_RUN) {
      for (const run of flat.slice(end).matchAll(/`+/g)) {
        if (run[0].length !== token.length) continue;
        from = end + run.index + token.length;
        break;
      }
    }
    // Without a pair it is escaped, so it cannot pair with a backtick in the text next to it.
    out += from > end ? flat.slice(match.index, from) : token.replace(/`/g, '\\`');
    tokens.lastIndex = from;
  }
  out = (out + neutralize(flat.slice(from))).trim().replace(REFERENCE_DEFINITION, '$1\\');
  return /\\*$/.exec(out)[0].length % 2 ? `${out}\\` : out;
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
