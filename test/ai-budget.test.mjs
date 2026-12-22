import assert from 'node:assert/strict';
import test from 'node:test';
import {
  AI_COSTS_MARKER,
  AI_MARKER,
  DEEP_MAX_OUTPUT_TOKENS,
  EXPLORE_MAX_SUMMARY_CHARS,
  EXPLORE_MAX_TOOL_CALLS_PER_STEP,
  EXPLORE_STEP_MAX_OUTPUT_TOKENS,
  VERIFIER_MAX_OUTPUT_TOKENS,
  appendAiCost,
  applyReviewCostCap,
  checkAutoReviewQuota,
  estimateMaxReviewCostUsd,
  readAiBlobs,
  readAiCosts,
  readAiFindings,
  readAiRunTimestamps,
  renderAiComment,
  serializeFindings,
  sumMonthlyCostUsd,
  utcMonthKey,
} from '../src/lib/ai.mjs';
import { resolveConfig } from '../src/lib/config.mjs';
import { estimateCostUsd } from '../src/lib/providers.mjs';
import { renderComment, tuCoverageGaps } from '../src/lib/render.mjs';
import { runAiReview, runLabeledAiReview, triagePullRequest } from '../src/centinela.mjs';

function makePrClient({
  prOverrides = {},
  files = [
    {
      filename: 'src/app.js',
      status: 'modified',
      sha: 'abcdef1234567890',
      additions: 10,
      deletions: 2,
      changes: 12,
      patch: '@@ -1,2 +1,10 @@\n+const a = 1;\n+const b = 2;',
    },
  ],
  comments = [],
  reviews = [],
  repoIssueCommentsImpl = async () => [],
} = {}) {
  const postedComments = [];
  const updatedComments = [];
  const statuses = [];
  const labels = [];
  const pr = {
    number: 42,
    state: 'open',
    title: 'feat(core): add helper',
    body: '## What\nAdds helper.\n\n## Why\nReuse logic.\n\n## How to test\nnpm test',
    user: { login: 'outside-dev' },
    author_association: 'CONTRIBUTOR',
    changed_files: files.length,
    commits: 1,
    head: { sha: '1111111111111111111111111111111111111111', ref: 'feat', repo: { full_name: 'outside-dev/repo' } },
    base: { sha: '2222222222222222222222222222222222222222', ref: 'main', repo: { full_name: 'acme/repo' } },
    labels: [],
    ...prOverrides,
  };
  return {
    postedComments,
    updatedComments,
    statuses,
    labels,
    pull: async () => pr,
    pullFiles: async () => files,
    pullCommits: async () => [{ sha: 'c1', commit: { message: 'feat(core): add helper', author: { name: 'Dev', email: 'dev@example.com' }, verification: { verified: true } } }],
    comments: async () => comments,
    reviewComments: async () => [],
    reviews: async () => reviews,
    reviewThreads: async () => [],
    repoIssueComments: repoIssueCommentsImpl,
    tree: async () => files.map(f => f.filename),
    fileAt: async () => null,
    commitTree: async () => 'tree123',
    repository: async () => ({ default_branch: 'main', private: false }),
    collaboratorPermission: async () => 'read',
    checkRuns: async () => [],
    openPulls: async () => [],
    compare: async () => null,
    ensureLabel: async () => {},
    addLabels: async (_n, ls) => labels.push(...ls),
    removeLabel: async () => {},
    upsertComment: async (_n, existing, body) => {
      if (existing) updatedComments.push(body);
      else postedComments.push(body);
      return { id: existing?.id ?? 1, body };
    },
    setStatus: async (sha, state, desc) => statuses.push({ sha, state, desc }),
    createReview: async () => ({}),
  };
}

