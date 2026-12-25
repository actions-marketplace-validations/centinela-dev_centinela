import {
  addedLines,
  highestSeverity,
  matcher,
  MAX_PATTERN_LINE_LENGTH,
  normalizeHeading,
  section,
  sections,
  words,
} from './core.mjs';
import { findSecret } from './secrets.mjs';
import { checkWorkflows } from './workflows.mjs';

export { SEVERITIES } from './core.mjs';

const CONVENTIONAL_TITLE =
  /^(feat|fix|refactor|docs|build|chore|ci|test|perf|style|revert)(\([\w./-]+\))?!?: \S/;
const MEDIA = /!\[[^\]]*\]\([^)]+\)|<img\s|<video\s|https:\/\/github\.com\/user-attachments\//i;
const ISSUE_LINK = /(?:^|\s)#\d+\b|github\.com\/[\w.-]+\/[\w.-]+\/issues\/\d+/;
const BINARY = /\.(node|exe|dll|so|dylib|wasm|bin|zip|tgz|gz|jar|dmg|msi|appimage)$/i;

const VOSEO = words(
  'tenés podés querés sabés hacés decís sos vos ingresá seleccioná elegí agregá guardá buscá escaneá verificá probá mirá andá confirmá intentá revisá tocá hacé poné tené configurá creá indicá'.split(
    ' '
  )
);
const TUTEO = words(
  'tienes puedes quieres deseas necesitas debes eres estás tu tus contigo elige haz'.split(' ')
);

