import { addedLines, matcher } from './core.mjs';

export const isWorkflow = matcher(['.github/workflows/*.yml', '.github/workflows/*.yaml']);
const isAction = matcher(['**/action.yml', '**/action.yaml']);

/** Files `checkWorkflows` reads in full: workflows, and actions, whose steps run in a caller's job. */
export const isWorkflowOrAction = file => isWorkflow(file) || isAction(file);

// Fields of github.event that cannot carry shell syntax; every other event field is untrusted.
const SAFE_FIELDS = new Set(
  'number id node_id sha action state merged draft created deleted forced size login url html_url created_at updated_at run_id run_number run_attempt workflow_id conclusion status'.split(
    ' '
  )
);
const SAFE_ROOTS = /^(repository|inputs|installation|organization|enterprise)\b/;
const EXPRESSION = /\$\{\{((?:(?!\}\}).)*)\}\}/g;
export const PR_HEAD_REF =
  /\b(ref|repository)\s*:\s*\$\{\{.*(pull_request\.head\.(sha|ref|repo)|github\.head_ref|merge_commit_sha|workflow_run\.head_(sha|branch|repository|commit))|refs\/pull\/|\bpull\/[^/\n]{1,80}\/(?:head|merge)\b|\bgh\s+pr\s+checkout\b/;
const PRIVILEGED = /\b(pull_request_target|workflow_run)\b/;
// A comment on a fork's pull request runs the base workflow with its secrets and write token.
const COMMENT_TRIGGER = /\bissue_comment\b/;
const COMMENT_HEAD_REF =
  /\brefs\/pull\/|\bpull\/[^/\n]{1,80}\/(?:head|merge)\b|\bgh\s+pr\s+checkout\b/;
// The comment event has no head ref, so such workflows usually look it up in an earlier step.
const COMPUTED_REF =
  /^\s*(?:-\s+)?(?:ref|repository)\s*:\s*['"]?\$\{\{[^}]*\b(?:steps|needs)\.[\w-]+\.outputs\b/;
const BLOCK_SCALAR = /^[|>](?:[1-9][+-]?|[+-][1-9]?)?\s*(#.*)?$/;

/** Bracket access such as github['event']["issue"] read as github.event.issue. */
const normalize = expression => expression.replace(/\[\s*['"]([\w-]+)['"]\s*\]/g, '.$1');

/** Whether any `${{ }}` expression on the line reads text an author controls. */
export function untrusted(text) {
  return [...text.matchAll(EXPRESSION)].some(match => {
    const expression = normalize(match[1]);
    if (/\bgithub\.head_ref\b/.test(expression)) return true;
    return [...expression.matchAll(/\bgithub\.event\b((?:\.[\w-]+|\.\*)*)/g)].some(([, path]) => {
      const parts = path.split('.').filter(Boolean);
      if (SAFE_ROOTS.test(parts.join('.'))) return false;
      return !parts.length || !SAFE_FIELDS.has(parts.at(-1));
    });
  });
}

const USES = /\buses:\s*['"]?([\w.-]+)\/[\w./-]+@([\w.-]+)/;
const indent = line => line.match(/^\s*/)[0].length;

/** Line numbers (1-based) inside `run:` scripts, where `${{ }}` lands in a shell. */
export function runLines(content) {
  const lines = content.split('\n');
  const inside = new Set();
  for (let i = 0; i < lines.length; i++) {
    const match = lines[i].match(/^(\s*)(-\s+)?run:\s*(.*)$/);
    if (!match) continue;
    const column = match[1].length + (match[2]?.length ?? 0);
    // Block scalars and multi-line plain or quoted scalars both continue on deeper lines.
    if (!BLOCK_SCALAR.test(match[3])) inside.add(i + 1);
    for (let j = i + 1; j < lines.length; j++) {
      if (lines[j].trim() && indent(lines[j]) <= column) break;
      inside.add(j + 1);
    }
  }
  return inside;
}

/** Jobs as `{ name, line, runsOn, timeout }`, read by indentation under `jobs:`. */
export function jobs(content) {
  const lines = content.split('\n');
  const start = lines.findIndex(line => /^jobs:\s*$/.test(line));
  if (start < 0) return [];
  const result = [];
  let current = null;
  let jobIndent = null;
  for (let i = start + 1; i < lines.length; i++) {
    const line = lines[i];
    if (!line.trim() || line.trim().startsWith('#')) continue;
    if (indent(line) === 0) break;
    jobIndent ??= indent(line);
    if (indent(line) === jobIndent) {
      current = {
        name: line.trim().replace(/:.*$/, ''),
        line: i + 1,
        runsOn: null,
        timeout: false,
      };
      current.child = null;
      result.push(current);
    } else if (current) {
      // Only the job's own keys count; a step-level timeout does not bound the job.
      current.child ??= indent(line);
      if (indent(line) !== current.child) continue;
      if (/^\s*runs-on:/.test(line)) current.runsOn = i + 1;
      if (/^\s*timeout-minutes:/.test(line)) current.timeout = true;
    }
  }
  return result;
}

function finding(id, severity, file, line, params = {}) {
  return { id, severity, params, file, line };
}

/** How a line brings pull request code into a job that may hold a write token, or null. */
function headCheckout(text, { action, privileged, commented }) {
  if ((privileged || action) && PR_HEAD_REF.test(text)) {
    // An action does not name its triggers, so a maintainer has to check who calls it.
    return action ? { severity: 'maintainer', via: 'action' } : { severity: 'blocking' };
  }
  if (!commented) return null;
  // `pull_request` fields are empty on a comment: only another trigger of the file can use them.
  const otherTrigger =
    /\bpull_request\.number\b/.test(text) && !/\bissue\.number\b/.test(text);
  if (COMMENT_HEAD_REF.test(text) && !otherTrigger) return { severity: 'blocking' };
  return COMPUTED_REF.test(text) ? { severity: 'maintainer', via: 'computed' } : null;
}

/** Risky workflow and action changes; `workflows` holds each changed file's content at the head. */
export function checkWorkflows({ files, workflows = [], owner }) {
  const results = [];
  for (const { file, content } of workflows) {
    const changed = files.find(f => f.filename === file);
    if (!changed) continue;
    if (!content) {
      results.push(finding('workflow-unread', 'maintainer', file, null));
      continue;
    }
    const added = addedLines(changed.patch);
    const addedSet = new Set(added.map(l => l.line));
    const scripts = runLines(content);
    const context = {
      action: !isWorkflow(file),
      privileged: PRIVILEGED.test(content),
      commented: COMMENT_TRIGGER.test(content),
    };
    // A newly privileged workflow runs its existing steps with a write token: review all of it.
    const scanned = added.some(l => PRIVILEGED.test(l.text) || COMMENT_TRIGGER.test(l.text))
      ? content.split('\n').map((text, i) => ({ line: i + 1, text }))
      : added;
    for (const { line, text } of scanned) {
      if (scripts.has(line) && untrusted(text)) {
        results.push(finding('workflow-injection', 'blocking', file, line));
      }
      const checkout = headCheckout(text, context);
      if (checkout) {
        const params = checkout.via ? { via: checkout.via } : {};
        results.push(
          finding('workflow-pr-target-checkout', checkout.severity, file, line, params)
        );
      }
    }
    for (const { line, text } of added) {
      if (/\bpermissions:\s*write-all\b/.test(text)) {
        results.push(finding('workflow-write-all', 'maintainer', file, line));
      }
      const uses = text.match(USES);
      if (
        uses &&
        !['actions', 'github', owner].includes(uses[1]) &&
        !/^[0-9a-f]{40}$/.test(uses[2])
      ) {
        results.push(finding('workflow-unpinned-action', 'suggestion', file, line));
      }
    }
    for (const job of jobs(content)) {
      const isNew = changed.status === 'added' || (job.runsOn && addedSet.has(job.runsOn));
      if (job.runsOn && !job.timeout && isNew) {
        results.push(finding('workflow-timeout', 'suggestion', file, job.line, { job: job.name }));
      }
    }
  }
  return results;
}
