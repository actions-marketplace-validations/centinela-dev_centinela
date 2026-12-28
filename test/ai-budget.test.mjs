import assert from 'node:assert/strict';
import test from 'node:test';
import {
  AI_COSTS_MARKER,
  AI_MARKER,
  addAiCost,
  applyReviewCostCap,
  estimateMaxReviewCostUsd,
  readAiBlobs,
  readAiCost,
  readAiFindings,
  readAiRunTimestamps,
  renderAiComment,
  serializeBlobMap,
  serializeFindings,
  sumMonthlyCostUsd,
} from '../src/lib/ai.mjs';
import { resolveConfig } from '../src/lib/config.mjs';
import { createFetchProvider, estimateCostUsd } from '../src/lib/providers.mjs';
import { renderComment, tuCoverageGaps } from '../src/lib/render.mjs';
import { MAX_COMMENT_CHARS } from '../src/lib/walkthrough.mjs';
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

test('Claude prices match the published USD per 1M tokens', () => {
  // [model, input, output, cache read]
  const published = [
    ['claude-fable-5-2', 8, 40, 0.2],
    ['claude-fable-5-1', 10, 50, 0.25],
    ['claude-fable-5', 10, 50, 1],
    ['claude-opus-5-6', 4, 20, 0.2],
    ['claude-opus-5-5', 4, 20, 0.2],
    ['anthropic/claude-opus-5.5', 4, 20, 0.2],
    ['claude-opus-5', 5, 25, 0.5],
    ['claude-opus-4-8', 5, 25, 0.5],
    ['claude-opus-4-1-20250805', 15, 75, 1.5],
    ['claude-opus-4-20250514', 15, 75, 1.5],
    ['claude-opus-4@20250514', 15, 75, 1.5],
    ['anthropic/claude-opus-4', 15, 75, 1.5],
    ['claude-sonnet-5-6', 2, 10, 0.1],
    ['claude-sonnet-5-5', 2, 10, 0.1],
    ['claude-sonnet-5', 2, 10, 0.2],
    ['claude-sonnet-4-6', 3, 15, 0.3],
    ['claude-haiku-4-5', 1, 5, 0.1],
  ];
  const cost = (model, usage) => estimateCostUsd({ model, provider: 'anthropic', usage }).usd;
  for (const [model, input, output, cacheRead] of published) {
    assert.equal(cost(model, { input: 1_000_000 }), input, `${model} input`);
    assert.equal(cost(model, { output: 1_000_000 }), output, `${model} output`);
    assert.equal(cost(model, { cacheRead: 1_000_000 }), cacheRead, `${model} cache read`);
  }
  // Haiku 5.5 costs more once the prompt passes 100k tokens.
  assert.equal(cost('claude-haiku-5-5', { input: 100_000 }), 0.01);
  assert.equal(cost('claude-haiku-5-5', { input: 200_000 }), 0.1);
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

  // A cap that fits the fast tier keeps its exploration.
  const roomy = applyReviewCostCap({
    promptTokens: 30_000,
    config: resolveConfig({ ai: { maxCostUsdPerReview: 1 } }),
    provider: 'anthropic',
  });
  assert.deepEqual([roomy.tier, roomy.agentic, roomy.stillOverCap], ['fast', true, false]);

  // A fast model that costs more, or has no listed price, is no downgrade.
  for (const fastModel of ['claude-fable-5', 'claude-unpriced-9-9']) {
    const kept = applyReviewCostCap({
      promptTokens: 30_000,
      config: resolveConfig({
        ai: { model: 'claude-haiku-4-5', fastModel, agentic: false, verify: false, maxCostUsdPerReview: 0.1 },
      }),
      provider: 'anthropic',
    });
    assert.deepEqual([kept.tier, kept.downgraded, kept.stillOverCap], ['deep', false, true], fastModel);
  }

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
  const november = addAiCost(null, { now: Date.parse('2026-11-10T12:00:00Z'), usd: 0.5 });
  assert.deepEqual(november, { month: '2026-11', usd: 0.5, partial: false });
  const cost = addAiCost(addAiCost(november, { now, usd: 0.4 }), { now, usd: 0.2 });
  assert.deepEqual(cost, { month: '2026-12', usd: 0.6, partial: false });
  // An unpriced review keeps the known spend and marks the month partial from then on.
  const partial = addAiCost(addAiCost(cost, { now, usd: null }), { now, usd: 0.1 });
  assert.deepEqual(partial, { month: '2026-12', usd: 0.7, partial: true });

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
    cost,
    costUsd: 0.0123,
    showCost: true,
  });
  assert.ok(body.includes(AI_COSTS_MARKER));
  assert.deepEqual(readAiRunTimestamps(body), [1000, 2000]);
  assert.deepEqual({ ...readAiBlobs(body) }, { 'src/a.js': 'abc123456789' });
  assert.equal(readAiFindings(body).length, 1);
  assert.deepEqual(readAiCost(body), cost);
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

  const own = (id, text) => ({ id, user: { type: 'Bot', login: 'github-actions[bot]' }, body: text });
  assert.equal(sumMonthlyCostUsd({ now, comments: [own(1, body), own(1, body)] }), 0.6, 'repeated comment');
  const render = extra =>
    renderAiComment({
      head: 'deadbeef1234567890',
      language: 'en',
      model: 'claude-sonnet-5-5',
      outcome: { result: { summary: 'ok', findings } },
      ...extra,
    });
  assert.equal(sumMonthlyCostUsd({ now, comments: [own(1, render({ cost: partial }))] }), null);
  // Hidden markers alone over the comment limit: the body is cut, the spend is not.
  const cut = render({ cost, blobs: 'a'.repeat(32_000), findingsMarker: 'b'.repeat(30_000) });
  assert.equal(cut.length, MAX_COMMENT_CHARS);
  assert.deepEqual(readAiCost(cut), cost);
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

  const triage = (client, config = baseCfg) =>
    triagePullRequest({
      client,
      config,
      number: 42,
      repo: 'acme/repo',
      version: 'abcdef12',
      botLogin: 'github-actions[bot]',
      env: {},
      log: () => {},
      clock: () => now,
      model: mockModel,
    });

  // 1. Count quota blocks first -> zero repoIssueComments calls.
  const countClient = makePrClient({
    comments: [{ id: 10, user: { type: 'Bot', login: 'github-actions[bot]' }, body: `${AI_MARKER} head=old -->\n<!-- centinela-ai-runs ${now - 1000} -->\nok` }],
    repoIssueCommentsImpl: async () => {
      apiCalls++;
      return [];
    },
  });
  await triage(countClient);
  assert.equal(apiCalls, 0);

  // 2. Monthly spend reached -> skips runAiReview and posts sub-cent notice.
  const overClient = makePrClient({
    repoIssueCommentsImpl: async () => [
      { user: { type: 'Bot', login: 'github-actions[bot]' }, body: `${AI_MARKER} head=old -->\n<!-- centinela-ai-costs 2026-12:0.006000 -->\nok` },
    ],
  });
  await triage(overClient);
  assert.equal(overClient.postedComments.length, 1);
  assert.match(overClient.postedComments[0], /monthly spending cap \(\$0\.0060 \/ \$0\.0050\) reached/);

  // 3. API error -> fail-closed monthly-budget-unknown notice.
  const errClient = makePrClient({
    repoIssueCommentsImpl: async () => {
      throw new Error('rate limit');
    },
  });
  await triage(errClient);
  assert.match(errClient.postedComments[0], /monthly spend could not be verified against the \$0\.0050 cap/);

  // 4. Truncated repo comments (length >= 3000) -> fail-closed.
  const truncClient = makePrClient({
    repoIssueCommentsImpl: async () => Array.from({ length: 3000 }, () => ({ user: { type: 'User', login: 'x' }, body: 'hi' })),
  });
  await triage(truncClient);
  assert.match(truncClient.postedComments[0], /monthly spend could not be verified/);

  // 5. A model without a listed price would never move the recorded spend -> fail-closed.
  const unpricedClient = makePrClient();
  await triage(unpricedClient, {
    ...baseCfg,
    ai: { ...baseCfg.ai, fastModel: 'claude-unpriced-9-9' },
  });
  assert.match(unpricedClient.postedComments[0], /monthly spend could not be verified/);

  // 6. Spend under the cap still reviews.
  const underClient = makePrClient();
  await triage(underClient);
  assert.doesNotMatch(underClient.postedComments[0], /monthly spend/);
  assert.ok(underClient.postedComments.some(body => body.startsWith(AI_MARKER)));

  // 7. No notice when this head, or every file in it, already has an AI review.
  const [file] = await makePrClient().pullFiles();
  for (const header of [
    `${AI_MARKER} head=${'1'.repeat(40)} -->`,
    `${AI_MARKER} head=abc123 -->\n<!-- centinela-ai-blobs ${serializeBlobMap([file])} -->`,
  ]) {
    const comment = {
      id: 10,
      user: { type: 'Bot', login: 'github-actions[bot]' },
      body: header.replace(' -->', ' -->\n<!-- centinela-ai-costs 2026-12:9.000000 -->'),
    };
    const doneClient = makePrClient({
      comments: [comment],
      repoIssueCommentsImpl: async () => [comment],
    });
    await triage(doneClient);
    assert.equal(doneClient.postedComments.length, 1);
    assert.doesNotMatch(doneClient.postedComments[0], /spending cap/);
  }

  // 8. The notice stays when the comment is cut to GitHub's limit.
  const findings = Array.from({ length: 900 }, (_, i) => ({
    id: 'tests',
    severity: 'suggestion',
    params: { lines: i + 10 },
    file: `src/file-${i}.js`,
  }));
  for (const [language, notice] of [
    ['en', /monthly spending cap \(\$0\.0060 \/ \$0\.0050\)/],
    ['es', /límite mensual de gasto \(\$0\.0060 \/ \$0\.0050\)/],
  ]) {
    const comment = renderComment({
      kind: 'pr',
      repo: 'acme/repo',
      config: resolveConfig({ language: { output: language, formality: 'tu' } }),
      author: 'dev',
      findings,
      language,
      key: 'abc',
      rulesVersion: '12345678',
      aiBudgetNotice: { reason: 'monthly-budget', spentUsd: 0.006, limitUsd: 0.005 },
    });
    assert.doesNotMatch(comment, /file-899/);
    assert.match(comment, notice);
  }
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
  assert.deepEqual(readAiCost(client.postedComments[0]), { month: '2026-12', usd: 0.004, partial: false });
  assert.match(client.postedComments[0], /Estimated cost: ~\$0\.0040/);
});