const SUSPICIOUS = [
  { id: 'hidden-unicode', severity: 'blocking', pattern: /[‪-‮⁦-⁩​-‍⁠﻿]/ },
  { id: 'dynamic-code', severity: 'maintainer', pattern: /\beval\s*\(|\bnew\s+Function\s*\(/ },
  {
    id: 'process-spawn',
    severity: 'maintainer',
    pattern: /\bchild_process\b|\bexecSync\s*\(|\bspawnSync\s*\(/,
  },
  {
    id: 'pipe-to-shell',
    severity: 'maintainer',
    pattern: /\b(curl|wget)\b[^|\n]*\|\s*(ba|z)?sh\b/,
  },
  {
    id: 'obfuscation',
    severity: 'maintainer',
    pattern:
      /(\\x[0-9a-fA-F]{2}){8,}|String\.fromCharCode\((\s*\d+\s*,){6,}|[A-Za-z0-9+/]{200,}={0,2}/,
  },
];
const LIFECYCLE = /"(pre|post)?install"\s*:|"prepare"\s*:|"prepublish(Only)?"\s*:/;
const COPYRIGHT = /copyright\s*(\(c\)|©)|©\s*\d{4}/i;
// Elsewhere these keys are ordinary data, such as a JSON Schema property or an API payload.
const AUTHOR_KEY = /"(author|contributors|maintainers)"\s*:/i;
const AUTHOR_MANIFEST = matcher([
  '**/package.json',
  '**/manifest.json',
  '**/plugin.json',
  '**/marketplace.json',
]);
const OBFUSCATION_EXEMPT = matcher([
  '**/package-lock.json',
  '**/pnpm-lock.yaml',
  '**/yarn.lock',
  '**/bun.lock',
  '**/go.sum',
  '**/Cargo.lock',
  '**/*.svg',
  '**/*.snap',
  '**/__snapshots__/**',
]);

function finding(id, severity, params = {}, location = {}) {
  return { id, severity, params, ...location };
}

export function sizeOf(files, config) {
  const ignored = matcher(config.size.ignore);
  const counted = files.filter(file => !ignored(file.filename));
  const lines = counted.reduce((sum, file) => sum + file.additions + file.deletions, 0);
  const buckets = Object.entries(config.labels.size);
  const [label] = buckets.find(([, bucket]) => bucket.max === null || lines <= bucket.max);
  return { lines, label, files: counted.length };
}

export function checkSize(ctx) {
  const { lines, label } = sizeOf(ctx.files, ctx.config);
  const order = Object.keys(ctx.config.labels.size);
  if (order.indexOf(label) < order.indexOf(ctx.config.size.justifyFrom)) return [];
  const severity = label === order.at(-1) ? 'maintainer' : 'suggestion';
  return [finding('size', severity, { lines, label })];
}

export function checkDescription(ctx) {
  const results = [];
  const rules = ctx.config.pullRequest;
  // A pasted title can carry a line break; GitHub shows it but commit subjects break on it.
  const multiline = /[\r\n]/.test(ctx.title.trim());
  const title = ctx.title.replace(/\s+/g, ' ').trim();
  const titleLinesMode = rules.singleLineTitle ?? 'blocking';
  if (multiline && titleLinesMode !== 'off') {
    results.push(finding('title-lines', titleLinesMode, { title }));
  }
  if (rules.conventionalTitle && !CONVENTIONAL_TITLE.test(title))
    results.push(finding('title', 'blocking', { title }));
  const parsed = sections(ctx.body ?? '');
  const required = Array.isArray(rules.sections) ? rules.sections : [];
  const missing = required.filter(({ names }) => !section(parsed, names));
  if (missing.length) {
    results.push(
      finding('description', 'blocking', {
        missing: missing.map(s => s.id),
        labels: missing.map(s => s.label ?? { en: s.names[0] }),
      })
    );
  }
  return results;
}

export function checkEvidence(ctx) {
  const results = [];
  const isUi = matcher(ctx.config.paths.ui);
  const isSource = matcher(ctx.config.paths.source);
  const isTest = matcher(ctx.config.paths.tests);
  const body = ctx.body ?? '';
  const type = ctx.title.match(/^(\w+)/)?.[1];

  const uiFiles = ctx.files.filter(
    file => isUi(file.filename) && !isTest(file.filename) && file.status !== 'removed'
  );
  const screenshotsMode = ctx.config.pullRequest?.requireScreenshots ?? 'blocking';
  if (screenshotsMode !== 'off' && uiFiles.length && !MEDIA.test(body)) {
    results.push(finding('screenshots', screenshotsMode, { files: uiFiles.map(f => f.filename) }));
  }
  if (type === 'fix' && !ISSUE_LINK.test(body)) {
    const sectionsList = Array.isArray(ctx.config.pullRequest.sections)
      ? ctx.config.pullRequest.sections
      : [];
    const howTo = sectionsList.find(s => s.id === 'howToTest');
    const steps = (howTo ? section(sections(body), howTo.names) : body) ?? '';
    if (!/^\s*(\d+\.|-)\s+\S/m.test(steps)) results.push(finding('reproduction', 'suggestion'));
  }
  const sourceAdded = ctx.files
    .filter(file => isSource(file.filename) && !isTest(file.filename))
    .reduce((sum, file) => sum + file.additions, 0);
  const testsTouched = ctx.files.some(file => isTest(file.filename));
  if (sourceAdded > 0 && !testsTouched) {
    const severity =
      (type === 'feat' || type === 'fix') && sourceAdded > 20 ? 'blocking' : 'suggestion';
    results.push(finding('tests', severity, { lines: sourceAdded }));
  }
  return results;
}

export function checkLanguage(ctx) {
  const results = [];
  const register = ctx.config.language.spanishRegister;
  const isSpanish = matcher(register?.paths ?? []);
  // Usted copy rejects voseo and tú; tú copy rejects only voseo.
  const forms = register?.register === 'tu' ? [VOSEO] : [VOSEO, TUTEO];
  for (const file of register ? ctx.files : []) {
    if (!isSpanish(file.filename)) continue;
    for (const { line, text } of addedLines(file.patch)) {
      const value = text.match(/:\s*"((?:[^"\\]|\\.)*)"/)?.[1];
      if (!value) continue;
      const found = forms.flatMap(form => value.match(form) ?? []);
      if (found.length) {
        results.push(
          finding(
            'dialect',
            'blocking',
            { words: found, register: register.register ?? 'usted' },
            { file: file.filename, line }
          )
        );
      }
    }
  }
  for (const gap of ctx.localeGaps ?? []) {
    results.push(finding('locale-parity', 'blocking', gap, { file: gap.file }));
  }
  const glossaryEntries = Object.values(ctx.glossary ?? {}).flat().filter(
    g => g && typeof g.avoid === 'string' && g.avoid.trim() && typeof g.prefer === 'string'
  );
  if (glossaryEntries.length) {
    const isTest = matcher(ctx.config.paths.tests);
    for (const entry of glossaryEntries) {
      const matchPath = entry.paths?.length ? matcher(entry.paths) : () => true;
      const avoidPattern = words([entry.avoid.trim()]);
      for (const file of ctx.files) {
        if (isTest(file.filename) || !matchPath(file.filename)) continue;
        for (const { line, text } of addedLines(file.patch)) {
          const value = text.match(/:\s*"((?:[^"\\]|\\.)*)"/)?.[1] ?? text;
          if (avoidPattern.test(value)) {
            results.push(
              finding(
                'glossary',
                'suggestion',
                { avoid: entry.avoid.trim(), prefer: entry.prefer.trim() },
                { file: file.filename, line }
              )
            );
          }
        }
      }
    }
  }
  for (const typo of (ctx.typos ?? []).slice(0, 15)) {
    results.push(
      finding(
        'typo',
        'suggestion',
        { typo: typo.typo, corrections: typo.corrections },
        { file: typo.file, line: typo.line }
      )
    );
  }
  return results;
}

export function checkSensitive(ctx) {
  const results = [];
  const isSensitive = matcher(ctx.config.paths.sensitive);
  // A rename out of a sensitive path is as risky as an edit inside it.
  const touched = ctx.files
    .filter(
      file =>
        isSensitive(file.filename) ||
        (file.previous_filename && isSensitive(file.previous_filename))
    )
    .map(file => file.filename);
  if (touched.length) results.push(finding('sensitive-paths', 'maintainer', { files: touched }));

  // Fail closed on unread files, except non-sensitive generated metadata (e.g. migration snapshots).
  const isGenerated = matcher(ctx.config.paths.generated ?? []);
  const unread = ctx.files
    .filter(
      file =>
        !file.patch &&
        file.status !== 'removed' &&
        !BINARY.test(file.filename) &&
        !(isGenerated(file.filename) && !isSensitive(file.filename))
    )
    .map(file => file.filename);
  const files = ctx.totals?.files > ctx.files.length ? [ctx.files.length, ctx.totals.files] : null;
  const commitCount = ctx.commits?.length ?? 0;
  const commits = ctx.totals?.commits > commitCount ? [commitCount, ctx.totals.commits] : null;
  if (files || commits || unread.length) {
    results.push(finding('incomplete-diff', 'maintainer', { files, commits, unread }));
  }

  for (const file of ctx.files) {
    if (!file.patch && file.status !== 'removed' && BINARY.test(file.filename)) {
      results.push(finding('binary', 'maintainer', {}, { file: file.filename }));
    }
    const lines = addedLines(file.patch);
    const isManifest = file.filename === 'package.json' || file.filename.endsWith('/package.json');
    const hasAuthorKeys = AUTHOR_MANIFEST(file.filename);
    for (const { line, text } of lines) {
      if (isManifest && LIFECYCLE.test(text)) {
        results.push(finding('lifecycle-script', 'maintainer', {}, { file: file.filename, line }));
      }
      if (COPYRIGHT.test(text) || (hasAuthorKeys && AUTHOR_KEY.test(text))) {
        results.push(finding('authorship', 'maintainer', {}, { file: file.filename, line }));
      }
      const secret = findSecret(text);
      if (secret) {
        results.push(finding('secret', 'blocking', secret, { file: file.filename, line }));
      }
      for (const rule of SUSPICIOUS) {
        if (rule.id === 'obfuscation' && OBFUSCATION_EXEMPT(file.filename)) continue;
        if (rule.pattern.test(text)) {
          results.push(finding(rule.id, rule.severity, {}, { file: file.filename, line }));
        }
      }
    }
  }
  return results;
}

export function checkIdentity(ctx) {
  const mode = ctx.config.pullRequest?.verifyMaintainerSignatures ?? 'maintainer';
  if (mode === 'off') return [];
  const maintainers = new Set(ctx.config.maintainers.map(login => login.toLowerCase()));
  if (maintainers.has(ctx.author.toLowerCase())) return [];
  const results = [];
  for (const commit of ctx.commits ?? []) {
    const author = commit.authorLogin?.toLowerCase();
    const committer = commit.committerLogin?.toLowerCase();
    // A valid signature proves only who committed, so a maintainer identity counts only
    // when that maintainer signed the commit.
    const signedBy = commit.verified && committer ? committer : null;
    const trailers = [...commit.message.matchAll(/^co-authored-by:(.*)$/gim)].map(m =>
      m[1].toLowerCase()
    );
    const spoofedAuthor = author && maintainers.has(author) && signedBy !== author;
    const spoofedTrailer =
      !maintainers.has(signedBy) &&
      trailers.some(trailer => [...maintainers].some(m => trailer.includes(m)));
    if (spoofedAuthor || spoofedTrailer)
      results.push(finding('impersonation', mode, { sha: commit.sha.slice(0, 7) }));
  }
  return results;
}

export function checkDependencies(ctx) {
  const results = [];
  const blocked = ctx.config.deps.blockedLicenses;
  for (const dep of ctx.dependencies ?? []) {
    const license = dep.license ?? '';
    if (blocked.some(prefix => license.toUpperCase().startsWith(prefix))) {
      results.push(finding('dep-license', 'blocking', dep));
    } else if (dep.ageDays !== null && dep.ageDays < ctx.config.deps.minAgeDays) {
      results.push(
        finding('dep-age', 'blocking', { ...dep, minAgeDays: ctx.config.deps.minAgeDays })
      );
    } else {
      results.push(finding('dependency', 'maintainer', dep));
    }
  }
  return results;
}

/** Compile the project's own rules from the config into the shape pack rules use. */
export function customRules(config) {
  return (config.rules.custom ?? []).map(rule => ({
    ...rule,
    _custom: true,
    pattern: rule.pattern
      ? new RegExp(rule.pattern, (rule.flags ?? '').replace(/[gy]/g, ''))
      : null,
    unless: rule.unless ? new RegExp(rule.unless) : null,
  }));
}

/** Stack and project rules: a pattern fires per added line, a path-only rule once per file. */
export function checkPatterns(ctx) {
  const results = [];
  const isTest = matcher(ctx.config.paths.tests);
  const rules = [...(ctx.rules ?? []), ...customRules(ctx.config)];
  const skippedByFile = new Map();
  for (const rule of rules) {
    const inPaths = rule.paths ? matcher(rule.paths) : () => true;
    const excluded = matcher(rule.exclude ?? []);
    const params = rule.message ? { message: rule.message } : {};
    // Built-in blocking/maintainer rules run on every line so padding cannot bypass them.
    const enforceLineLimit = Boolean(rule._custom) || rule.severity === 'suggestion';
    for (const file of ctx.files) {
      const name = file.filename;
      if (file.status === 'removed' || !inPaths(name) || excluded(name)) continue;
      if (!rule.tests && isTest(name)) continue;
      if (!rule.pattern) {
        results.push(finding(rule.id, rule.severity, params, { file: name }));
        continue;
      }
      for (const { line, text } of addedLines(file.patch)) {
        if (enforceLineLimit && text.length > MAX_PATTERN_LINE_LENGTH) {
          const skipped = skippedByFile.get(name) ?? { lines: new Set(), custom: new Set(), rules: [] };
          skippedByFile.set(name, skipped);
          skipped.lines.add(line);
          if (!rule._custom) continue;
          skipped.custom.add(line);
          if (!skipped.rules.some(r => r.id === rule.id && r.severity === rule.severity)) {
            skipped.rules.push({ id: rule.id, severity: rule.severity });
          }
          continue;
        }
        if (rule.pattern.test(text) && !rule.unless?.test(text)) {
          results.push(finding(rule.id, rule.severity, params, { file: name, line }));
        }
      }
    }
  }
  for (const [file, { lines, custom, rules: skipped }] of skippedByFile) {
    // File names come from the pull request: a raw newline could start a workflow command.
    ctx.warn?.(
      `centinela: pattern checks skipped ${lines.size} line(s) over ${MAX_PATTERN_LINE_LENGTH} characters in ${JSON.stringify(file)}`
    );
    if (!skipped.length) continue;
    results.push(
      finding(
        'pattern-line-too-long',
        highestSeverity(skipped),
        { count: custom.size, maxLength: MAX_PATTERN_LINE_LENGTH, rules: skipped },
        { file }
      )
    );
  }
  return results;
}

export function checkPullRequest(ctx) {
  const owner = ctx.repo?.split('/')[0];
  return [
    ...checkDescription(ctx),
    ...checkSize(ctx),
    ...checkEvidence(ctx),
    ...checkLanguage(ctx),
    ...checkSensitive(ctx),
    ...checkPatterns(ctx),
    ...(ctx.config.rules.workflows === false ? [] : checkWorkflows({ ...ctx, owner })),
    ...checkIdentity(ctx),
    ...checkDependencies(ctx),
  ];
}

const BUG_TITLE = words([
  ...'bug bugs error errores crash crashes crashed crashea falla falló fallo problema broken fails failing freeze freezes frozen congela hangs exception excepción regression regresión roto rota wrong incorrecto'.split(
    ' '
  ),
  ...['no funciona', 'deja de funcionar', 'se cierra', 'se cuelga', 'se traba', 'se bloquea'],
  ...['no abre', 'no carga', 'no inicia', 'no arranca', 'no imprime', 'no guarda'],
  ...['pantalla en blanco', 'not working', "doesn't work", 'does not work', 'stopped working'],
  ...["won't open", "won't start", 'blank screen', 'stack trace'],
]);
const SECURITY = words(
  'vulnerability vulnerabilidad exploit cve xss injection inyección rce bypass'.split(' ')
);
const REPRO = ['steps to reproduce', 'pasos para reproducir', 'reproduction', 'reproducción'];
const EXPECTED = [
  ...['expected behavior', 'comportamiento esperado', 'expected', 'esperado'],
  ...['what did you expect', 'what you expected', 'qué esperaba', '¿qué esperaba'],
];
// GitHub's own bug form asks for the expected and the actual result in this one field.
const HAPPENED = [
  ...['what happened', 'what went wrong', 'qué pasó', '¿qué pasó', 'que paso'],
  ...['qué ocurrió', '¿qué ocurrió', 'qué sucedió', '¿qué sucedió'],
];
const ACTUAL = ['actual behavior', 'comportamiento actual', 'actual'];
const VERSION = ['version', 'versión', 'app version', 'versión de la app'];
const PLATFORM = ['operating system', 'sistema operativo', 'platform', 'plataforma', 'os'];

// What GitHub writes for a form field left empty; a dropdown writes "None".
const NO_ANSWER = /^(?:_no response_|none)$/i;
const BOLD_HEADING = /^\*\*([^*\n]{1,200})\*\*:?[ \t]*\r?$/gm;

/**
 * A bug report field: its answer, '' when left empty, or null when the report does not have it.
 * A form can extend the name ("Actual behavior and output"), so a phrase also matches as a prefix;
 * single words such as "actual" or "os" must match in full.
 */
function reportField(parsed, names) {
  const phrases = names.filter(name => name.includes(' '));
  let found = null;
  for (const [heading, content] of parsed) {
    const matches = heading.split(' / ').some(part => {
      const title = normalizeHeading(part);
      return names.includes(title) || phrases.some(phrase => title.startsWith(`${phrase} `));
    });
    if (!matches) continue;
    if (content && !NO_ANSWER.test(content)) return content;
    found = '';
  }
  return found;
}

const CODE_REF_LINE = /[\w./-]+\.(?:[cm]?[jt]sx?|swift|go|rs|py|sql|sh):\d+/;

/** Engineering bug reports cite source locations directly and do not need end-user OS/version forms. */
export function isCodeBugReport(title = '', body = '') {
  if (body.trim().length < 120) return false;
  const hasCodeRef = CODE_REF_LINE.test(body);
  const hasStructuredAnalysis = /^##\s+(where|impact|root cause|suggested direction|context)\b/im.test(
    body
  );
  const conventionalFix = /^fix(\([\w./-]+\))?:/i.test(title.trim());
  return hasCodeRef && (hasStructuredAnalysis || conventionalFix);
}