test('resolveConfig validates ai USD spending cap and showCost settings', () => {
  assert.equal(resolveConfig({}).ai.maxCostUsdPerReview, null);
  assert.equal(resolveConfig({}).ai.maxCostUsdPerMonth, null);
  assert.equal(resolveConfig({}).ai.showCost, false);

  for (const ok of [null, 0, 0.05, 25]) {
    const cfg = resolveConfig({ ai: { maxCostUsdPerReview: ok, maxCostUsdPerMonth: ok, showCost: true } });
    assert.equal(cfg.ai.maxCostUsdPerReview, ok);
    assert.equal(cfg.ai.maxCostUsdPerMonth, ok);
    assert.equal(cfg.ai.showCost, true);
  }

  for (const bad of [-0.01, Number.NaN, Number.POSITIVE_INFINITY, '5']) {
    assert.throws(
      () => resolveConfig({ ai: { maxCostUsdPerReview: bad } }),
      /ai\.maxCostUsdPerReview must be zero, a positive number or null/
    );
    assert.throws(
      () => resolveConfig({ ai: { maxCostUsdPerMonth: bad } }),
      /ai\.maxCostUsdPerMonth must be zero, a positive number or null/
    );
  }
  assert.throws(
    () => resolveConfig({ ai: { showCost: 'yes' } }),
    /ai\.showCost must be a boolean/
  );
});

test('MODEL_PRICING updates Claude 5.5 rates and preserves model cacheRead multiplier with provider set', () => {
  const opus = estimateCostUsd({
    model: 'claude-opus-5-5',
    provider: 'anthropic',
    usage: { cacheRead: 1_000_000 },
  });
  const sonnet = estimateCostUsd({
    model: 'claude-sonnet-5-5',
    provider: 'anthropic',
    usage: { cacheRead: 1_000_000 },
  });
  assert.equal(opus.usd, 0.2);
  assert.equal(sonnet.usd, 0.1);
});

test('estimateMaxReviewCostUsd and applyReviewCostCap downgrade by worst-case cost and respect PR size', () => {
  const cfg = resolveConfig({
    ai: {
      model: 'claude-opus-5-5',
      fastModel: 'claude-sonnet-5-5',
      verifierModel: 'claude-sonnet-5-5',
      maxCostUsdPerReview: 0.05,
    },
  });
  const capped = applyReviewCostCap({
    promptTokens: 80_000,
    config: cfg,
    provider: 'anthropic',
    tier: 'deep',
    agentic: true,
  });
  assert.equal(capped.downgraded, true);
  assert.equal(capped.tier, 'fast');
  assert.equal(capped.agentic, false);
  assert.equal(capped.stillOverCap, true);
  assert.ok(capped.initialEstimateUsd > capped.finalEstimateUsd);
  assert.ok(capped.finalEstimateUsd > 0.05);

  // Size-sensitive paired check: same model and cap, small PR stays deep while large PR downgrades to fast.
  const noExploreCfg = resolveConfig({
    ai: {
      model: 'claude-opus-5-5',
      fastModel: 'claude-sonnet-5-5',
      agentic: false,
      verify: false,
    },
  });
  const smallEst = estimateMaxReviewCostUsd({ promptTokens: 2_000, config: noExploreCfg, provider: 'anthropic', tier: 'deep', agentic: false });
  const largeEst = estimateMaxReviewCostUsd({ promptTokens: 150_000, config: noExploreCfg, provider: 'anthropic', tier: 'deep', agentic: false });
  assert.ok(largeEst > smallEst);
  const midCap = (smallEst + largeEst) / 2;
  const pairedCfg = resolveConfig({
    ai: {
      model: 'claude-opus-5-5',
      fastModel: 'claude-sonnet-5-5',
      agentic: false,
      verify: false,
      maxCostUsdPerReview: midCap,
    },
  });
  assert.equal(
    applyReviewCostCap({ promptTokens: 2_000, config: pairedCfg, provider: 'anthropic', tier: 'deep', agentic: false }).tier,
    'deep'
  );
  assert.equal(
    applyReviewCostCap({ promptTokens: 150_000, config: pairedCfg, provider: 'anthropic', tier: 'deep', agentic: false }).tier,
    'fast'
  );

  // Unknown pricing fails open (returns null estimate).
  const unknownCfg = resolveConfig({
    ai: { model: 'claude-unpriced-9-9', maxCostUsdPerReview: 0.05 },
  });
  const unknownRes = applyReviewCostCap({
    promptTokens: 10_000,
    config: unknownCfg,
    provider: 'anthropic',
    tier: 'deep',
    agentic: true,
  });
  assert.equal(unknownRes.downgraded, false);
  assert.equal(unknownRes.initialEstimateUsd, null);
});

