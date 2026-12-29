#!/usr/bin/env node
/** Autonomous triage, agentic review, issue management and self-learning for GitHub repos. */
import { appendFileSync, mkdirSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkIssue, checkPullRequest, sizeOf } from './lib/checks.mjs';
import { merge, parseConfig, parseRemoteRef, resolveConfig } from './lib/config.mjs';
import {
  compareFindings,
  detectLanguage,
  isFirstTimer,
  parseMarker,
  readMarker,
  reviewKey,
  sha256,
} from './lib/core.mjs';
import { dependencyChanges, findAstGrepFindings, findTypos, localeGaps } from './lib/enrich.mjs';
import { createClient } from './lib/github.mjs';
import { collectHygiene } from './lib/hygiene.mjs';
import { applyStack, detectStack } from './lib/packs.mjs';
import { findContributing, loadTemplateSections } from './lib/template.mjs';
import { isWorkflowOrAction } from './lib/workflows.mjs';
import { renderComment, resolveUiLanguage } from './lib/render.mjs';
import { cloudReporter } from './lib/cloud.mjs';
import { buildRunEvent, summarizeUsage } from './lib/run-event.mjs';
import {
  MAINTAINER_ASSOCIATIONS,
  canRun,
  helpText,
  isVerifiedMaintainer,
  knownCommand,
  parseCommand,
  wantsAgain,
  wantsAll,
  wantsFull,
} from './lib/commands.mjs';
import {
  AI_MANUAL_MARKER,
  AI_MARKER,
  addAiCost,
  aiConfigured,
  applyReviewCostCap,
  askClaude,
  buildPrompt,
  checkAutoReviewQuota,
  countPromptTokens,
  createModel,
  estimateMaxReviewCostUsd,
  exploreContext,
  formatUsageTelemetry,
  inlineComment,
  loadFileContents,
  loadRelatedFiles,
  loadProjectRules,
  planInline,
  postedFingerprints,
  findingFingerprint,
  readAiBlobs,
  readAiCost,
  readAiFindings,
  readAiHead,
  readAiRunTimestamps,
  renderAiComment,
  reviewBody,
  reviewComment,
  selectIncrementalFiles,
  selectReviewTier,
  serializeBlobMap,
  serializeFindings,
  sumMonthlyCostUsd,
  validFindings,
  verifyFindings,
} from './lib/ai.mjs';
import {
  ISSUE_AI_MARKER,
  issueAiKey,
  loadLinkedIssues,
  readIssueAiKey,
  renderIssueAiComment,
  triageIssueWithAi,
} from './lib/issues.mjs';
import {
  answerThread,
  countBotReplies,
  filterThreadsForDelta,
  isAwaitingMaintainer,
  isCentinelaMention,
  isMaintainerFindingBody,
  partitionOpenThreads,
  renderThreadReply,
  renderThreadResolvedReply,
  threadRootComment,
  verifyOpenThreads,
} from './lib/conversation.mjs';
import {
  applySuppressions,
  distillRegressionsWithAi,
  distillSignalsWithAi,
  harvestSignals,
  learningStacksFor,
  loadMultiProjectLearnings,
  parseLearningsDoc,
  planLearningUpdates,
  renderLearnCommandReply,
  renderLearningPrBody,
  selectLearningsForFiles,
} from './lib/learnings.mjs';
import { lastActivity, lifecycleAction, lifecycleComment, reminderAt } from './lib/lifecycle.mjs';
import {
  AI_PROVIDERS,
  invalidProviderSetting,
  resolveModelForProvider,
  resolveProvider,
} from './lib/providers.mjs';
import { buildWalkthrough } from './lib/walkthrough.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));

/** The welcome for a first-time contributor, linking the configured or detected guide. */
export async function welcomeFor({ association, config, paths }) {
  if (!isFirstTimer(association)) return null;
  if (config.links.contributing) return { link: config.links.contributing };
  return { link: findContributing(await paths()) };
}
export const CONFIG_PATH = '.github/centinela.json';

/** Hands a published run to the caller's reporter; a failing reporter never fails the review. */
async function reportRun({ onRunComplete, log }, input) {
  if (!onRunComplete) return;
  try {
    await onRunComplete(buildRunEvent(input));
  } catch (error) {
    log(`run event not reported: ${error?.message ?? String(error)}`);
  }
}

/** The fields every run event shares: who authored the contribution and how the repo is configured. */
const runContext = ({
  item,
  config,
  version,
  engineVersion,
  repositoryIds,
  defaultBranch,
  maintainer = false,
}) => ({
  number: item.number,
  repository:
    item.base?.repo?.id && item.base?.repo?.owner?.id
      ? { id: item.base.repo.id, ownerId: item.base.repo.owner.id }
      : repositoryIds,
  defaultBranch,
  engine: { version: engineVersion, rules: version },
  author: {
    association: item.author_association,
    type: item.user?.type,
    login: item.user?.login,
    maintainer,
  },
  mode: config.mode,
  profile: config.ai?.profile,
});

/**
 * The project config, read from the base branch through the API so a pull request can never
 * change its own rules. Supports `"extends": "owner/repo/path.json[@ref]"` for fleet sharing.
 */
export async function loadConfig({ client, file, ref, warn = null }) {
  let rawText;
  if (file) {
    rawText = readFileSync(file, 'utf8');
  } else {
    const base = ref ?? (await client.repository()).default_branch;
    rawText = await client.fileAt(CONFIG_PATH, base);
  }
  if (!rawText) return resolveConfig({});
  let parsed;
  try {
    parsed = JSON.parse(rawText);
  } catch (error) {
    throw new Error(`centinela: invalid config: ${error.message}`);
  }
  if (parsed?.extends && client?.externalFileAt) {
    const remote = parseRemoteRef(parsed.extends);
    if (remote?.path) {
      const baseText = await client
        .externalFileAt(remote.repo, remote.path, remote.ref)
        .catch(() => null);
      if (baseText) {
        try {
          const baseObj = JSON.parse(baseText);
          parsed = merge(baseObj, parsed);
        } catch {
          // Ignore malformed remote base and fall back to local config.
        }
      }
    }
  }
  return parseConfig(JSON.stringify(parsed), { warn });
}

/** Changes whenever Centinela or the project config changes, so open items are reviewed once more. */
export function rulesVersion(config, dir = here) {
  const lib = path.join(dir, 'lib');
  const sources = [
    path.join(dir, 'centinela.mjs'),
    path.join(dir, 'defaults.json'),
    ...readdirSync(lib)
      .filter(file => file.endsWith('.mjs'))
      .sort()
      .map(file => path.join(lib, file)),
  ];
  return sha256(
    [...sources.map(file => readFileSync(file, 'utf8')), JSON.stringify(config)].join('\0')
  );
}

/** The released engine version, read from the package this entry point ships in. */
export function engineVersion(dir = here) {
  try {
    return JSON.parse(readFileSync(path.join(dir, '..', 'package.json'), 'utf8')).version ?? null;
  } catch {
    return null;
  }
}

/** Appends each run event as one JSON line to `CENTINELA_RUN_EVENTS_FILE`, or null when unset. */
export function runEventSink(env = {}, append = null) {
  const file =
    typeof env?.CENTINELA_RUN_EVENTS_FILE === 'string'
      ? env.CENTINELA_RUN_EVENTS_FILE.trim()
      : '';
  if (!file) return null;
  const write =
    append ??
    ((target, line) => {
      mkdirSync(path.dirname(target), { recursive: true });
      appendFileSync(target, line);
    });
  return event => write(file, `${JSON.stringify(event)}\n`);
}

/** One reporter over several: each gets the event even when another fails. Null when none is set. */
export function combineReporters(reporters) {
  const active = reporters.filter(Boolean);
  if (!active.length) return null;
  return async event => {
    const results = await Promise.allSettled(active.map(async report => report(event)));
    const failed = results.filter(r => r.status === 'rejected');
    if (failed.length) throw new Error(failed.map(r => r.reason?.message ?? r.reason).join('; '));
  };
}

export function parseTarget(argv, env) {
  const flag = name => {
    const index = argv.indexOf(name);
    return index >= 0 ? Number(argv[index + 1]) : null;
  };
  const strFlag = name => {
    const index = argv.indexOf(name);
    return index >= 0 ? argv[index + 1] : null;
  };
  const dryRun = argv.includes('--dry-run');
  const configFile = strFlag('--config');
  // --force replays closed, skipped or unchanged items; only allowed with --dry-run.
  const force = dryRun && argv.includes('--force');
  const manual = { dryRun, force, configFile, action: null, ref: null };
  if (argv.includes('--lifecycle')) return { kind: 'lifecycle', ...manual };
  if (argv.includes('--learn')) return { kind: 'learn', ...manual };
  // A manual AI review; with --dry-run it only reports the prompt size and calls nothing.
  if (flag('--pr') && argv.includes('--review')) {
    return {
      kind: 'pr',
      number: flag('--pr'),
      ...manual,
      command: {
        name: 'review',
        manual: true,
        again: argv.includes('--again'),
        full: argv.includes('--full'),
        tier: strFlag('--tier') || 'deep',
        language: 'en',
      },
    };
  }
  if (flag('--issue') && argv.includes('--triage')) {
    return {
      kind: 'issue',
      number: flag('--issue'),
      ...manual,
      command: { name: 'triage', manual: true, language: 'en' },
    };
  }
  if (flag('--pr')) return { kind: 'pr', number: flag('--pr'), ...manual };
  if (flag('--issue')) return { kind: 'issue', number: flag('--issue'), ...manual };
  if (!env.GITHUB_EVENT_PATH)
    throw new Error('centinela: pass --pr <n> or --issue <n>, or run inside GitHub Actions');
  const event = JSON.parse(readFileSync(env.GITHUB_EVENT_PATH, 'utf8'));
  if (['schedule', 'workflow_dispatch'].includes(env.GITHUB_EVENT_NAME)) {
    const inputs = event.inputs ?? {};
    const mode = String(inputs.mode ?? '').toLowerCase();
    const num = Number(inputs.number) || null;
    const dispatchDry = dryRun || inputs.dry_run === 'true' || inputs.dry_run === true;
    if (mode === 'learn') {
      return { kind: 'learn', dryRun: dispatchDry, force: dispatchDry, configFile, action: null, ref: null };
    }
    if (mode === 'review' && num) {
      return {
        kind: 'pr',
        number: num,
        dryRun: dispatchDry,
        force: dispatchDry,
        configFile,
        action: null,
        ref: env.GITHUB_SHA ?? null,
        command: { name: 'review', manual: true, again: true, tier: 'deep', language: 'en' },
      };
    }
    if (mode === 'triage' && num) {
      return {
        kind: 'issue',
        number: num,
        dryRun: dispatchDry,
        force: dispatchDry,
        configFile,
        action: null,
        ref: env.GITHUB_SHA ?? null,
        command: { name: 'triage', manual: true, language: 'en' },
      };
    }
    return { kind: 'lifecycle', dryRun: dispatchDry, force: false, configFile, action: null, ref: null };
  }
  if (env.GITHUB_EVENT_NAME === 'pull_request_review') {
    return {
      kind: 'pr',
      number: event.pull_request?.number,
      dryRun,
      force: false,
      configFile,
      ref: event.pull_request?.base?.sha ?? env.GITHUB_SHA ?? null,
      action: event.action ?? null,
      eventHeadSha: event.pull_request?.head?.sha ?? null,
      eventLabel: null,
    };
  }
  if (env.GITHUB_EVENT_NAME === 'pull_request_review_comment') {
    return {
      kind: 'pr',
      number: event.pull_request?.number,
      dryRun,
      force: false,
      configFile,
      ref: event.pull_request?.base?.sha ?? env.GITHUB_SHA ?? null,
      action: event.action ?? null,
      conversation: {
        isReviewComment: true,
        comment: event.comment,
        inReplyToId: event.comment?.in_reply_to_id ?? null,
        language: detectLanguage(event.comment?.body ?? ''),
      },
    };
  }
  if (env.GITHUB_EVENT_NAME === 'issue_comment') {
    const cmdName = parseCommand(event.comment?.body);
    return {
      kind: event.issue.pull_request ? 'pr' : 'issue',
      number: event.issue.number,
      dryRun,
      force: false,
      configFile,
      ref: env.GITHUB_SHA ?? null,
      action: event.action ?? null,
      command: cmdName
        ? {
            name: cmdName,
            commentId: event.comment?.id,
            login: event.comment?.user?.login,
            association: event.comment?.author_association,
            bot: event.comment?.user?.type === 'Bot',
            itemAuthor: event.issue.user?.login,
            again: wantsAgain(event.comment?.body),
            full: wantsFull(event.comment?.body),
            all: wantsAll(event.comment?.body),
            language: detectLanguage(event.comment?.body ?? ''),
          }
        : null,
      conversation: !cmdName
        ? {
            isReviewComment: false,
            comment: event.comment,
            inReplyToId: null,
            language: detectLanguage(event.comment?.body ?? ''),
          }
        : null,
    };
  }
  const number = event.pull_request?.number ?? event.issue?.number;
  if (!number)
    throw new Error(`centinela: event ${env.GITHUB_EVENT_NAME} has no pull request or issue`);
  return {
    kind: event.pull_request ? 'pr' : 'issue',
    number,
    dryRun,
    force: false,
    configFile,
    // Always read config from pr.base.sha on pull_request and pull_request_target, never PR merge/head SHA.
    ref: event.pull_request?.base?.sha ?? env.GITHUB_SHA ?? null,
    action: event.action ?? null,
    // The head the maintainer saw when they applied a label, immune to a later push.
    eventHeadSha: event.pull_request?.head?.sha ?? null,
    eventLabel: event.label?.name ?? null,
  };
}