test('worst-case estimate adds the explorer, review and verifier calls', () => {
  const estimate = ai =>
    estimateMaxReviewCostUsd({
      promptTokens: 30_000,
      config: resolveConfig({ ai: { promptCaching: false, maxToolSteps: 2, ...ai } }),
      provider: 'anthropic',
      tier: 'deep',
    });
  // Opus review: 30k input at $4 and 64k output at $20.
  const review = estimate({ agentic: false, verify: false });
  assert.equal(review, 1.4);
  // Sonnet verifier: 60k characters of evidence and 30k of candidates (39,131 tokens) at $2, and
  // 4,096 output at $10.
  assert.equal(estimate({ agentic: false, verify: true }), 1.519222);
  // The OpenAI adapter never asks for more than 16,384 output tokens.
  const openai = estimateMaxReviewCostUsd({
    promptTokens: 20_000,
    config: resolveConfig({ ai: { model: 'gpt-5', agentic: false, verify: false } }),
    provider: 'openai',
  });
  assert.equal(openai, estimateCostUsd({ model: 'gpt-5', usage: { input: 20_000, output: 16_384 } }).usd);
  // GPT-5.6 and later: input at 1.25x the $2 rate, plus $10 output over the limit really sent.
  const sol = (ai, openAiHost) =>
    estimateMaxReviewCostUsd({
      promptTokens: 100_000,
      config: resolveConfig({ ai: { agentic: false, ...ai } }),
      provider: 'openai',
      openAiHost,
    });
  assert.equal(sol({ verify: false }, true), 0.5);
  assert.equal(sol({ verify: false }, false), 0.41384);
  // The gpt-6-luna verifier: 39,131 input tokens at $0.125 and 25,000 output at $0.50.
  assert.equal(sol({ verify: true }, true), 0.517391);
  // An explorer that cannot call tools over chat completions never runs, so it costs nothing.
  const noTools = { agentic: true, fastModel: 'gpt-6.2-sol', verify: false };
  assert.equal(sol(noTools, true), 0.5);
  assert.ok(sol(noTools, false) > 0.5);
  // Two explorer steps re-send the 30k prompt, and the second also carries the first one's output.
  assert.ok(estimate({ agentic: true, verify: false }) > review + (2 * 30_000 * 2 + 2 * 2_048 * 10) / 1e6);
});