test('cost marker round-trips without breaking existing AI header markers and ignores spoofed comments', () => {
  const now = Date.parse('2026-12-15T12:00:00Z');
  const prevMonth = Date.parse('2026-11-10T12:00:00Z');
  assert.equal(utcMonthKey(now), '2026-12');

  let entries = [];
  entries = appendAiCost(entries, { now: prevMonth, usd: 0.5 });
  for (let i = 0; i < 60; i++) {
    entries = appendAiCost(entries, { now, usd: 0.01 });
  }
  // Null cost leaves existing buckets untouched.
  const unchanged = appendAiCost(entries, { now, usd: null });
  assert.deepEqual(unchanged, entries);

  const findings = [
    {
      file: 'src/a.js',
      line: 1,
      category: 'correctness',
      severity: 'maintainer',
      title: 'Check null',
      detail: 'Guard null.',
    },
  ];
  const body = renderAiComment({
    head: 'deadbeef1234567890',
    language: 'en',
    model: 'claude-sonnet-5-5',
    outcome: { result: { summary: 'ok', findings } },
    files: ['src/a.js'],
    blobs: 'eyJzcmMvYS5qcyI6ImFiYzEyMzQ1Njc4OSJ9',
    runTimestamps: [1000, 2000],
    findingsMarker: serializeFindings(findings),
    costEntries: entries,
    costUsd: 0.0123,
    showCost: true,
  });
  assert.ok(body.includes(AI_COSTS_MARKER));
  assert.deepEqual(readAiRunTimestamps(body), [1000, 2000]);
  assert.deepEqual({ ...readAiBlobs(body) }, { 'src/a.js': 'abc123456789' });
  assert.equal(readAiFindings(body).length, 1);
  assert.deepEqual(readAiCosts(body), [
    { month: '2026-11', usd: 0.5 },
    { month: '2026-12', usd: 0.6 },
  ]);
  assert.match(body, /Estimated cost: ~\$0\.0123/);

  const bodyEsUsted = renderAiComment({
    head: 'deadbeef1234567890',
    language: 'es',
    formality: 'usted',
    model: 'claude-sonnet-5-5',
    outcome: { result: { summary: 'ok', findings: [] } },
    costUsd: 0.0123,
    showCost: true,
  });
  assert.match(bodyEsUsted, /Costo estimado: ~\$0\.0123/);

  const bodyEsTu = renderAiComment({
    head: 'deadbeef1234567890',
    language: 'es',
    formality: 'tu',
    model: 'claude-sonnet-5-5',
    outcome: { result: { summary: 'ok', findings: [] } },
    costUsd: 0.0123,
    showCost: true,
  });
  assert.match(bodyEsTu, /Costo estimado: ~\$0\.0123/);

  const bodyHidden = renderAiComment({
    head: 'deadbeef1234567890',
    language: 'en',
    model: 'claude-sonnet-5-5',
    outcome: { result: { summary: 'ok', findings: [] } },
    costUsd: 0.0123,
    showCost: false,
  });
  assert.doesNotMatch(bodyHidden, /Estimated cost/);

  const total = sumMonthlyCostUsd({
    now,
    botLogin: 'github-actions[bot]',
    comments: [
      { user: { type: 'Bot', login: 'github-actions[bot]' }, body },
      { user: { type: 'Bot', login: 'github-actions[bot]' }, body: `${AI_MARKER} head=abc -->\n<!-- centinela-ai-costs 2026-12:1.400000 -->\nBody` },
      { user: { type: 'User', login: 'attacker' }, body: `${AI_MARKER} head=abc -->\n<!-- centinela-ai-costs 2026-12:999.000000 -->\nSpoof` },
    ],
  });
  assert.equal(total, 2);
});

test('checkAutoReviewQuota checks count caps first and fails closed on unknown monthly spend', () => {
  const now = Date.parse('2026-12-15T12:00:00Z');
  const cfg = resolveConfig({
    ai: { maxAutoReviewsPerHour: 1, maxAutoReviewsPerPr: 2, maxCostUsdPerMonth: 5 },
  });
  assert.equal(
    checkAutoReviewQuota({ runTimestamps: [now - 1000], now, config: cfg, monthlyCostUsd: 10 }).reason,
    'hourly-limit'
  );
  assert.equal(
    checkAutoReviewQuota({ runTimestamps: [now - 7_200_000, now - 10_800_000], now, config: cfg, monthlyCostUsd: 10 }).reason,
    'pr-limit'
  );
  assert.equal(
    checkAutoReviewQuota({ runTimestamps: [], now, config: cfg, monthlyCostUsd: null }).reason,
    'monthly-budget-unknown'
  );
  assert.equal(
    checkAutoReviewQuota({ runTimestamps: [], now, config: cfg, monthlyCostUsd: 5 }).reason,
    'monthly-budget'
  );
  assert.equal(
    checkAutoReviewQuota({ runTimestamps: [], now, config: cfg, monthlyCostUsd: 4.99 }).allowed,
    true
  );
});