/** Whether the run reads its config from the default branch, or null when nothing says so. */
export function configOnDefaultBranch({ ref, configFile }, env) {
  if (configFile) return null;
  if (!ref) return true;
  try {
    const event = JSON.parse(readFileSync(env.GITHUB_EVENT_PATH, 'utf8'));
    const base = event.pull_request?.base?.ref;
    const branch = base ? `refs/heads/${base}` : env.GITHUB_REF;
    const main = event.repository?.default_branch;
    return branch && main ? branch === `refs/heads/${main}` : null;
  } catch {
    return null;
  }
}

export function shouldSkip({
  author,
  association,
  labels = [],
  draft = false,
  config,
  isMaintainerOverride = null,
}) {
  if (draft) return 'draft';
  const lowerAuthor = String(author ?? '').toLowerCase();
  if ((config.skipAuthors ?? []).some(a => String(a).toLowerCase() === lowerAuthor)) {
    return 'automation author';
  }
  const maintainer =
    isMaintainerOverride !== null
      ? Boolean(isMaintainerOverride)
      : MAINTAINER_ASSOCIATIONS.has(association) ||
        (config.maintainers ?? []).some(m => String(m).toLowerCase() === lowerAuthor);
  const mode = config.mode ?? 'external';
  if (mode === 'all') return null;
  if (mode === 'team') {
    if (!maintainer && !labels.includes(config.optInLabel)) {
      return 'external contributor without opt-in label';
    }
    return null;
  }
  if (maintainer && !labels.includes(config.optInLabel)) return 'maintainer without opt-in label';
  return null;
}

const TEAM_RELAXED_IDS = new Set(['description', 'screenshots']);

/** Downgrades onboarding prose/screenshot blockers to suggestions for verified internal team members. */
export function applyTeamRelaxation(findings = [], { isTeamMember = false, config = {} } = {}) {
  if (!isTeamMember || config.pullRequest?.relaxForTeam === false) return findings;
  return findings.map(f =>
    f.severity === 'blocking' && TEAM_RELAXED_IDS.has(f.id) ? { ...f, severity: 'suggestion' } : f
  );
}

/**
 * The newest comment Centinela wrote. Its marker carries the approval, so only the identity
 * Centinela posts as counts; another bot quoting a marker must never forge one.
 */
export function ownComment(comments, botLogin = null) {
  return (
    comments.findLast(
      comment =>
        comment.user?.type === 'Bot' &&
        (!botLogin || comment.user.login === botLogin) &&
        readMarker(comment.body)
    ) ?? null
  );
}

/**
 * The head SHA a maintainer approval covers, or null. Applying the label approves the head
 * the event carried; later runs keep it only while the PR still points at that head. A new
 * head with the same tree is handled by carryApproval once its findings are known.
 */
export function approvalFor({
  labels,
  config,
  headSha,
  previous,
  action,
  eventHeadSha,
  eventLabel,
}) {
  if (!labels.includes(config.overrideLabel)) return null;
  if (action === 'labeled' && eventLabel === config.overrideLabel && eventHeadSha === headSha) {
    return headSha;
  }
  return previous === headSha ? headSha : null;
}

/**
 * Returns `headSha` when a non-bot maintainer has approved the current head commit via GitHub's
 * native Pull Request Approve review (and not subsequently requested changes on it).
 */
export function nativeReviewApprovalFor({ reviews = [], headSha, config }) {
  if (!headSha || !reviews.length) return null;
  const maintainers = new Set((config.maintainers ?? []).map(m => m.toLowerCase()));
  const latestByReviewer = new Map();
  for (const r of reviews) {
    if (r?.user?.type === 'Bot' || r?.commit_id !== headSha) continue;
    const login = r.user?.login?.toLowerCase();
    const isMaint =
      MAINTAINER_ASSOCIATIONS.has(r.author_association) || (login && maintainers.has(login));
    if (!isMaint) continue;
    if (r.state === 'APPROVED' || r.state === 'CHANGES_REQUESTED' || r.state === 'DISMISSED') {
      latestByReviewer.set(login, r.state);
    }
  }
  const states = [...latestByReviewer.values()];
  if (states.includes('CHANGES_REQUESTED')) return null;
  return states.includes('APPROVED') ? headSha : null;
}

/**
 * An approval moves to a new head only when the content is identical (same tree, so a squash
 * or reworded commit) and the review found nothing it had not found when it was approved.
 */
export function carryApproval({ previous, tree, findings }) {
  if (!previous?.approved || !previous.tree || !previous.seen || tree !== previous.tree)
    return false;
  return !findings.some(f => f.severity !== 'suggestion' && f.isNew);
}

export function outcome(findings, approved) {
  const blocking = findings.some(f => f.severity === 'blocking');
  const maintainer = findings.some(f => f.severity === 'maintainer');
  if (approved) return { state: 'success', blocking: false, maintainer: false };
  return { state: blocking || maintainer ? 'failure' : 'success', blocking, maintainer };
}

async function syncLabels(client, number, current, wanted, managed) {
  for (const name of managed) {
    if (current.includes(name) && !wanted.has(name)) await client.removeLabel(number, name);
  }
  const missing = [...wanted].filter(name => !current.includes(name));
  if (missing.length) await client.addLabels(number, missing);
}

const MONTHLY_COMMENTS_LIMIT = 3000;

/** Why the monthly USD cap pauses automatic review, or null. Spend it cannot verify also pauses. */
async function checkMonthlyAiBudget({ client, config, tier, provider, botLogin, now, log }) {
  const limitUsd = config.ai?.maxCostUsdPerMonth ?? null;
  if (limitUsd === null) return null;
  const unknown = why => {
    log(`monthly AI spend unknown (${why}); pausing auto AI review`);
    return { reason: 'monthly-budget-unknown', spentUsd: null, limitUsd };
  };
  // A model without a known price would never move the recorded spend.
  if (estimateMaxReviewCostUsd({ promptTokens: 0, config, provider, tier, now }) === null) {
    return unknown('model price not listed');
  }
  const date = new Date(now);
  const monthStart = new Date(Date.UTC(date.getUTCFullYear(), date.getUTCMonth(), 1));
  try {
    const comments = await client.repoIssueComments(monthStart.toISOString(), MONTHLY_COMMENTS_LIMIT);
    if (comments.length >= MONTHLY_COMMENTS_LIMIT) return unknown('too many comments to read');
    const spentUsd = sumMonthlyCostUsd({ comments, botLogin, now });
    if (spentUsd === null) return unknown('a review this month used a model with no listed price');
    return spentUsd >= limitUsd ? { reason: 'monthly-budget', spentUsd, limitUsd } : null;
  } catch (error) {
    return unknown(error.message);
  }
}