test('runAiReview uses the injected clock and the labeled route honors the per-review cap', async () => {
  const cfg = resolveConfig({
    ai: {
      model: 'claude-opus-5-5',
      fastModel: 'claude-sonnet-5-5',
      maxCostUsdPerReview: 0.05,
      maxCostUsdPerMonth: 0.001,
    },
  });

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

test('runAiReview keeps a paid review when the verifier fails, and prices each explorer request on its own', async () => {
  const now = Date.parse('2026-12-16T09:00:00Z');
  const review = async (ai, { onCreate, model }) => {
    const client = makePrClient();
    const finding = {
      file: 'src/app.js',
      line: 1,
      category: 'correctness',
      severity: 'maintainer',
      title: 'Check null',
      detail: 'Guard null.',
    };
    await runAiReview({
      options: {
        client,
        config: resolveConfig({ ai }),
        number: 42,
        repo: 'acme/repo',
        version: 'abcdef12',
        botLogin: 'github-actions[bot]',
        log: () => {},
        clock: () => now,
      },
      model: {
        provider: 'anthropic',
        capabilities: { maxInputTokens: 180_000, supportsCaching: true, supportsTools: true },
        messages: { create: onCreate },
        beta: {
          messages: {
            stream: () => ({
              finalMessage: async () => ({
                model,
                stop_reason: 'end_turn',
                content: [{ type: 'text', text: JSON.stringify({ summary: 'ok', findings: [finding] }) }],
                usage: { input_tokens: 1_000, output_tokens: 100 },
              }),
            }),
          },
        },
      },
    });
    return client.postedComments[0];
  };

  const overloaded = async () => {
    throw new Error('529 overloaded');
  };
  const kept = await review({ agentic: false }, { onCreate: overloaded, model: 'claude-opus-5-5' });
  assert.equal(readAiFindings(kept).length, 1);
  assert.deepEqual(readAiCost(kept), { month: '2026-12', usd: 0.006, partial: false });
  const unpriced = await review({ agentic: false }, { onCreate: overloaded, model: 'unlisted-model' });
  assert.deepEqual(readAiCost(unpriced), { month: '2026-12', usd: 0, partial: true });

  // Three 40k-token requests stay under the 100k-token rate: 3 x $0.0045, plus the $0.006 review.
  let step = 0;
  const explored = await review(
    { fastModel: 'claude-haiku-5-5', verify: false },
    {
      model: 'claude-opus-5-5',
      onCreate: async () => ({
        stop_reason: ++step < 3 ? 'tool_use' : 'end_turn',
        content: step < 3 ? [{ type: 'tool_use', id: `t${step}`, name: 'list_dir', input: { path: '.' } }] : [],
        usage: { input_tokens: 40_000, output_tokens: 1_000 },
      }),
    }
  );
  assert.equal(step, 3);
  assert.equal(readAiCost(explored).usd, 0.0195);
});

test('the per-review cap prices the output limit the OpenAI client really sends', async () => {
  const run = async baseUrl => {
    const sent = [];
    await runAiReview({
      options: {
        client: makePrClient(),
        config: resolveConfig({ ai: { agentic: false, verify: false, maxCostUsdPerReview: 0.2 } }),
        number: 42,
        repo: 'acme/repo',
        version: 'abcdef12',
        botLogin: 'github-actions[bot]',
        env: {},
        log: () => {},
      },
      tier: 'deep',
      model: createFetchProvider({
        provider: 'openai',
        env: { OPENAI_API_KEY: 'k', OPENAI_BASE_URL: baseUrl },
        fetchImpl: async (_url, init) => {
          sent.push(JSON.parse(init.body).model);
          const message = { content: '{"summary":"ok","findings":[]}' };
          return { ok: true, json: async () => ({ choices: [{ finish_reason: 'stop', message }] }) };
        },
      }),
    });
    return sent;
  };
  // 25,000 output tokens at $10 pass the $0.20 cap; the 16,384 of a compatible server do not.
  assert.deepEqual(await run(), ['gpt-6-luna']);
  assert.deepEqual(await run('https://gateway.example.com/v1'), ['gpt-6.2-sol']);
});

test('a failed explorer call and an unusable verifier answer keep the review and its cost', async () => {
  const log = [];
  const client = makePrClient();
  const tool = { id: 'call-1', type: 'function', function: { name: 'unknown_tool', arguments: '{}' } };
  const finding = {
    file: 'src/app.js', line: 1, startLine: 0, category: 'memory', severity: 'suggestion',
    title: 'Leak', detail: 'd', suggestion: '',
  };
  const usage = { prompt_tokens: 10_000, completion_tokens: 0 };
  const answers = [
    { finish_reason: 'tool_calls', message: { tool_calls: [tool] } },
    null,
    { finish_reason: 'stop', message: { content: JSON.stringify({ summary: 'ok', findings: [finding] }) } },
    { finish_reason: 'length', message: { content: '' } },
  ];
  const models = [];
  await runAiReview({
    options: {
      client,
      config: resolveConfig({}),
      number: 42,
      repo: 'acme/repo',
      version: 'abcdef12',
      botLogin: 'github-actions[bot]',
      env: {},
      log: line => log.push(line),
    },
    tier: 'deep',
    model: createFetchProvider({
      provider: 'openai',
      env: { OPENAI_API_KEY: 'k' },
      fetchImpl: async (_url, init) => {
        models.push(JSON.parse(init.body).model);
        const choice = answers[models.length - 1];
        if (!choice) return { ok: false, status: 400, text: async () => 'bad request' };
        return { ok: true, json: async () => ({ choices: [choice], usage }) };
      },
    }),
  });
  assert.deepEqual(models, ['gpt-6-luna', 'gpt-6-luna', 'gpt-6.2-sol', 'gpt-6-luna']);
  assert.ok(log.some(line => /explorer failed, reviewing without its context: .*400/.test(line)), log.join('\n'));
  assert.ok(log.some(line => line.includes('verifier answer was truncated, keeping every finding')), log.join('\n'));
  // The paid explorer step, the review and the verifier: 10k input each at $0.10, $2 and $0.10.
  assert.equal(readAiCost(client.postedComments[0]).usd, 0.022);

  // A model that cannot call tools over chat completions reviews without the explorer.
  models.length = 0;
  answers.splice(0, 2);
  log.length = 0;
  await runAiReview({
    options: {
      client: makePrClient(),
      config: resolveConfig({ ai: { model: 'gpt-6.2-sol', fastModel: '', verify: false } }),
      number: 42,
      repo: 'acme/repo',
      version: 'abcdef12',
      botLogin: 'github-actions[bot]',
      env: {},
      log: line => log.push(line),
    },
    tier: 'deep',
    model: createFetchProvider({
      provider: 'openai',
      env: { OPENAI_API_KEY: 'k' },
      fetchImpl: async (_url, init) => {
        models.push(JSON.parse(init.body).model);
        return { ok: true, json: async () => ({ choices: [answers[0]], usage }) };
      },
    }),
  });
  assert.deepEqual(models, ['gpt-6.2-sol']);
  assert.ok(log.some(line => line.includes('agentic exploration skipped: gpt-6.2-sol')), log.join('\n'));
});

test('OpenAI and Gemini models are priced at their list rates', () => {
  const million = 1_000_000;
  const usd = (model, usage) => estimateCostUsd({ model, usage }).usd;
  // [model, input, cached input, output]; 200k tokens stay under every long-context threshold.
  for (const [model, input, cached, output] of [
    ['gpt-6.2-sol', 2, 0.1, 10],
    ['gpt-6.1-sol', 2, 0.1, 10],
    ['gpt-6-sol', 2, 0.2, 10],
    ['gpt-6.1-terra', 1, 0.05, 5],
    ['gpt-6-luna', 0.1, 0.01, 0.5],
    ['gpt-5.5-pro', 30, 30, 180],
    ['gpt-5.5-2026-04-23', 5, 0.5, 30],
    ['gpt-5.6-sol', 5, 0.5, 30],
    ['gpt-5.5', 5, 0.5, 30],
    ['gpt-4.1', 2, 0.5, 8],
    ['gpt-4.1-mini', 0.4, 0.1, 1.6],
    ['gpt-4o-mini', 0.15, 0.075, 0.6],
    ['gemini-3.5-flash-lite', 0.3, 0.03, 2.5],
    ['gemini-2.5-flash-lite', 0.1, 0.025, 0.4],
    ['gpt-5', 2.5, 1.25, 10],
  ]) {
    const near = (usage, rate) => assert.ok(Math.abs(usd(model, usage) - rate / 5) < 1e-9, `${model} ${rate}`);
    near({ input: million / 5 }, input);
    near({ cacheRead: million / 5 }, cached);
    near({ output: million / 5 }, output);
  }
  assert.equal(usd('gpt-5.6-sol', { cacheWrite: 100_000 }), 0.625);
  // Long-context rates apply above 272K input tokens.
  for (const [model, expected] of [['gpt-6.2-sol', 1.215], ['gpt-6-luna', 0.06075], ['gpt-5.5', 3.045]]) {
    assert.ok(Math.abs(usd(model, { input: 300_000, output: 1_000 }) - expected) < 1e-9, model);
  }
});

test('Gemini 3.8 Flash doubles on 2027-01-01, Gemini 4 Helium prices at $1.50/$7.50, and monthly cap enforces it', async () => {
  const beforeSwitch = Date.UTC(2026, 11, 31, 23, 59, 59, 999);
  const atSwitch = Date.UTC(2027, 0, 1, 0, 0, 0);
  const cost = (model, usage, now) => estimateCostUsd({ model, provider: 'gemini', usage, now }).usd;

  assert.equal(cost('gemini-3.8-flash', { input: 1_000_000 }, beforeSwitch), 0.75);
  assert.equal(cost('gemini-3.8-flash', { output: 1_000_000 }, beforeSwitch), 3.75);
  assert.equal(cost('gemini-3.8-flash', { cacheRead: 1_000_000 }, beforeSwitch), 0.075);

  assert.equal(cost('gemini-3.8-flash', { input: 1_000_000 }, atSwitch), 1.5);
  assert.equal(cost('gemini-3.8-flash', { output: 1_000_000 }, atSwitch), 7.5);
  assert.equal(cost('gemini-3.8-flash', { cacheRead: 1_000_000 }, atSwitch), 0.15);
  assert.equal(cost('models/gemini-3.8-flash', { input: 1_000_000 }, atSwitch), 1.5);

  assert.equal(cost('gemini-4-helium', { input: 1_000_000 }, beforeSwitch), 1.5);
  assert.equal(cost('gemini-4-helium', { output: 1_000_000 }, beforeSwitch), 7.5);
  assert.equal(cost('gemini-4-helium', { cacheRead: 1_000_000 }, beforeSwitch), 0.15);

  assert.equal(cost('gemini-2.5-flash', { input: 1_000_000 }, atSwitch), 0.3);
  assert.equal(cost('gemini-2.5-flash-lite', { input: 1_000_000 }, atSwitch), 0.1);

  const cfg = resolveConfig({
    ai: {
      provider: 'gemini',
      model: 'gemini-3.8-flash',
      fastModel: 'gemini-3.8-flash',
      autoReview: 'always',
      agentic: false,
      verify: false,
      maxCostUsdPerMonth: 0.02,
    },
  });
  const geminiModel = {
    provider: 'gemini',
    capabilities: {
      maxInputTokens: 180_000,
      maxOutputTokens: 65_536,
      supportsCaching: false,
      supportsEffort: false,
      supportsTools: true,
      cacheReadMultiplier: 0.25,
    },
    messages: { create: async () => ({ content: [], stop_reason: 'end_turn', usage: { input_tokens: 0, output_tokens: 0 } }) },
    beta: {
      messages: {
        stream: () => ({
          finalMessage: async () => ({
            model: 'gemini-3.8-flash',
            stop_reason: 'end_turn',
            content: [{ type: 'text', text: '{"summary":"ok","findings":[]}' }],
            usage: { input_tokens: 10_000, output_tokens: 1_000 },
          }),
        }),
      },
    },
  };

  // At 2026-12-31 rates: 10k * $0.75/1M ($0.0075) + 1k * $3.75/1M ($0.00375) = $0.01125 < $0.02 cap.
  const preClient = makePrClient();
  await runAiReview({
    options: {
      client: preClient,
      config: cfg,
      number: 41,
      repo: 'acme/repo',
      version: 'abcdef12',
      botLogin: 'github-actions[bot]',
      env: {},
      log: () => {},
      clock: () => beforeSwitch,
    },
    model: geminiModel,
  });
  assert.deepEqual(readAiCost(preClient.postedComments[0]), { month: '2026-12', usd: 0.01125, partial: false });

  // At 2027-01-01 rates: 10k * $1.50/1M ($0.015) + 1k * $7.50/1M ($0.0075) = $0.0225 >= $0.02 cap.
  const firstClient = makePrClient();
  await runAiReview({
    options: {
      client: firstClient,
      config: cfg,
      number: 42,
      repo: 'acme/repo',
      version: 'abcdef12',
      botLogin: 'github-actions[bot]',
      env: {},
      log: () => {},
      clock: () => atSwitch,
    },
    model: geminiModel,
  });
  const aiComment = firstClient.postedComments[0];
  assert.deepEqual(readAiCost(aiComment), { month: '2027-01', usd: 0.0225, partial: false });

  const nextClient = makePrClient({
    repoIssueCommentsImpl: async () => [
      { user: { type: 'Bot', login: 'github-actions[bot]' }, body: aiComment },
    ],
  });
  await triagePullRequest({
    client: nextClient,
    config: cfg,
    number: 43,
    repo: 'acme/repo',
    version: 'abcdef12',
    botLogin: 'github-actions[bot]',
    env: {},
    log: () => {},
    clock: () => atSwitch + 60_000,
    model: geminiModel,
  });
  assert.match(nextClient.postedComments[0], /monthly spending cap \(\$0\.02 \/ \$0\.02\) reached/);
});