test('triagePullRequest skips repoIssueComments on count cap, pauses fail-closed on API error/truncation, and emits non-optional status notice', async () => {
  const now = Date.parse('2026-12-15T12:00:00Z');
  const baseCfg = resolveConfig({
    mode: 'external',
    ai: {
      provider: 'anthropic',
      autoReview: 'tiered',
      maxAutoReviewsPerHour: 1,
      maxAutoReviewsPerPr: 8,
      maxCostUsdPerMonth: 0.005,
    },
  });
  let apiCalls = 0;
  const mockModel = {
    provider: 'anthropic',
    capabilities: { maxInputTokens: 180_000, supportsCaching: true, supportsEffort: true, supportsTools: true, cacheReadMultiplier: 0.1 },
    messages: { create: async () => ({ content: [], stop_reason: 'end_turn', usage: { input_tokens: 1, output_tokens: 1 } }) },
    beta: { messages: { stream: () => ({ finalMessage: async () => ({ model: 'claude-sonnet-5-5', stop_reason: 'end_turn', content: [{ type: 'text', text: '{"summary":"ok","findings":[]}' }], usage: { input_tokens: 100, output_tokens: 50 } }) }) } },
  };

  // 1. Count quota blocks first -> zero repoIssueComments calls.
  const countClient = makePrClient({
    comments: [{ id: 10, user: { type: 'Bot', login: 'github-actions[bot]' }, body: `${AI_MARKER} head=old -->\n<!-- centinela-ai-runs ${now - 1000} -->\nok` }],
    repoIssueCommentsImpl: async () => {
      apiCalls++;
      return [];
    },
  });
  await triagePullRequest({
    client: countClient,
    config: baseCfg,
    number: 42,
    repo: 'acme/repo',
    version: 'abcdef12',
    botLogin: 'github-actions[bot]',
    env: {},
    log: () => {},
    clock: () => now,
    model: mockModel,
  });
  assert.equal(apiCalls, 0);

  // 2. Monthly spend reached -> skips runAiReview and posts sub-cent notice.
  const overClient = makePrClient({
    repoIssueCommentsImpl: async () => [
      { user: { type: 'Bot', login: 'github-actions[bot]' }, body: `${AI_MARKER} head=old -->\n<!-- centinela-ai-costs 2026-12:0.006000 -->\nok` },
    ],
  });
  await triagePullRequest({
    client: overClient,
    config: baseCfg,
    number: 42,
    repo: 'acme/repo',
    version: 'abcdef12',
    botLogin: 'github-actions[bot]',
    env: {},
    log: () => {},
    clock: () => now,
    model: mockModel,
  });
  assert.equal(overClient.postedComments.length, 1);
  assert.match(overClient.postedComments[0], /monthly spending cap \(\$0\.0060 \/ \$0\.0050\) reached/);

  // 3. API error -> fail-closed monthly-budget-unknown notice.
  const errClient = makePrClient({
    repoIssueCommentsImpl: async () => {
      throw new Error('rate limit');
    },
  });
  await triagePullRequest({
    client: errClient,
    config: baseCfg,
    number: 42,
    repo: 'acme/repo',
    version: 'abcdef12',
    botLogin: 'github-actions[bot]',
    env: {},
    log: () => {},
    clock: () => now,
    model: mockModel,
  });
  assert.match(errClient.postedComments[0], /monthly spend could not be verified against the \$0\.0050 cap/);

  // 4. Truncated repo comments (length >= 3000) -> fail-closed.
  const truncClient = makePrClient({
    repoIssueCommentsImpl: async () => Array.from({ length: 3000 }, () => ({ user: { type: 'User', login: 'x' }, body: 'hi' })),
  });
  await triagePullRequest({
    client: truncClient,
    config: baseCfg,
    number: 42,
    repo: 'acme/repo',
    version: 'abcdef12',
    botLogin: 'github-actions[bot]',
    env: {},
    log: () => {},
    clock: () => now,
    model: mockModel,
  });
  assert.match(truncClient.postedComments[0], /monthly spend could not be verified/);

  // 5. Notice survives comment budget truncation in both en and es.
  const hugeFindings = Array.from({ length: 120 }, (_, i) => ({
    id: 'tests',
    severity: 'suggestion',
    params: { lines: i + 10 },
    file: `src/file-${i}.js`,
  }));
  const esNotice = renderComment({
    kind: 'pr',
    repo: 'acme/repo',
    config: resolveConfig({ language: { output: 'es', formality: 'tu' } }),
    author: 'dev',
    findings: hugeFindings,
    language: 'es',
    key: 'abc',
    rulesVersion: '12345678',
    aiBudgetNotice: { reason: 'monthly-budget', spentUsd: 0.006, limitUsd: 0.005 },
  });
  assert.match(esNotice, /límite mensual de gasto \(\$0\.0060 \/ \$0\.0050\)/);
  assert.deepEqual(tuCoverageGaps(), []);
});