export async function triagePullRequest({
  client,
  config,
  number,
  dryRun,
  force,
  recheck = false,
  action = null,
  eventHeadSha = null,
  eventLabel = null,
  repo,
  version,
  botLogin = null,
  env = process.env,
  model = null,
  log,
  onRunComplete = null,
  repositoryIds = null,
  defaultBranch = null,
  engineVersion = null,
  clock = Date.now,
}) {
  const startedAt = clock();
  const pr = await client.pull(number);
  const labels = pr.labels.map(label => label.name);
  if (pr.state !== 'open' && !force) return log(`#${number} is ${pr.state}; nothing to do`);
  const isForkPr = Boolean(
    pr.base?.repo?.full_name &&
      (!pr.head?.repo?.full_name ||
        pr.head.repo.full_name.toLowerCase() !== pr.base.repo.full_name.toLowerCase())
  );
  if (env.GITHUB_EVENT_NAME === 'pull_request' && isForkPr && !dryRun && !force) {
    return log(`#${number} skipped: fork pull request on read-only pull_request trigger`);
  }
  const pausedLabel = config.labels?.paused?.name;
  if (pausedLabel && labels.includes(pausedLabel) && !force && !recheck) {
    return log(`#${number} paused by maintainer (${pausedLabel})`);
  }
  if (pr.draft && !force) return log(`#${number} skipped: draft`);
  const lowerAuthor = String(pr.user?.login ?? '').toLowerCase();
  const isAutomation = (config.skipAuthors ?? []).some(
    a => String(a).toLowerCase() === lowerAuthor
  );
  if (isAutomation && !force) {
    if (!dryRun) {
      await client
        .setStatus(pr.head.sha, 'success', 'Skipped: automation author')
        .catch(error => log(`could not set the skipped status: ${error.message}`));
    }
    return log(`#${number} skipped: automation author`);
  }
  const authorIsMaintainer = await isVerifiedMaintainer({
    client,
    login: pr.user.login,
    association: pr.author_association,
    config,
  });
  const skip = shouldSkip({
    author: pr.user.login,
    association: pr.author_association,
    labels,
    draft: pr.draft,
    config,
    isMaintainerOverride: authorIsMaintainer,
  });
  if (skip && !force) {
    // A required triage status must not leave skipped pull requests pending forever.
    if (skip !== 'draft' && !dryRun) {
      // Untrusted authors in team mode wait for a maintainer's opt-in instead of passing the gate.
      const awaitingOptIn = skip === 'external contributor without opt-in label';
      await client
        .setStatus(
          pr.head.sha,
          awaitingOptIn ? 'pending' : 'success',
          awaitingOptIn ? `Waiting for the ${config.optInLabel} label` : `Skipped: ${skip}`
        )
        .catch(error => log(`could not set the skipped status: ${error.message}`));
    }
    return log(`#${number} skipped: ${skip}`);
  }

  const comments = await client.comments(number);
  const existing = ownComment(comments, botLogin);
  const previousAi =
    comments.findLast(
      c =>
        c.user?.type === 'Bot' &&
        (!botLogin || c.user.login === botLogin) &&
        c.body?.startsWith(AI_MARKER)
    ) ?? null;
  const previous = parseMarker(existing?.body);
  const prReviews = client.reviews ? await client.reviews(number).catch(() => []) : [];
  let approvedSha =
    approvalFor({
      labels,
      config,
      headSha: pr.head.sha,
      previous: previous?.approved ?? null,
      action,
      eventHeadSha,
      eventLabel,
    }) ?? nativeReviewApprovalFor({ reviews: prReviews, headSha: pr.head.sha, config });
  const labeled = labels.includes(config.overrideLabel);
  // The approved tree is recorded, and compared when the head moved under an approval.
  const carry = labeled && !approvedSha && Boolean(previous?.approved && previous.tree);
  const tree = approvedSha || carry ? await client.commitTree(pr.head.sha) : null;
  const carrying = carry && tree === previous.tree;
  if (labeled && !approvedSha && !carrying && !dryRun) {
    await client.removeLabel(number, config.overrideLabel);
  }
  const key = reviewKey({
    rulesVersion: version,
    kind: 'pr',
    headSha: pr.head.sha,
    title: pr.title,
    body: pr.body,
    labels: [
      ...labels.filter(name => name === config.optInLabel),
      approvedSha ?? (carrying ? `tree:${tree}` : ''),
    ],
  });
  if (existing && readMarker(existing.body) === key && !force && !recheck)
    return log(`#${number} unchanged since the last review`);

  const [files, commits] = await Promise.all([
    client.pullFiles(number),
    client.pullCommits(number),
  ]);
  const mappedCommits = commits.map(c => ({
    sha: c.sha,
    authorLogin: c.author?.login ?? null,
    committerLogin: c.committer?.login ?? null,
    verified: c.commit.verification?.verified === true,
    message: c.commit.message,
  }));
  const fileAt = (file, ref) => client.fileAt(file, ref);
  const stack = await detectStack({
    client,
    ref: pr.base.sha,
    setting: config.stack,
    legacy: config.rules,
  });
  const { config: effective, rules } = applyStack(config, stack);
  if (config.pullRequest.sections === 'template') {
    effective.pullRequest = {
      ...config.pullRequest,
      sections: await loadTemplateSections({ client, ref: pr.base.sha, paths: stack.paths }),
    };
  }
  // Fetch a bounded number; the rest are reported unread so a maintainer reviews them.
  const workflows = [];
  for (const file of files.filter(f => isWorkflowOrAction(f.filename) && f.status !== 'removed')) {
    const content = workflows.length < 30 ? await fileAt(file.filename, pr.head.sha) : null;
    workflows.push({ file: file.filename, content });
  }
  const [gaps, dependencies, typos, astGrepFindings, hygiene, learned] = await Promise.all([
    localeGaps({ files, fileAt, headSha: pr.head.sha, parity: config.language.localeParity }),
    dependencyChanges({ files, fileAt, baseSha: pr.base.sha, headSha: pr.head.sha }),
    config.language.typos
      ? findTypos({
          files,
          exclude: config.language.typosExclude,
          ignoreWords: config.language.typosIgnoreWords ?? [],
          spanishEnabled: Boolean(config.language.spanishRegister),
          required: process.env.CENTINELA_REQUIRE_TYPOS === '1',
        })
      : [],
    effective.rules?.astGrep?.length
      ? findAstGrepFindings({
          files,
          fileAt,
          headSha: pr.head.sha,
          rules: effective.rules.astGrep,
          required: process.env.CENTINELA_REQUIRE_AST_GREP === '1',
          log,
        })
      : [],
    collectHygiene({
      client,
      pr,
      files,
      commits: mappedCommits,
      basePaths: stack.paths,
      config: effective,
    }),
    loadMultiProjectLearnings({
      client,
      ref: pr.base.ref ?? pr.base.sha,
      stacks: stack.packs,
      paths: stack.paths,
      config: effective,
    }),
  ]);
  if (typos === null) log('typos binary not found; spelling check skipped');
  if (astGrepFindings === null) log('no usable ast-grep binary found; structural rules skipped');

  const rawFindings = applyTeamRelaxation(
    [
      ...checkPullRequest({
        totals: { files: pr.changed_files, commits: pr.commits },
        title: pr.title,
        body: pr.body ?? '',
        author: pr.user.login,
        files,
        commits: mappedCommits,
        config: effective,
        rules,
        workflows,
        repo,
        localeGaps: gaps,
        glossary: learned.glossary,
        dependencies,
        typos: typos ?? [],
        warn: log,
      }),
      ...(astGrepFindings ?? []),
      ...hygiene.findings,
    ],
    { isTeamMember: authorIsMaintainer, config: effective }
  );
  const compared = compareFindings(
    applySuppressions(rawFindings, learned.suppressions),
    previous?.seen ?? null
  );
  const { findings } = compared;
  if (carrying) {
    if (carryApproval({ previous, tree, findings })) approvedSha = pr.head.sha;
    else if (!dryRun) await client.removeLabel(number, config.overrideLabel);
  }
  const welcome = await welcomeFor({
    association: pr.author_association,
    config,
    paths: async () => (stack.paths?.length ? stack.paths : client.tree(pr.base.sha)),
  });
  const approved = approvedSha !== null;
  const result = outcome(findings, approved);
  const language = resolveUiLanguage({ title: pr.title, body: pr.body ?? '', config: effective });

  // Verify Centinela's own open review threads against the new head and auto-resolve fixed ones.
  let threadProgress = null;
  let sharedAiModel = model;
  const triageCalls = [];
  if (client.reviewThreads) {
    const threads = await client.reviewThreads(number).catch(() => []);
    const { ownOpen, otherOpen } = partitionOpenThreads(threads, botLogin);
    let resolvedNow = [];
    let remainingOwn = ownOpen;
    const previousBlobs = readAiBlobs(previousAi?.body);
    let changedDeltaPaths = null;
    if (previousBlobs) {
      const currentPaths = new Set(files.map(f => f.filename));
      const deltaFiles = selectIncrementalFiles({ files, previousBlobs, config: effective }).targetFiles;
      const revertedPaths = Object.keys(previousBlobs).filter(p => !currentPaths.has(p));
      const renamedFrom = deltaFiles.map(f => f.previous_filename).filter(Boolean);
      changedDeltaPaths = [...deltaFiles.map(f => f.filename), ...revertedPaths, ...renamedFrom];
    }
    // A maintainer thread whose last reply is Centinela's "looks addressed" note waits on a human.
    const awaiting = new Set(ownOpen.filter(t => isAwaitingMaintainer(t, botLogin)).map(t => t.id));
    remainingOwn = ownOpen.map(t => (awaiting.has(t.id) ? { ...t, pendingMaintainer: true } : t));
    const candidateThreads = filterThreadsForDelta({
      threads: ownOpen.filter(t => !awaiting.has(t.id)),
      changedPaths: changedDeltaPaths,
      bodyChanged: action === 'edited',
    });
    if (candidateThreads.length && (sharedAiModel || aiConfigured(env, effective))) {
      sharedAiModel ??= await createModel(env, fetch, effective);
      const check = await verifyOpenThreads({
        model: sharedAiModel,
        pr,
        threads: candidateThreads,
        files,
        fileAt,
        language,
        config: effective,
      }).catch(error => {
        log(`thread verification failed: ${error.message}`);
        return { resolved: [], stillOpen: candidateThreads, usage: null };
      });
      if (check.error) log(`thread verification: ${check.error}`);
      if (check.calls?.length) triageCalls.push(...check.calls);
      if (check.usage?.input) {
        log(
          `#${number} thread verification usage: ${check.usage.input} input, ${check.usage.output} output tokens`
        );
      }
      const checkedIds = new Set(candidateThreads.map(t => t.id));
      remainingOwn = [...remainingOwn.filter(t => !checkedIds.has(t.id)), ...check.stillOpen];
      if (check.resolved.length && !dryRun) {
        const shortSha = pr.head.sha.slice(0, 7);
        for (const t of check.resolved) {
          const alreadyReplied = t.replies?.some(
            r =>
              r.body?.includes(`\`${shortSha}\``) &&
              /^(Addressed in|Resuelto en|Looks addressed in|Parece resuelto en) `/i.test(r.body)
          );
          // Maintainer-severity findings need a human to confirm; an LLM verdict only proposes it.
          const needsMaintainer = t.severity === 'maintainer';
          if (t.rootCommentId && client.replyToReviewComment && !alreadyReplied) {
            await client
              .replyToReviewComment(
                number,
                t.rootCommentId,
                renderThreadResolvedReply({
                  sha: pr.head.sha,
                  reason: t.reason,
                  language,
                  pendingMaintainer: needsMaintainer,
                })
              )
              .catch(() => null);
          }
          if (needsMaintainer) {
            remainingOwn = [...remainingOwn, { ...t, pendingMaintainer: true }];
          } else if (client.resolveReviewThread) {
            const ok = await client
              .resolveReviewThread(t.id)
              .catch(error => {
                log(`resolveReviewThread(${t.id}) failed: ${error.message}`);
                return false;
              });
            if (ok) resolvedNow.push(t);
            else remainingOwn = [...remainingOwn, t];
          }
        }
      } else {
        resolvedNow = check.resolved.filter(t => t.severity !== 'maintainer');
        remainingOwn = [
          ...remainingOwn,
          ...check.resolved
            .filter(t => t.severity === 'maintainer')
            .map(t => ({ ...t, pendingMaintainer: true })),
        ];
      }
    }
    if (resolvedNow.length || remainingOwn.length || otherOpen.length) {
      threadProgress = {
        sha: pr.head.sha.slice(0, 7),
        resolvedNow,
        ownOpen: remainingOwn,
        otherOpen,
      };
    }
  }

  const size = sizeOf(files, config);
  const tier = selectReviewTier({ files, sizeLabel: size.label, config: effective });
  const { incremental, targetFiles } = selectIncrementalFiles({
    files,
    previousBlobs: effective.ai?.incremental === false ? null : readAiBlobs(previousAi?.body),
    config: effective,
  });
  const alreadyReviewed =
    readAiHead(previousAi?.body) === pr.head.sha || (incremental && !targetFiles.length);
  const willConsiderAutoAi =
    tier !== 'off' && !alreadyReviewed && !result.blocking && (sharedAiModel || aiConfigured(env, effective));
  let quota = null;
  let aiBudgetNotice = null;
  if (willConsiderAutoAi) {
    const now = clock();
    quota = checkAutoReviewQuota({
      reviews: prReviews,
      runTimestamps: readAiRunTimestamps(previousAi?.body),
      botLogin,
      now,
      config: effective,
    });
    if (quota.allowed) {
      aiBudgetNotice = await checkMonthlyAiBudget({
        client,
        config: effective,
        tier,
        provider: sharedAiModel?.provider ?? resolveProvider(env, effective),
        botLogin,
        now,
        log: message => log(`#${number} ${message}`),
      });
      if (aiBudgetNotice) quota = { ...quota, allowed: false, reason: aiBudgetNotice.reason };
    }
  }

  const walkthrough = buildWalkthrough({ files, config: effective, language });
  const body = renderComment({
    kind: 'pr',
    repo,
    config,
    stack: stack.packs,
    author: pr.user.login,
    findings,
    language,
    key,
    rulesVersion: version,
    approved,
    approvedSha,
    tree: approved ? tree : null,
    seen: compared.seen,
    resolved: compared.resolved,
    threadProgress,
    welcome,
    walkthrough,
    aiBudgetNotice,
  });
  const description =
    result.state === 'success'
      ? approved
        ? 'Approved by a maintainer'
        : 'Automated checks passed'
      : `${findings.filter(f => f.severity !== 'suggestion').length} item(s) to resolve before review`;

  if (dryRun) {
    log(
      `size/${size.label} (${size.lines} lines) · status ${result.state}: ${description}\n\n${body}`
    );
    return { findings, result };
  }

  const { labels: names } = config;
  const sizeLabels = Object.keys(names.size).map(label => `size/${label}`);
  const hasCiFailure = findings.some(f => f.id === 'ci-failure');
  // Only maintainer-severity threads the author still has to fix keep waiting-on-author.
  const hasOpenMaintainerThreads = Boolean(
    threadProgress?.ownOpen?.some(t => t.severity === 'maintainer' && !t.pendingMaintainer)
  );
  const wanted = new Set([`size/${size.label}`]);
  if (result.blocking || (!approved && hasOpenMaintainerThreads)) {
    wanted.add(names.waitingOnAuthor.name);
  }
  if (result.maintainer) wanted.add(names.needsMaintainer.name);
  if (
    result.state === 'success' &&
    !hasCiFailure &&
    (approved || !hasOpenMaintainerThreads) &&
    names.readyForMaintainer
  ) {
    wanted.add(names.readyForMaintainer.name);
  }
  for (const label of wanted) {
    const definition = label.startsWith('size/')
      ? { name: label, color: names.size[label.slice(5)].color }
      : Object.values(names).find(entry => entry?.name === label);
    if (definition) await client.ensureLabel(definition);
  }
  // A push during the review gets its own run; never bind these results to a newer head.
  const current = await client.pull(number);
  if (current.head.sha !== pr.head.sha)
    return log(`#${number} moved to a new head; leaving it to the next run`);
  await client.upsertComment(number, existing, body);
  const managed = [
    ...sizeLabels,
    names.waitingOnAuthor.name,
    names.needsMaintainer.name,
    ...(names.readyForMaintainer ? [names.readyForMaintainer.name] : []),
  ];
  await syncLabels(client, number, labels, wanted, managed);
  await client.setStatus(pr.head.sha, result.state, description);
  log(`#${number} reviewed: ${result.state} (${findings.length} findings)`);
  await reportRun(
    { onRunComplete, log },
    {
      ...runContext({
        item: pr,
        config: effective,
        version,
        engineVersion,
        repositoryIds,
        defaultBranch,
        maintainer: authorIsMaintainer,
      }),
      phase: 'triage',
      kind: 'pr',
      headSha: pr.head.sha,
      language,
      state: result.state,
      approved,
      status: [
        wanted.has(names.waitingOnAuthor.name) && 'waiting-on-author',
        wanted.has(names.needsMaintainer.name) && 'needs-maintainer',
        names.readyForMaintainer && wanted.has(names.readyForMaintainer.name) && 'ready-for-maintainer',
      ],
      findings,
      resolved: compared.resolved,
      size,
      usage: triageCalls,
      startedAt,
      endedAt: Math.max(startedAt, clock()),
    }
  );

  // Cost-tiered automatic AI review for ready external PRs when credentials are configured.
  if (willConsiderAutoAi && quota) {
    if (!quota.allowed) {
      log(
        `#${number} auto AI review paused (${quota.reason}: ${quota.inLastHour}/hr, ${quota.total} total); comment /centinela review when ready`
      );
    } else {
      await runAiReview({
        options: {
          client,
          config: effective,
          number,
          dryRun,
          force,
          repo,
          version,
          botLogin,
          log,
          onRunComplete,
          repositoryIds,
          defaultBranch,
          engineVersion,
          authorIsMaintainer,
          clock,
        },
        tier,
        env,
        model: sharedAiModel,
        automatic: true,
      }).catch(error => log(`auto AI review (${tier}) failed: ${error.message}`));
    }
  }
  return { findings, result };
}

export async function triageIssue({
  client,
  config,
  number,
  dryRun,
  force,
  recheck = false,
  runAi = false,
  ref = null,
  repo,
  version,
  botLogin = null,
  env = process.env,
  model = null,
  log,
  onRunComplete = null,
  reportClean = true,
  labelEvent = null,
  repositoryIds = null,
  defaultBranch = null,
  engineVersion = null,
  clock = Date.now,
}) {
  const startedAt = clock();
  const issue = await client.issue(number);
  if (issue.pull_request) return log(`#${number} is a pull request; skipped`);
  if (issue.state !== 'open' && !force) return log(`#${number} is ${issue.state}; nothing to do`);
  const labels = issue.labels.map(label => (typeof label === 'string' ? label : label.name));
  const authorIsMaintainer = await isVerifiedMaintainer({
    client,
    login: issue.user.login,
    association: issue.author_association,
    config,
  });
  const issueContext = runContext({
    item: issue,
    config,
    version,
    engineVersion,
    repositoryIds,
    defaultBranch,
    maintainer: authorIsMaintainer,
  });
  const skipInput = {
    author: issue.user.login,
    association: issue.author_association,
    draft: false,
    config,
    isMaintainerOverride: authorIsMaintainer,
  };
  const skip = shouldSkip({ ...skipInput, labels });
  if (skip && !force && !runAi) return log(`#${number} skipped: ${skip}`);

  const comments = await client.comments(number);
  const key = reviewKey({
    rulesVersion: version,
    kind: 'issue',
    title: issue.title,
    body: issue.body,
    labels: labels.filter(name => name === config.issues.bugLabel),
  });
  const existing = ownComment(comments, botLogin);
  const unchanged = existing && readMarker(existing.body) === key && !force && !recheck;

  let findings = [];
  if (!unchanged) {
    const compared = compareFindings(
      checkIssue({ title: issue.title, body: issue.body ?? '', labels, config }),
      parseMarker(existing?.body)?.seen ?? null
    );
    findings = compared.findings;
    const welcome = await welcomeFor({
      association: issue.author_association,
      config,
      paths: async () =>
        client.tree(ref ?? (await client.repository()).default_branch).catch(() => []),
    });
    const language = resolveUiLanguage({ title: issue.title, body: issue.body ?? '', config });
    const body = renderComment({
      kind: 'issue',
      repo,
      config,
      author: issue.user.login,
      findings,
      language,
      key,
      rulesVersion: version,
      approved: false,
      seen: compared.seen,
      resolved: compared.resolved,
      welcome,
    });
    if (dryRun) {
      log(body);
    } else {
      const needsInfo = config.labels.needsInfo;
      const wanted = new Set(findings.some(f => f.severity === 'blocking') ? [needsInfo.name] : []);
      const labelsChanged = (wanted.size > 0) !== labels.includes(needsInfo.name);
      if (wanted.size) await client.ensureLabel(needsInfo);
      if (findings.length || existing) await client.upsertComment(number, existing, body);
      await syncLabels(client, number, labels, wanted, [needsInfo.name]);
      log(`#${number} reviewed (${findings.length} findings)`);
      const needsOptIn = Boolean(
        shouldSkip({ ...skipInput, labels: labels.filter(name => name !== config.optInLabel) })
      );
      const reportsClean =
        reportClean && (!labelEvent || reportsCleanIssue(labelEvent, config, needsOptIn));
      if (reportsClean || findings.length || existing || labelsChanged) {
        await reportRun(
          { onRunComplete, log },
          {
            ...issueContext,
            phase: 'triage',
            kind: 'issue',
            language,
            state: wanted.size ? 'failure' : 'success',
            status: wanted.size ? ['needs-info'] : [],
            findings,
            resolved: compared.resolved,
            startedAt,
            endedAt: Math.max(startedAt, clock()),
          }
        );
      }
    }
  } else {
    log(`#${number} unchanged since the last review`);
  }

  // Semantic AI issue triage: auto-labeling, duplicate/already-fixed detection and direction.
  const shouldRunAi =
    (runAi || config.issues?.aiTriage !== false) && (model || aiConfigured(env, config));
  if (shouldRunAi) {
    const aiStartedAt = clock();
    const existingAi =
      comments.findLast(
        c =>
          c.user?.type === 'Bot' &&
          (!botLogin || c.user.login === botLogin) &&
          c.body?.startsWith(ISSUE_AI_MARKER)
      ) ?? null;
    if (existingAi && readIssueAiKey(existingAi.body) === issueAiKey(issue) && !runAi && !force) {
      return { findings };
    }
    const baseRef = ref ?? (await client.repository().catch(() => ({ default_branch: 'main' }))).default_branch;
    const [rules, stack] = await Promise.all([
      loadProjectRules({ client, ref: baseRef, paths: config.ai.rules }),
      detectStack({ client, ref: baseRef, setting: config.stack, legacy: config.rules }).catch(
        () => ({ packs: [], paths: [] })
      ),
    ]);
    const learned = await loadMultiProjectLearnings({
      client,
      ref: baseRef,
      stacks: stack.packs,
      paths: stack.paths,
      config,
    });
    const language = resolveUiLanguage({ title: issue.title, body: issue.body ?? '', config });
    const aiModel = model ?? (await createModel(env, fetch, config));
    const outcome = await triageIssueWithAi({
      model: aiModel,
      client,
      issue,
      rules,
      learnings: learned.learnings,
      tracked: stack.paths,
      ref: baseRef,
      language,
      config,
    });
    if (outcome.usage) {
      log(`#${number} AI triage usage: ${outcome.usage.input} input, ${outcome.usage.output} output tokens`);
    }
    const reportAiTriage = (result, status = []) =>
      reportRun(
        { onRunComplete, log },
        {
          ...issueContext,
          phase: 'ai-triage',
          kind: 'issue',
          language,
          outcome: result,
          status,
          usage: [{ model: outcome.model, usage: outcome.usage, provider: aiModel?.provider }],
          startedAt: aiStartedAt,
          endedAt: Math.max(aiStartedAt, clock()),
        }
      );
    if (outcome.error) {
      log(`#${number} AI triage failed: ${outcome.error}${outcome.stopReason ? ` (${outcome.stopReason})` : ''}${outcome.preview ? ` · ${outcome.preview}` : ''}`);
      // A failed call publishes nothing but was still paid for.
      if (!dryRun) await reportAiTriage(outcome.error);
    }
    if (outcome.result) {
      // Never auto-close on model output alone: confirm through the API that the PR is actually merged.
      let shouldClose = false;
      if (
        outcome.result.fixedByPr &&
        outcome.result.closeIfFixed &&
        config.issues?.autoCloseFixed !== false &&
        client.pull
      ) {
        const fixingPr = await client.pull(outcome.result.fixedByPr).catch(() => null);
        shouldClose = Boolean(fixingPr?.merged || fixingPr?.merged_at);
      }
      const commentBody = renderIssueAiComment({
        issue,
        result: outcome.result,
        closed: shouldClose,
        language,
        formality: config.language?.formality,
      });
      if (dryRun) {
        log(commentBody);
        if (shouldClose) log(`#${number} would close as completed (fixed by #${outcome.result.fixedByPr})`);
      } else {
        await client.upsertComment(number, existingAi, commentBody);
        if (config.issues?.autoLabel !== false && outcome.result.labels?.length) {
          const toAdd = outcome.result.labels.filter(l => !labels.includes(l));
          for (const name of toAdd) {
            await client.ensureLabel({ name, color: name.startsWith('area:') ? '5319e7' : 'ededed' });
          }
          if (toAdd.length) await client.addLabels(number, toAdd);
        }
        if (shouldClose && client.close) {
          await client.close(number, false, 'completed');
          log(`#${number} closed as completed (fixed by merged PR #${outcome.result.fixedByPr})`);
        }
        const aiStatus =
          config.issues?.autoLabel !== false && outcome.result.labels?.includes('needs-info')
            ? ['needs-info']
            : [];
        await reportAiTriage('ok', aiStatus);
      }
      return { findings, ai: outcome.result, closed: shouldClose };
    }
    if (runAi) return null;
  }
  return { findings };
}

/**
 * A `/centinela` command from a comment. Only the author and maintainers are answered; a
 * recheck reviews the item again even when nothing it reads has changed.
 */
export async function runCommand({ command, options, kind, env = process.env }) {
  const { client, config, dryRun, log } = options;
  if (command.manual && command.name === 'review') {
    return runAiReview({
      options,
      again: command.again,
      full: command.full === true,
      tier: command.tier ?? 'deep',
      env,
    });
  }
  if (command.manual && command.name === 'triage') {
    return triageIssue({ ...options, runAi: true, env });
  }
  if (!command.name || command.bot) return log('no Centinela command in this comment');
  const allowed =
    canRun({ ...command, config }) &&
    (command.name === 'recheck' ||
      command.name === 'help' ||
      (await isVerifiedMaintainer({
        client,
        login: command.login,
        association: command.association,
        config,
      })));
  if (!allowed) return log(`${command.login} may not run Centinela commands here`);
  const react = content =>
    dryRun ? log(`react ${content}`) : client.react(command.commentId, content);
  if (!knownCommand(command.name) || command.name === 'help') {
    await react(knownCommand(command.name) ? 'eyes' : 'confused');
    return dryRun
      ? log(helpText(command.language, config.language?.formality))
      : client.comment(options.number, helpText(command.language, config.language?.formality));
  }
  await react('eyes');
  if (command.name === 'review') {
    if (kind !== 'pr') return react('confused');
    const reviewed = await runAiReview({
      options,
      again: command.again,
      full: command.full === true,
      tier: 'deep',
      env,
    }).catch(error => {
      log(`AI review failed: ${error.message}`);
      return null;
    });
    return react(reviewed ? '+1' : 'confused');
  }
  if (command.name === 'triage') {
    if (kind !== 'issue') return react('confused');
    const triaged = await triageIssue({ ...options, runAi: true, env }).catch(error => {
      log(`AI issue triage failed: ${error.message}`);
      return null;
    });
    return react(triaged ? '+1' : 'confused');
  }
  if (command.name === 'learn') {
    const learnLang =
      config.language?.output === 'en' || config.language?.output === 'es'
        ? config.language.output
        : command.language === 'es'
          ? 'es'
          : 'en';
    const learned = await runLearn({ options, openPr: !dryRun, language: learnLang, env }).catch(
      error => {
        log(`learning run failed: ${error.message}`);
        return null;
      }
    );
    if (learned && !dryRun && options.number && client.comment) {
      const reply = renderLearnCommandReply(learned, {
        repo: options.repo,
        language: learnLang,
        formality: config.language?.formality,
        localPrUrl: learned.localPrUrl ?? null,
        sharedPrUrl: learned.sharedPrUrl ?? null,
      });
      await client.comment(options.number, reply).catch(() => null);
    }
    return react(learned ? '+1' : 'confused');
  }
  if (command.name === 'pause') {
    if (kind !== 'pr') return react('confused');
    const pausedDef = config.labels?.paused ?? { name: 'centinela: paused', color: '94a3b8' };
    if (!dryRun) {
      await client.ensureLabel?.(pausedDef);
      await client.addLabels?.(options.number, [pausedDef.name]);
    }
    const tu = config.language?.formality === 'tu';
    const msg =
      command.language === 'es'
        ? tu
          ? `Revisiones automáticas pausadas en esta pull request (\`${pausedDef.name}\`). Comenta \`/centinela resume\` cuando quieras reanudarlas.`
          : `Revisiones automáticas pausadas en esta pull request (\`${pausedDef.name}\`). Comente \`/centinela resume\` cuando desee reanudarlas.`
        : `Automatic reviews paused on this pull request (\`${pausedDef.name}\`). Comment \`/centinela resume\` when ready to resume.`;
    if (dryRun) log(msg);
    else await client.comment?.(options.number, msg);
    await react('+1');
    return { paused: true, label: pausedDef.name };
  }
  if (command.name === 'resume') {
    if (kind !== 'pr') return react('confused');
    const pausedName = config.labels?.paused?.name ?? 'centinela: paused';
    if (!dryRun && client.removeLabel) {
      try {
        await client.removeLabel(options.number, pausedName);
      } catch (error) {
        log(`could not remove paused label (${pausedName}): ${error.message}`);
        return react('confused');
      }
    }
    const result = await triagePullRequest({ ...options, recheck: true, env });
    await react('+1');
    return result;
  }
  if (command.name === 'resolve') {
    if (kind !== 'pr') return react('confused');
    const rawThreads = client.reviewThreads
      ? await client.reviewThreads(options.number).catch(() => [])
      : [];
    const { ownOpen } = partitionOpenThreads(rawThreads, options.botLogin);
    const targets = command.all
      ? ownOpen
      : ownOpen.filter(t => t.isOutdated || isAwaitingMaintainer(t, options.botLogin));
    let resolvedCount = 0;
    for (const thread of targets) {
      if (dryRun) {
        resolvedCount++;
        continue;
      }
      if (client.resolveReviewThread) {
        const ok = await client.resolveReviewThread(thread.id).catch(() => false);
        if (ok) resolvedCount++;
      }
    }
    const failedCount = targets.length - resolvedCount;
    const checkPermissions = config.language?.formality === 'tu' ? 'verifica' : 'verifique';
    const msg =
      command.language === 'es'
        ? targets.length === 0
          ? 'No se encontraron hilos abiertos de Centinela listos para resolver.'
          : resolvedCount === 0
            ? `No se pudo resolver ninguno de los ${targets.length} hilos de Centinela (${checkPermissions} los permisos de la app o del token).`
            : failedCount > 0
              ? `Se resolvieron ${resolvedCount} de ${targets.length} hilos de Centinela (${failedCount} fallaron).`
              : `${resolvedCount === 1 ? 'Se resolvió 1 hilo' : `Se resolvieron ${resolvedCount} hilos`} de Centinela.`
        : targets.length === 0
          ? 'No open Centinela review threads matched for resolution.'
          : resolvedCount === 0
            ? `Could not resolve any of the ${targets.length} matching Centinela review threads (check token permissions).`
            : failedCount > 0
              ? `Resolved ${resolvedCount} of ${targets.length} Centinela review threads (${failedCount} failed).`
              : `Resolved ${resolvedCount} Centinela review ${resolvedCount === 1 ? 'thread' : 'threads'}.`;
    if (dryRun) log(msg);
    else await client.comment?.(options.number, msg);
    await react(targets.length > 0 && resolvedCount === 0 ? 'confused' : '+1');
    return { resolvedCount, failedCount, totalOwnOpen: ownOpen.length };
  }
  if (command.name === 'draft-pr' || command.name === 'fix-nits') {
    log(`command /centinela ${command.name} is handled by the Tier 2 execution workflow`);
    return react('+1');
  }
  const triage = kind === 'pr' ? triagePullRequest : triageIssue;
  const result = await triage({ ...options, recheck: true, env });
  await react('+1');
  return result;
}

/**
 * A Claude review of the pull request diff, posted as its own comment and kept apart from the
 * status: model output never approves or blocks. Once per head unless asked again.
 */
export async function runAiReview({
  options,
  again = false,
  full = false,
  tier = 'deep',
  env = process.env,
  model = null,
  automatic = false,
}) {
  const { client, config, number, dryRun, botLogin, log, clock = Date.now } = options;
  const startedAt = clock();
  const pr = await client.pull(number);
  if (pr.state !== 'open' && !options.force) return log(`#${number} is ${pr.state}; no AI review`);
  const prLabels = (pr.labels ?? []).map(label => (typeof label === 'string' ? label : label.name));
  const pausedLabel = config.labels?.paused?.name;
  if (automatic && pausedLabel && prLabels.includes(pausedLabel) && !options.force) {
    return log(`#${number} paused by maintainer (${pausedLabel}); skipping auto AI review`);
  }
  const language = resolveUiLanguage({ title: pr.title, body: pr.body ?? '', config });
  const existing =
    (await client.comments(number)).findLast(
      c =>
        c.user?.type === 'Bot' &&
        (!botLogin || c.user.login === botLogin) &&
        c.body?.startsWith(AI_MARKER)
    ) ?? null;
  if (existing && readAiHead(existing.body) === pr.head.sha && !again && !full) {
    log(`#${number} already has an AI review for ${pr.head.sha}`);
    return true;
  }
  const [files, rules, stack, rawReviewComments, rawCheckRuns, linkedIssues] = await Promise.all([
    client.pullFiles(number),
    // The base branch tip: trusted, and newer than the commit the pull request started from.
    loadProjectRules({ client, ref: pr.base.ref, paths: config.ai.rules }),
    detectStack({ client, ref: pr.base.sha, setting: config.stack, legacy: config.rules }),
    client.reviewComments ? client.reviewComments(number).catch(() => []) : [],
    client.checkRuns ? client.checkRuns(pr.head.sha).catch(() => []) : [],
    loadLinkedIssues({ client, pr, repo: options.repo, limit: 3 }),
  ]);

  const previousBlobs =
    !full && !again && config.ai?.incremental !== false ? readAiBlobs(existing?.body) : null;
  const delta = selectIncrementalFiles({ files, previousBlobs, config });
  if (delta.incremental && delta.targetFiles.length === 0) {
    log(`#${number} no reviewable file blobs changed since last AI review; skipping`);
    return true;
  }
  const reviewFiles = delta.incremental ? delta.targetFiles : files;
  const unchangedFiles = delta.incremental ? delta.unchangedFiles : [];

  const learned = await loadMultiProjectLearnings({
    client,
    ref: pr.base.ref ?? pr.base.sha,
    stacks: stack.packs,
    paths: stack.paths,
    config,
  });
  const selectedLearnings = selectLearningsForFiles({
    learnings: learned.learnings,
    suppressions: learned.suppressions,
    files: reviewFiles,
  });
  const existingReviews = rawReviewComments
    .filter(c => !(c.user?.type === 'Bot' && (!botLogin || c.user.login === botLogin)))
    .map(c => ({ user: c.user?.login, path: c.path, line: c.line, body: c.body }));
  const ciFailures = rawCheckRuns
    .filter(
      r =>
        r.status === 'completed' &&
        ['failure', 'timed_out'].includes(r.conclusion) &&
        !String(r.name ?? '')
          .toLowerCase()
          .includes((config.statusContext ?? 'centinela').toLowerCase())
    )
    .map(r => ({ name: r.name, conclusion: r.conclusion, summary: r.output?.title ?? null }));

  const activeModel = model ?? (!dryRun && aiConfigured(env, config) ? await createModel(env, fetch, config) : null);
  const providerMaxTokens = activeModel?.capabilities?.maxInputTokens ?? null;
  const effectiveMaxTokens = Math.min(config.ai.maxInputTokens, providerMaxTokens ?? config.ai.maxInputTokens);

  const contents = await loadFileContents({
    client,
    files: reviewFiles,
    head: pr.head.sha,
    config,
    budget: Math.min(config.ai.maxFileTokens, Math.floor(effectiveMaxTokens * 0.5)) * 2.3,
  });
  const tracked = stack.paths?.length ? stack.paths : await client.tree(pr.base.sha);
  const related = await loadRelatedFiles({
    client,
    contents,
    files: reviewFiles,
    tracked,
    head: pr.head.sha,
    config,
  });
  let prompt = buildPrompt({
    pr,
    files: reviewFiles,
    unchangedFiles,
    rules,
    learnings: selectedLearnings,
    glossary: learned.glossary?.[language] ?? [],
    existingReviews,
    ciFailures,
    linkedIssues,
    contents,
    related,
    stack: stack.packs,
    language,
    maxInputTokens: effectiveMaxTokens,
    config,
  });
  let effectiveTier = tier;
  let effectiveAgentic = config.ai?.agentic !== false;
  const modeTag = delta.incremental ? 'incremental' : 'full';
  const modelCalls = [];
  const logUsage = (phase, model, usage) => {
    if (!usage || !(usage.input || usage.output || usage.cacheRead || usage.cacheWrite)) return;
    modelCalls.push({ model, usage, provider: activeModel?.provider });
    const line = `usage (${phase}, ${model}, ${effectiveTier}/${modeTag}): ${formatUsageTelemetry({
      model,
      usage,
      provider: activeModel?.provider,
      now: clock(),
    })}`;
    log(line);
    if (!dryRun && env.GITHUB_STEP_SUMMARY) {
      try {
        appendFileSync(env.GITHUB_STEP_SUMMARY, `- PR #${number} ${line}\n`);
      } catch {
        // Step summary is best-effort.
      }
    }
  };
  log(
    `#${number} AI review (${effectiveTier}/${modeTag}) prompt: ~${prompt.tokens} tokens, ${prompt.files.length} files, ${prompt.fullFiles} in full, ${prompt.relatedFiles} related, ${selectedLearnings.length} learnings${rules.length ? `, rules from ${rules.map(r => r.file).join(', ')}` : ''}`
  );
  if (dryRun && !model) return { prompt };
  if (!prompt.tooLarge && !activeModel) {
    log('no AI provider is configured; set ANTHROPIC_API_KEY, GEMINI_API_KEY, OPENAI_API_KEY, GITHUB_MODELS_TOKEN or Anthropic WIF variables');
    return false;
  }

  const verifyPromptLimit = async current => {
    if (!current.tooLarge || !activeModel) return current;
    const exact = await countPromptTokens({
      model: activeModel,
      prompt: current,
      config,
      tier: effectiveTier,
    }).catch(error => {
      log(`#${number} token count fell back to estimate: ${error.message}`);
      return null;
    });
    if (exact === null) return current;
    const tooLarge = exact > effectiveMaxTokens;
    log(`#${number} AI review (${effectiveTier}) exact tokens: ${exact} (limit ${effectiveMaxTokens})`);
    return { ...current, tokens: exact, tooLarge };
  };

  prompt = await verifyPromptLimit(prompt);

  const capResult = applyReviewCostCap({
    promptTokens: prompt.tokens,
    config,
    provider: activeModel?.provider,
    tier: effectiveTier,
    agentic: effectiveAgentic,
    maxInputTokens: effectiveMaxTokens,
    openAiHost: activeModel?.capabilities?.openAiHost === true,
    now: clock(),
  });
  if (capResult.downgraded) {
    effectiveTier = capResult.tier;
    effectiveAgentic = capResult.agentic;
    log(
      `#${number} AI review downgraded for per-review budget ($${capResult.capUsd}): ${tier} -> ${effectiveTier}, agentic=${effectiveAgentic} (est. $${capResult.initialEstimateUsd?.toFixed(4)} -> $${capResult.finalEstimateUsd?.toFixed(4)})`
    );
  }
  if (capResult.stillOverCap) {
    log(
      `#${number} AI review worst-case estimate ($${capResult.finalEstimateUsd?.toFixed(4)}) still exceeds ai.maxCostUsdPerReview ($${capResult.capUsd})`
    );
  } else if (config.ai?.maxCostUsdPerReview != null && capResult.initialEstimateUsd === null) {
    log(
      `#${number} AI review per-review budget skipped: unknown model pricing for worst-case estimate`
    );
  }

  // Phase 1: Agentic read-only exploration for cross-package callers, policies and contracts.
  let exploredSummary = '';
  if (!prompt.tooLarge && activeModel && effectiveAgentic) {
    const explored = await exploreContext({
      model: activeModel,
      prompt,
      client,
      pr,
      tracked,
      config,
      tier: effectiveTier,
    });
    const exploreModel = resolveModelForProvider(config.ai.fastModel || config.ai.model, {
      provider: activeModel?.provider,
      tier: 'fast',
    });
    if (explored.skipped) log(`agentic exploration skipped: ${explored.skipped}`);
    if (explored.error) log(`explorer failed, reviewing without its context: ${explored.error}`);
    for (const usage of explored.usages) logUsage('explore', exploreModel, usage);
    if (explored.context) {
      exploredSummary = explored.context;
      log(`agentic exploration: ${explored.steps} tool call(s)`);
      prompt = await verifyPromptLimit(
        buildPrompt({
          pr,
          files: reviewFiles,
          unchangedFiles,
          rules,
          learnings: selectedLearnings,
          glossary: learned.glossary?.[language] ?? [],
          existingReviews,
          ciFailures,
          linkedIssues,
          exploredContext: explored.context,
          contents,
          related,
          stack: stack.packs,
          language,
          maxInputTokens: effectiveMaxTokens,
          config,
        })
      );
    }
  }

  const outcome = prompt.tooLarge
    ? { tooLarge: true }
    : await askClaude({ model: activeModel, prompt, config, tier: effectiveTier });
  const reviewModel =
    outcome.model ??
    resolveModelForProvider(
      effectiveTier === 'fast' ? (config.ai.fastModel || config.ai.model) : config.ai.model,
      { provider: activeModel?.provider, tier: effectiveTier }
    );
  logUsage('review', reviewModel, outcome.usage);

  // Phase 2: Critic / verifier removes false positives and duplicates before posting.
  if (outcome.result?.findings?.length && activeModel) {
    const verified = await verifyFindings({
      model: activeModel,
      prompt,
      findings: validFindings(outcome.result, prompt.files),
      files: reviewFiles,
      contents,
      existingReviews,
      rules,
      exploredContext: exploredSummary,
      config,
    }).catch(error => {
      // The review is already paid for: keep it and its cost.
      log(`verifier failed, keeping every finding: ${error.message}`);
      return { findings: validFindings(outcome.result, prompt.files), dropped: 0, usage: null };
    });
    if (verified.unusable) log(`verifier answer was ${verified.unusable}, keeping every finding`);
    if (verified.dropped > 0) log(`verifier filtered ${verified.dropped} low-signal finding(s)`);
    logUsage(
      'verify',
      resolveModelForProvider(config.ai.verifierModel || config.ai.fastModel || config.ai.model, {
        provider: activeModel?.provider,
        tier: 'fast',
      }),
      verified.usage
    );
    outcome.result = { ...outcome.result, findings: verified.findings };
  }

  const profile = config.ai?.profile ?? 'chill';
  // Line-level findings go out in one batch review; file-level fallbacks use the standalone PR comment API.
  let inline = [];
  if (outcome.result) {
    const plan = planInline({
      findings: validFindings(outcome.result, prompt.files),
      files: reviewFiles,
      posted: dryRun ? new Set() : postedFingerprints(rawReviewComments, botLogin),
      enabled: config.ai.inline,
      profile,
    });
    const lines = plan.lines;
    const lineInline = plan.inline.filter(f => !f._fileLevel);
    const fileInline = plan.inline.filter(f => f._fileLevel);
    const postedLine = [...lineInline];
    const postedFile = [];
    if (dryRun) {
      inline = [...lineInline, ...fileInline];
    } else {
      if (lineInline.length) {
        const ok = await client
          .createReview(number, {
            commit_id: pr.head.sha,
            event: 'COMMENT',
            body: automatic
              ? reviewBody(lineInline.length, language)
              : `${reviewBody(lineInline.length, language)}\n\n${AI_MANUAL_MARKER}`,
            comments: lineInline.map(f => reviewComment(f, lines.get(f.file), language)),
          })
          .then(() => true)
          .catch(error => {
            log(`inline review failed, keeping line findings in the summary: ${error.message}`);
            return false;
          });
        if (!ok) postedLine.length = 0;
      }
      if (fileInline.length && typeof client.createReviewComment === 'function') {
        for (const f of fileInline) {
          const ok = await client
            .createReviewComment(number, {
              commit_id: pr.head.sha,
              ...reviewComment(f, null, language),
            })
            .then(() => true)
            .catch(error => {
              log(`file-level review comment failed (${f.file}), keeping in summary: ${error.message}`);
              return false;
            });
          if (ok) postedFile.push(f);
        }
      }
      inline = [...postedLine, ...postedFile];
    }
  }
  const blobs = outcome.result
    ? serializeBlobMap(files, {
        includedFiles: prompt.files,
        previousBlobs: delta.incremental ? previousBlobs : null,
      })
    : null;
  // Refused, truncated and unreadable outcomes are still paid calls, so they count toward the quota.
  const finishedAt = clock();
  const runTimestamps = automatic && (outcome.result || outcome.error)
    ? [...readAiRunTimestamps(existing?.body), finishedAt]
    : readAiRunTimestamps(existing?.body);
  const runCostUsd = summarizeUsage(modelCalls, { now: finishedAt })?.usd ?? null;
  if (modelCalls.length > 0 && runCostUsd === null) {
    log(`#${number} AI review cost unknown (model price not listed); this month's recorded spend is now partial`);
  }
  const previousCost = readAiCost(existing?.body);
  const cost = modelCalls.length
    ? addAiCost(previousCost, { now: finishedAt, usd: runCostUsd })
    : previousCost;
  // An incremental summary keeps earlier findings on files whose blob did not change.
  const carried =
    delta.incremental && outcome.result
      ? validFindings({ findings: readAiFindings(existing?.body) }, unchangedFiles.map(f => f.filename))
      : [];
  const posted = dryRun ? new Set() : postedFingerprints(rawReviewComments, botLogin);
  const shown = outcome.result ? [...validFindings(outcome.result, prompt.files), ...carried] : [];
  // Fail closed: missing head/base repo metadata (e.g. deleted fork) is treated as an untrusted fork.
  const isForkPr =
    !pr.head?.repo?.full_name ||
    !pr.base?.repo?.full_name ||
    pr.head.repo.full_name.toLowerCase() !== pr.base.repo.full_name.toLowerCase();
  const agentPromptMode = config.ai?.agentPrompt ?? 'auto';
  const showAgentPrompt =
    agentPromptMode === 'always' ||
    (agentPromptMode === 'auto' && config.mode === 'team' && !isForkPr);
  const body = renderAiComment({
    head: pr.head.sha,
    language,
    formality: config.language?.formality,
    profile,
    linkedIssues,
    showAgentPrompt,
    model: outcome.model ?? reviewModel,
    outcome: carried.length ? { ...outcome, result: { ...outcome.result, findings: shown } } : outcome,
    files: [...prompt.files, ...new Set(carried.map(f => f.file))],
    blobs,
    runTimestamps,
    tokens: prompt.tokens,
    inline: [...inline, ...carried.filter(f => posted.has(findingFingerprint(f)))],
    findingsMarker: serializeFindings(shown),
    cost,
    costUsd: runCostUsd,
    showCost: config.ai?.showCost === true,
  });
  if (dryRun) {
    log(body);
    for (const f of inline) log(`inline ${f.file}:${f.line}\n${inlineComment(f, language)}`);
    return { prompt, outcome, inline };
  }
  await client.upsertComment(number, existing, body);
  const authorIsMaintainer =
    typeof options.authorIsMaintainer === 'boolean' || !options.onRunComplete
      ? options.authorIsMaintainer === true
      : await isVerifiedMaintainer({
          client,
          login: pr.user?.login,
          association: pr.author_association,
          config,
        });
  // Same rule as deterministic findings: new or resolved relative to the previous summary.
  const previousAi = new Set(
    outcome.result ? readAiFindings(existing?.body).map(findingFingerprint) : []
  );
  const shownAi = new Set(shown.map(findingFingerprint));
  await reportRun(
    { onRunComplete: options.onRunComplete, log },
    {
      ...runContext({
        item: pr,
        config,
        version: options.version,
        engineVersion: options.engineVersion,
        repositoryIds: options.repositoryIds,
        defaultBranch: options.defaultBranch,
        maintainer: authorIsMaintainer,
      }),
      phase: 'ai-review',
      kind: 'pr',
      headSha: pr.head.sha,
      language,
      outcome: outcome.tooLarge ? 'too-large' : (outcome.error ?? 'ok'),
      findings: shown.map(f => ({
        id: `ai/${f.category}`,
        severity: f.severity,
        fingerprint: findingFingerprint(f),
        isNew: !previousAi.has(findingFingerprint(f)),
      })),
      resolved: [...previousAi].filter(fp => !shownAi.has(fp)).length,
      usage: modelCalls,
      startedAt,
      endedAt: Math.max(startedAt, clock()),
    }
  );
  return { prompt, outcome, inline };
}

/**
 * Replies to questions or pushback on a Centinela review thread or `@centinela` mention,
 * logging structured feedback markers so the self-learning loop captures dismissals.
 */
export async function runConversation({
  options,
  conversation,
  env = process.env,
  model = null,
}) {
  const { client, config, number, dryRun, botLogin, log } = options;
  if (config.conversation?.enabled === false) return log('conversation replies are off');
  const comment = conversation?.comment;
  if (!comment || comment.user?.type === 'Bot') return log('ignoring bot comment');

  let parentComment = null;
  let existingReviewComments = [];
  if (conversation.isReviewComment) {
    if (!conversation.inReplyToId) return log('top-level review comment is not a Centinela reply');
    existingReviewComments = await client.reviewComments(number).catch(() => []);
    parentComment = existingReviewComments.find(c => c.id === conversation.inReplyToId) ?? null;
    const isOwnParent =
      parentComment?.user?.type === 'Bot' &&
      (!botLogin || parentComment.user.login === botLogin);
    if (!isOwnParent && !isCentinelaMention(comment.body, botLogin)) {
      return log('review reply is not addressed to Centinela');
    }
  } else if (!isCentinelaMention(comment.body, botLogin)) {
    return log('comment does not mention Centinela');
  }

  if (!model && !aiConfigured(env, config)) return log('AI provider is not configured for replies');
  const item = conversation.isReviewComment
    ? await client.pull(number)
    : await client.issue(number);

  const login = comment.user?.login ?? '';
  const maintainer = await isVerifiedMaintainer({
    client,
    login,
    association: comment.author_association,
    config,
  });
  const isAuthor = Boolean(
    login && item.user?.login && login.toLowerCase() === item.user.login.toLowerCase()
  );
  if (!maintainer && !isAuthor) {
    return log(`${login || 'user'} may not invoke Centinela conversations on #${number}`);
  }
  const maxReplies =
    config.conversation?.maxAuthorReplies === undefined ? 5 : config.conversation.maxAuthorReplies;
  if (!maintainer && maxReplies !== null) {
    let totalReplies = countBotReplies(existingReviewComments, botLogin);
    if (client.comments) {
      try {
        totalReplies += countBotReplies(await client.comments(number), botLogin);
      } catch {
        return log(`could not verify prior reply count on #${number}; failing closed`);
      }
    }
    if (!conversation.isReviewComment && client.reviewComments && item.pull_request) {
      try {
        totalReplies += countBotReplies(await client.reviewComments(number), botLogin);
      } catch {
        return log(`could not verify prior review replies on #${number}; failing closed`);
      }
    }
    if (totalReplies >= maxReplies) {
      return log(`author reply cap (${maxReplies}) reached on #${number}`);
    }
  }

  const rootComment = conversation.isReviewComment
    ? threadRootComment(existingReviewComments, parentComment)
    : null;
  const baseRef = item.base?.ref ?? (await client.repository().catch(() => ({ default_branch: 'main' }))).default_branch;
  const [rules, stack] = await Promise.all([
    loadProjectRules({ client, ref: baseRef, paths: config.ai.rules }),
    detectStack({ client, ref: baseRef, setting: config.stack, legacy: config.rules }).catch(
      () => ({ packs: [], paths: [] })
    ),
  ]);
  const learned = await loadMultiProjectLearnings({
    client,
    ref: baseRef,
    stacks: stack.packs,
    paths: stack.paths,
    config,
  });
  const activeModel = model ?? (await createModel(env, fetch, config));
  const response = await answerThread({
    model: activeModel,
    item,
    comment,
    parentComment: rootComment ?? parentComment,
    rules,
    learnings: learned.learnings,
    language: conversation.language,
    config,
  });
  if (!response.result) return log('could not generate thread reply');
  // Never let a non-maintainer conversationally auto-resolve a maintainer-severity thread.
  const ownRoot =
    rootComment?.user?.type === 'Bot' &&
    (!botLogin || rootComment.user.login === botLogin) &&
    String(rootComment.body ?? '').includes('<!-- centinela-ai-finding');
  const canResolve =
    maintainer ||
    (ownRoot &&
      !isMaintainerFindingBody(rootComment.body) &&
      !isMaintainerFindingBody(parentComment?.body));
  const effectiveResponse =
    conversation.isReviewComment && !canResolve && response.result.outcome === 'dismissed'
      ? {
          ...response,
          result: {
            ...response.result,
            outcome: 'acknowledged',
            reply:
              conversation.language === 'es'
                ? 'Gracias por el contexto. Como este punto requiere revisión de un mantenedor, dejo el hilo abierto para su confirmación.'
                : 'Thanks for the context. Because this finding requires maintainer review, I am leaving the thread open for a maintainer to confirm and resolve.',
          },
        }
      : response;
  const reply = renderThreadReply(effectiveResponse);
  if (dryRun) {
    log(reply);
    return effectiveResponse;
  }
  if (conversation.isReviewComment && client.replyToReviewComment) {
    await client.replyToReviewComment(number, rootComment?.id ?? parentComment?.id ?? comment.id, reply);
    if (
      canResolve &&
      effectiveResponse.result.outcome === 'dismissed' &&
      client.resolveReviewThreadForComment
    ) {
      await client
        .resolveReviewThreadForComment(number, rootComment?.id ?? parentComment?.id ?? comment.id)
        .catch(() => false);
    }
  } else {
    await client.comment(number, reply);
  }
  return effectiveResponse;
}

/**
 * Self-learning pass: harvests maintainer reviews, feedback reactions & post-merge regressions,
 * routes candidates to local repo or shared multi-project memory, retires noisy rules, and
 * opens/updates learning PRs (keeping ast-grep / pathInstructions proposals strictly opt-in).
 */
export async function runLearn({
  options,
  openPr = false,
  language = null,
  now = Date.now(),
  env = process.env,
  model = null,
}) {
  const { client, config, dryRun, botLogin, repo, log } = options;
  const uiLanguage =
    config.language?.output === 'en' || config.language?.output === 'es'
      ? config.language.output
      : language === 'es'
        ? 'es'
        : 'en';
  const formality = config.language?.formality === 'tu' ? 'tu' : 'usted';
  const repoInfo = await client.repository().catch(() => ({ default_branch: 'main', private: false }));
  const baseBranch = repoInfo.default_branch ?? 'main';
  const isPrivate = repoInfo.private === true;
  const localPath = config.learnings?.localPath || '.github/centinela/learnings.json';
  const [localText, stack] = await Promise.all([
    client.fileAt(localPath, baseBranch).catch(() => null),
    detectStack({ client, ref: baseBranch, setting: config.stack, legacy: config.rules }).catch(
      () => ({ packs: [], paths: [] })
    ),
  ]);
  const currentLocal = parseLearningsDoc(localText);
  const signals = await harvestSignals({
    client,
    config,
    repo,
    botLogin,
    baseBranch,
    since: currentLocal.lastHarvestAt,
    now,
  });

  const sharedRef = parseRemoteRef(config.learnings?.shared);
  const activeStacks = learningStacksFor({ packs: stack.packs, paths: stack.paths });
  const currentShared = new Map();
  if (sharedRef && client.externalFileAt) {
    const prefix = sharedRef.path ? `${sharedRef.path.replace(/\/+$/, '')}/` : 'learnings/';
    for (const key of ['global.json', ...activeStacks.map(s => `stacks/${s}.json`)]) {
      const text = await client
        .externalFileAt(sharedRef.repo, `${prefix}${key}`, sharedRef.ref)
        .catch(() => null);
      if (text) currentShared.set(key, parseLearningsDoc(text));
    }
  }

  let distilled = null;
  let regressionCandidates = null;
  const hasAiSignals = Boolean(signals.maintainerComments.length || signals.regressions?.length);
  if (hasAiSignals && (model || aiConfigured(env, config))) {
    const existingLearnings = [
      ...currentLocal.learnings,
      ...[...currentShared.values()].flatMap(doc => doc.learnings),
    ];
    const activeModel = model ?? (await createModel(env, fetch, config));
    if (signals.maintainerComments.length) {
      const res = await distillSignalsWithAi({
        model: activeModel,
        signals,
        existingLearnings,
        stacks: activeStacks,
        config,
      }).catch(error => {
        log(`AI distillation failed, falling back to heuristic routing: ${error.message}`);
        return { candidates: null };
      });
      if (res.usage?.input) {
        log(`learn distiller usage: ${res.usage.input} input, ${res.usage.output} output tokens`);
      }
      if (Array.isArray(res.candidates)) distilled = res.candidates;
    }
    if (signals.regressions?.length) {
      const regRes = await distillRegressionsWithAi({
        model: activeModel,
        regressions: signals.regressions,
        existingLearnings,
        existingAstGrep: config.rules?.astGrep ?? [],
        existingPathInstructions: config.ai?.pathInstructions ?? [],
        stacks: activeStacks,
        config,
        repo,
      }).catch(error => {
        log(`regression distillation failed, keeping deterministic summary: ${error.message}`);
        return null;
      });
      if (regRes?.usage?.input) {
        log(
          `regression distiller usage: ${regRes.usage.input} input, ${regRes.usage.output} output tokens`
        );
      }
      if (regRes && !regRes.error) regressionCandidates = regRes;
    }
  }

  const plan = planLearningUpdates({
    currentLocal,
    currentShared,
    signals,
    candidates: distilled,
    regressionCandidates,
    stacks: activeStacks,
    repo,
    isPrivate,
    config,
  });
  const body = renderLearningPrBody(plan, { repo, language: uiLanguage, formality });
  for (const { id, reason } of plan.droppedPatterns) {
    log(`learn: pattern of ${JSON.stringify(id)} not used: ${JSON.stringify(reason)}`);
  }
  log(
    `learn: scanned ${signals.scannedPrs} PRs, ${plan.regressions.length} regression(s) · +${plan.addedLocal.length} local, +${plan.addedShared.length} shared, -${plan.retirements.length} retired, ${plan.promotions.length} promotable, ${plan.astGrepProposals.length} ast-grep, ${plan.pathInstructionProposals.length} path-instruction`
  );
  if (dryRun || !openPr) {
    if (
      plan.addedLocal.length ||
      plan.addedShared.length ||
      plan.retirements.length ||
      plan.regressions.length ||
      plan.astGrepProposals.length ||
      plan.pathInstructionProposals.length
    ) {
      log(body);
    }
    return { ...plan, body, localPrUrl: null, sharedPrUrl: null };
  }

  let localPrUrl = null;
  let sharedPrUrl = null;
  const branch = 'chore/centinela-learnings';
  if ((plan.addedLocal.length || plan.retirements.length) && client.ensureBranch) {
    await client.ensureBranch({ targetRepo: repo, branch, from: baseBranch });
    await client.upsertRepoFile({
      targetRepo: repo,
      filePath: localPath,
      content: `${JSON.stringify(plan.nextLocal, null, 2)}\n`,
      branch,
      message: 'chore(centinela): update local learned rules',
    });
    const pr = await client.openOrUpdatePull({
      targetRepo: repo,
      head: branch,
      base: baseBranch,
      title: 'chore(centinela): update learned rules',
      body,
    });
    localPrUrl = pr?.html_url ?? null;
  }
  if (sharedRef && plan.sharedUpdates.size && client.ensureBranch) {
    const sourceLabel = isPrivate ? `private-${sha256(repo).slice(0, 8)}` : repo.split('/').pop();
    const sharedBranch = `chore/centinela-learnings-${sourceLabel}`;
    const prefix = sharedRef.path ? `${sharedRef.path.replace(/\/+$/, '')}/` : 'learnings/';
    await client.ensureBranch({
      targetRepo: sharedRef.repo,
      branch: sharedBranch,
      from: sharedRef.ref,
    });
    for (const [key, doc] of plan.sharedUpdates) {
      await client.upsertRepoFile({
        targetRepo: sharedRef.repo,
        filePath: `${prefix}${key}`,
        content: `${JSON.stringify(doc, null, 2)}\n`,
        branch: sharedBranch,
        message: `chore(centinela): update ${key} from ${sourceLabel}`,
      });
    }
    const sharedBody = renderLearningPrBody(
      {
        addedLocal: [],
        addedShared: plan.addedShared,
        retirements: [],
        promotions: [],
        regressions: [],
        astGrepProposals: [],
        pathInstructionProposals: [],
        postMergeFixes: [],
      },
      { repo: isPrivate ? 'private repository' : repo, language: uiLanguage, formality }
    );
    const sharedPr = await client.openOrUpdatePull({
      targetRepo: sharedRef.repo,
      head: sharedBranch,
      base: sharedRef.ref,
      title: `chore(centinela): fleet learnings from ${sourceLabel}`,
      body: sharedBody,
    });
    sharedPrUrl = sharedPr?.html_url ?? null;
  }
  if (
    !localPrUrl &&
    (plan.regressions.length || plan.astGrepProposals.length || plan.pathInstructionProposals.length)
  ) {
    log(body);
  }
  return { ...plan, body, localPrUrl, sharedPrUrl };
}

/**
 * Open items from outside contributors that Centinela never reviewed, such as those opened
 * before it was installed. A few per day keep the run short.
 */
export async function runBackfill(options, { limit = 10, scan = 50 } = {}) {
  const { client, config, botLogin, log } = options;
  let reviewed = 0;
  for (const item of (await client.openItems()).slice(0, scan)) {
    if (reviewed >= limit) break;
    const author = item.user?.login;
    const itemLabels = (item.labels ?? []).map(l => (typeof l === 'string' ? l : l.name));
    if (item.draft === true) continue;
    const lowerAuthor = String(author ?? '').toLowerCase();
    if ((config.skipAuthors ?? []).some(a => String(a).toLowerCase() === lowerAuthor)) continue;
    const authorIsMaintainer = await isVerifiedMaintainer({
      client,
      login: author,
      association: item.author_association,
      config,
    });
    if (
      shouldSkip({
        author,
        association: item.author_association,
        labels: itemLabels,
        draft: false,
        config,
        isMaintainerOverride: authorIsMaintainer,
      })
    )
      continue;
    if (ownComment(await client.comments(item.number), botLogin)) continue;
    const triage = item.pull_request ? triagePullRequest : triageIssue;
    // A clean issue keeps no marker, so every pass sees it as new: reporting it would repeat daily.
    await triage({ ...options, number: item.number, action: null, reportClean: false }).catch(error =>
      log(`#${item.number} backfill failed: ${error.message}`)
    );
    reviewed++;
  }
  log(`backfill: ${reviewed} item(s) reviewed for the first time`);
  return reviewed;
}

/**
 * Daily pass over items waiting on their author: one reminder after a quiet period, then an
 * optional close. Approved, maintainer and skipped items are left alone.
 */
export async function runLifecycle({ client, config, dryRun, botLogin, log, now = Date.now() }) {
  const settings = config.lifecycle;
  // Created here so maintainers find the AI review label before its first use.
  if (!dryRun) {
    for (const key of ['aiReview', 'aiTriage', 'learn']) {
      if (config.labels[key]) await client.ensureLabel(config.labels[key]);
    }
  }
  if (!settings.remindAfterDays) return log('lifecycle reminders are off');
  const waiting = new Map();
  for (const label of [config.labels.waitingOnAuthor.name, config.labels.needsInfo.name]) {
    for (const item of await client.waitingOn(label)) waiting.set(item.number, item);
  }
  const actions = [];
  for (const item of waiting.values()) {
    const labels = item.labels.map(label => (typeof label === 'string' ? label : label.name));
    const held = [config.overrideLabel, config.labels.needsMaintainer.name].some(name =>
      labels.includes(name)
    );
    const skip = shouldSkip({
      author: item.user.login,
      association: item.author_association,
      labels,
      draft: item.draft === true,
      // Reminders target contributors only, so maintainers are skipped in every mode.
      config: { ...config, mode: 'external' },
    });
    if (held || skip) continue;
    const timeline = await client.timeline(item.number);
    const activity = lastActivity({ created: item.created_at, author: item.user.login, timeline });
    const reminded = reminderAt(timeline, botLogin);
    const action = lifecycleAction({ now, activity, reminderAt: reminded, settings });
    if (!action) continue;
    const days = Math.floor((now - (action === 'close' ? reminded : activity)) / 86_400_000);
    const body = lifecycleComment(
      action,
      resolveUiLanguage({ title: item.title, body: item.body ?? '', config }),
      { author: item.user.login, days, closeAfterDays: settings.closeAfterDays },
      config.language?.formality
    );
    actions.push({ number: item.number, action });
    if (dryRun) {
      log(`#${item.number} ${action}\n${body}`);
      continue;
    }
    await client.comment(item.number, body);
    if (action === 'close') await client.close(item.number, Boolean(item.pull_request));
    log(`#${item.number} ${action}`);
  }
  log(`lifecycle: ${waiting.size} waiting on the author, ${actions.length} action(s)`);
  return actions;
}

/** Label events matter only for opt-in, approval, bug and action-request labels. */
export function relevantEvent(target, config) {
  if (target.action !== 'labeled' && target.action !== 'unlabeled') return true;
  const requestLabels = [
    config.labels.aiReview?.name,
    config.labels.aiTriage?.name,
    config.labels.learn?.name,
  ].filter(Boolean);
  if (requestLabels.includes(target.eventLabel)) return target.action === 'labeled';
  return [config.optInLabel, config.overrideLabel, config.issues.bugLabel].includes(
    target.eventLabel
  );
}

/** A clean issue reports a run unless the label event cannot change its review; the opt-in label can, for an issue skipped without it. */
export function reportsCleanIssue({ action, eventLabel }, config, needsOptIn = false) {
  if (action !== 'labeled' && action !== 'unlabeled') return true;
  if (needsOptIn && action === 'labeled' && eventLabel === config.optInLabel) return true;
  return eventLabel === config.issues.bugLabel;
}

/** Runs a maintainer label-triggered action and removes the label afterwards. */
export async function runLabeledAction(options, labelName, fn) {
  const { client, number, dryRun, log } = options;
  try {
    return await fn();
  } catch (error) {
    log(`labeled action (${labelName}) failed: ${error.message}`);
    return false;
  } finally {
    if (!dryRun) await client.removeLabel(number, labelName);
  }
}

export async function runLabeledAiReview(options) {
  return runLabeledAction(options, options.config.labels.aiReview.name, () =>
    runAiReview({ options, again: true, tier: 'deep', env: options.env, model: options.model })
  );
}

export async function main(argv = process.argv.slice(2), env = process.env, log = console.log) {
  const target = parseTarget(argv, env);
  const repo = env.GITHUB_REPOSITORY;
  const token = env.GITHUB_TOKEN ?? env.GH_TOKEN;
  const config = await loadConfig({
    client: createClient({ token, repo }),
    file: target.configFile,
    ref: target.ref,
    warn: log,
  });
  const badProvider = invalidProviderSetting(env);
  if (badProvider && (config.ai?.provider ?? 'auto') === 'auto') {
    log(`centinela: CENTINELA_AI_PROVIDER="${badProvider}" is not one of ${AI_PROVIDERS.join(', ')}; AI stays off until it is fixed`);
  }
  const client = createClient({ token, repo, statusContext: config.statusContext });
  const botLogin =
    env.CENTINELA_BOT_LOGIN || (env.GITHUB_ACTIONS === 'true' ? 'github-actions[bot]' : null);
  if (
    target.kind !== 'lifecycle' &&
    target.kind !== 'learn' &&
    !relevantEvent(target, config)
  )
    return log(`label ${target.eventLabel} does not affect the review`);
  const writeSummary = message => {
    log(message);
    if (target.dryRun && env.GITHUB_STEP_SUMMARY) {
      try {
        appendFileSync(env.GITHUB_STEP_SUMMARY, `${message}\n\n`);
      } catch {
        // Summary file is best-effort.
      }
    }
  };
  const options = {
    client,
    config,
    version: rulesVersion(config),
    // Inside Actions the identity is always known; dry runs accept any bot.
    botLogin,
    number: target.number,
    dryRun: target.dryRun,
    action: target.action,
    eventHeadSha: target.eventHeadSha,
    eventLabel: target.eventLabel,
    force: target.force,
    ref: target.ref,
    repo,
    log: writeSummary,
    onRunComplete: combineReporters([runEventSink(env), cloudReporter(env)]),
    repositoryIds: { id: env.GITHUB_REPOSITORY_ID, ownerId: env.GITHUB_REPOSITORY_OWNER_ID },
    defaultBranch: configOnDefaultBranch(target, env),
    engineVersion: engineVersion(),
  };
  if (target.kind === 'learn') {
    return runLearn({ options, openPr: !target.dryRun, env });
  }
  if (target.kind === 'lifecycle') {
    await runLifecycle({ client, config, dryRun: target.dryRun, botLogin, log: writeSummary });
    await runBackfill(options);
    if (config.learnings?.weeklyPr && new Date().getUTCDay() === 1) {
      await runLearn({ options, openPr: !target.dryRun, env }).catch(error =>
        writeSummary(`weekly learning pass failed: ${error.message}`)
      );
    }
    return;
  }
  if (target.command) return runCommand({ command: target.command, options, kind: target.kind, env });
  if (target.conversation) return runConversation({ options, conversation: target.conversation, env });
  if (
    target.kind === 'pr' &&
    target.action === 'labeled' &&
    target.eventLabel === config.labels.aiReview?.name
  )
    return runLabeledAiReview(options);
  if (
    target.kind === 'issue' &&
    target.action === 'labeled' &&
    target.eventLabel === config.labels.aiTriage?.name
  )
    return runLabeledAction(options, config.labels.aiTriage.name, () =>
      triageIssue({ ...options, runAi: true, env, labelEvent: target })
    );
  if (target.action === 'labeled' && target.eventLabel === config.labels.learn?.name)
    return runLabeledAction(options, config.labels.learn.name, () =>
      runLearn({ options, openPr: !target.dryRun, env })
    );
  return target.kind === 'pr'
    ? triagePullRequest({ ...options, env })
    : triageIssue({ ...options, env, labelEvent: target });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch(error => {
    console.error(error.message);
    process.exit(1);
  });
}