export function checkIssue(ctx) {
  const results = [];
  const product = ctx.config.issues.productName?.toLowerCase();
  const versionNames = product
    ? [...VERSION, `${product} version`, `versión de ${product}`]
    : VERSION;
  const body = ctx.body ?? '';
  const text = `${ctx.title}\n${body}`;
  if (text.match(SECURITY)) results.push(finding('security-report', 'suggestion'));

  const isBug =
    ctx.labels.includes(ctx.config.issues.bugLabel) ||
    ctx.title.match(BUG_TITLE) !== null ||
    /^fix(\([\w./-]+\))?:/i.test(ctx.title.trim());
  if (body.trim().length < 30) {
    results.push(finding('issue-empty', 'blocking'));
    return results;
  }
  if (!isBug || isCodeBugReport(ctx.title, body)) return results;

  const fields = [REPRO, EXPECTED, ACTUAL, HAPPENED, versionNames, PLATFORM];
  // Markdown templates often title a field in bold. Other bold lines stay part of their section.
  const parsed = sections(
    body.replace(BOLD_HEADING, (line, title) => {
      const known = new Map([[title.toLowerCase().trim(), '']]);
      return fields.some(names => reportField(known, names) !== null) ? `### ${title}` : line;
    })
  );
  const hasList = /^\s*\d+\.\s+\S/m.test(body);
  const happened = Boolean(reportField(parsed, HAPPENED));
  const missing = [
    ['steps', REPRO, hasList],
    // A field the report does have must be answered there.
    ['expected', EXPECTED, happened && reportField(parsed, EXPECTED) === null],
    ['actual', ACTUAL, happened && reportField(parsed, ACTUAL) === null],
    ['version', versionNames, /\bv?\d+\.\d+\.\d+\b/.test(body)],
    ['platform', PLATFORM, /\b(windows|macos|mac os|linux|ubuntu)\b/i.test(body)],
  ]
    .filter(([, names, fallback]) => !reportField(parsed, names) && !fallback)
    .map(([name]) => name);
  if (missing.length) results.push(finding('issue-incomplete', 'blocking', { missing }));
  if (!MEDIA.test(body)) results.push(finding('issue-media', 'suggestion'));
  return results;
}