test('runAiReview applies maxCostUsdPerReview downgrade on manual calls and persists cost with injected clock', async () => {
  const fixedNow = Date.parse('2026-12-15T18:30:00Z');
  const logs = [];
  const usedModels = [];
  const cfg = resolveConfig({
    ai: {
      provider: 'anthropic',
      model: 'claude-opus-5-5',
      fastModel: 'claude-sonnet-5-5',
      maxCostUsdPerReview: 0.05,
      showCost: true,
    },
  });
  const client = makePrClient();
  const mockModel = {
    provider: 'anthropic',
    capabilities: { maxInputTokens: 180_000, supportsCaching: true, supportsEffort: true, supportsTools: true, cacheReadMultiplier: 0.1 },
    messages: {
      create: async req => {
        usedModels.push(`explore:${req.model}`);
        return { content: [], stop_reason: 'end_turn', usage: { input_tokens: 100, output_tokens: 50 } };
      },
    },
    beta: {
      messages: {
        stream: req => {
          usedModels.push(`review:${req.model}`);
          return {
            finalMessage: async () => ({
              model: req.model,
              stop_reason: 'end_turn',
              content: [{ type: 'text', text: '{"summary":"Clean.","findings":[]}' }],
              usage: { input_tokens: 1000, output_tokens: 200 },
            }),
          };
        },
      },
    },
  };
  await runAiReview({
    options: {
      client,
      config: cfg,
      number: 42,
      dryRun: false,
      repo: 'acme/repo',
      version: 'abcdef12',
      botLogin: 'github-actions[bot]',
      log: msg => logs.push(msg),
      clock: () => fixedNow,
    },
    again: true,
    tier: 'deep',
    automatic: false,
    model: mockModel,
  });

  // Downgraded from deep (opus) to fast (sonnet) with agentic exploration disabled.
  assert.deepEqual(usedModels, ['review:claude-sonnet-5-5']);
  assert.ok(logs.some(l => l.includes('fast/full') && l.includes('claude-sonnet-5-5')));
  assert.ok(logs.some(l => /per-review budget|still exceeds/.test(l)));
  assert.equal(client.postedComments.length, 1);
  assert.deepEqual(readAiCosts(client.postedComments[0]), [{ month: '2026-12', usd: 0.004 }]);
  assert.match(client.postedComments[0], /Estimated cost: ~\$0\.0040/);
});

test('worst-case estimate covers maxed explorer + askClaude + verifier, and clock/label/manual caps behave cleanly', async () => {
  const promptTokens = 30_000;
  const maxSteps = 4;
  const cfg = resolveConfig({
    ai: {
      model: 'claude-opus-5-5',
      fastModel: 'claude-sonnet-5-5',
      verifierModel: 'claude-sonnet-5-5',
      maxToolSteps: maxSteps,
      maxInputTokens: 180_000,
      maxCostUsdPerReview: 0.05,
      maxCostUsdPerMonth: 0.001,
    },
  });
  const worstCase = estimateMaxReviewCostUsd({
    promptTokens,
    config: cfg,
    provider: 'anthropic',
    tier: 'deep',
    agentic: true,
  });
  const charsPerToken = 2.3;
  const maxRulesChars = 40_000;
  const maxToolOutputChars = 14_000;
  const baseExplore = Math.min(promptTokens, Math.ceil(80_000 / charsPerToken));
  const stepGrowth =
    Math.ceil((EXPLORE_MAX_TOOL_CALLS_PER_STEP * maxToolOutputChars) / charsPerToken) +
    EXPLORE_STEP_MAX_OUTPUT_TOKENS;
  let actualTotal = 0;
  let delta = 0;
  for (let i = 0; i < maxSteps; i++) {
    const usage =
      i === 0
        ? { cacheWrite: baseExplore, output: EXPLORE_STEP_MAX_OUTPUT_TOKENS }
        : {
            cacheRead: baseExplore,
            input: Math.max(0, Math.min(180_000, baseExplore + delta) - baseExplore),
            output: EXPLORE_STEP_MAX_OUTPUT_TOKENS,
          };
    actualTotal += estimateCostUsd({ model: 'claude-sonnet-5-5', provider: 'anthropic', usage }).usd;
    delta += stepGrowth;
  }
  const mainInput = Math.min(180_000, promptTokens + Math.ceil(EXPLORE_MAX_SUMMARY_CHARS / charsPerToken));
  const cacheWrite = Math.min(mainInput, Math.ceil(maxRulesChars / charsPerToken));
  actualTotal += estimateCostUsd({
    model: 'claude-opus-5-5',
    provider: 'anthropic',
    usage: { input: mainInput - cacheWrite, cacheWrite, output: DEEP_MAX_OUTPUT_TOKENS },
  }).usd;
  actualTotal += estimateCostUsd({
    model: 'claude-sonnet-5-5',
    provider: 'anthropic',
    usage: { input: Math.min(promptTokens, Math.ceil(60_000 / charsPerToken)), output: VERIFIER_MAX_OUTPUT_TOKENS },
  }).usd;
  assert.ok(actualTotal <= worstCase + 1e-6, `actual ${actualTotal} exceeded worst-case ${worstCase}`);

  // Automatic run uses injected clock for runTimestamps even when monthly cap is already exceeded on manual calls.
  const fixedNow = Date.parse('2026-12-16T09:00:00Z');
  const autoClient = makePrClient();
  const mockModel = {
    provider: 'anthropic',
    capabilities: { maxInputTokens: 180_000, supportsCaching: true, supportsEffort: true, supportsTools: true, cacheReadMultiplier: 0.1 },
    messages: { create: async () => ({ content: [], stop_reason: 'end_turn', usage: { input_tokens: 1, output_tokens: 1 } }) },
    beta: {
      messages: {
        stream: req => ({
          finalMessage: async () => ({
            model: req.model,
            stop_reason: 'end_turn',
            content: [{ type: 'text', text: '{"summary":"ok","findings":[]}' }],
            usage: { input_tokens: 1000, output_tokens: 200 },
          }),
        }),
      },
    },
  };
  await runAiReview({
    options: {
      client: autoClient,
      config: cfg,
      number: 42,
      dryRun: false,
      repo: 'acme/repo',
      version: 'abcdef12',
      botLogin: 'github-actions[bot]',
      log: () => {},
      clock: () => fixedNow,
    },
    again: true,
    tier: 'fast',
    automatic: true,
    model: mockModel,
  });
  assert.deepEqual(readAiRunTimestamps(autoClient.postedComments[0]), [fixedNow]);

  // Labeled AI review route also downgrades via maxCostUsdPerReview.
  const labeledModels = [];
  const labelClient = makePrClient({
    prOverrides: { labels: [{ name: cfg.labels.aiReview.name }] },
    repoIssueCommentsImpl: async () => [
      { user: { type: 'Bot', login: 'github-actions[bot]' }, body: `${AI_MARKER} head=old -->\n<!-- centinela-ai-costs 2026-12:5.000000 -->\nok` },
    ],
  });
  await runLabeledAiReview({
    client: labelClient,
    config: cfg,
    number: 42,
    dryRun: false,
    repo: 'acme/repo',
    version: 'abcdef12',
    botLogin: 'github-actions[bot]',
    log: () => {},
    clock: () => fixedNow,
    model: {
      ...mockModel,
      beta: {
        messages: {
          stream: req => {
            labeledModels.push(req.model);
            return {
              finalMessage: async () => ({
                model: req.model,
                stop_reason: 'end_turn',
                content: [{ type: 'text', text: '{"summary":"ok","findings":[]}' }],
                usage: { input_tokens: 500, output_tokens: 100 },
              }),
            };
          },
        },
      },
    },
  });
  assert.deepEqual(labeledModels, ['claude-sonnet-5-5']);
});
