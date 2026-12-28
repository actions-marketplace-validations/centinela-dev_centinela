/** Pure USD token-cost estimation shared by run-event contract producers and consumers. */

const DEFAULT_CACHE_READ_MULTIPLIERS = {
  'anthropic-wif': 0.1,
  anthropic: 0.1,
  openai: 0.5,
  gemini: 0.25,
  'github-models': 0.5,
};

/** USD per 1M tokens (input / output) aligned with the Centinela core pricing table. */
const MODEL_PRICING = [
  [/(?:fable|mythos)-5[-.]2/i, { in: 8, out: 40, cacheRead: 0.025 }],
  [/(?:fable|mythos)-5[-.]1/i, { in: 10, out: 50, cacheRead: 0.025 }],
  [/(?:fable|mythos)-5/i, { in: 10, out: 50, cacheRead: 0.1 }],
  [/opus-5[-.][56]/i, { in: 4, out: 20, cacheRead: 0.05 }],
  [/opus-4(?:[-.]1|-0|-20\d{6}|[@:]|$)|3-opus/i, { in: 15, out: 75, cacheRead: 0.1 }],
  [/opus/i, { in: 5, out: 25, cacheRead: 0.1 }],
  [/sonnet-5[-.][56]/i, { in: 2, out: 10, cacheRead: 0.05 }],
  [/sonnet-5/i, { in: 2, out: 10, cacheRead: 0.1 }],
  [/sonnet/i, { in: 3, out: 15, cacheRead: 0.1 }],
  [
    /haiku-5[-.]5/i,
    { in: 0.1, out: 0.5, cacheRead: 0.1, long: { over: 100_000, in: 0.5, out: 2.5 } },
  ],
  [/haiku/i, { in: 1, out: 5, cacheRead: 0.1 }],
  [
    /gpt-6[-.][12]-sol/i,
    { in: 2, out: 10, cacheRead: 0.05, long: { over: 272_000, in: 4, out: 15 } },
  ],
  [
    /gpt-6-sol/i,
    { in: 2, out: 10, cacheRead: 0.1, long: { over: 272_000, in: 4, out: 15 } },
  ],
  [
    /gpt-6[-.]1-terra/i,
    { in: 1, out: 5, cacheRead: 0.05, long: { over: 272_000, in: 2, out: 7.5 } },
  ],
  [
    /gpt-6-luna/i,
    { in: 0.1, out: 0.5, cacheRead: 0.1, long: { over: 272_000, in: 0.2, out: 0.75 } },
  ],
  [
    /gpt-5[-.]5-pro/i,
    { in: 30, out: 180, cacheRead: 1, long: { over: 272_000, in: 60, out: 270 } },
  ],
  [
    /gpt-5[-.](?:5|6-sol)/i,
    { in: 5, out: 30, cacheRead: 0.1, long: { over: 272_000, in: 10, out: 45 } },
  ],
  [/gpt-4\.1-mini/i, { in: 0.4, out: 1.6, cacheRead: 0.25 }],
  [/gpt-4\.1/i, { in: 2, out: 8, cacheRead: 0.25 }],
  [/gpt-4o-mini/i, { in: 0.15, out: 0.6, cacheRead: 0.5 }],
  [/gpt-5|gpt-4o/i, { in: 2.5, out: 10, cacheRead: 0.5 }],
  [
    /gemini-3[-.]8-flash/i,
    {
      in: 0.75,
      out: 3.75,
      cacheRead: 0.1,
      schedule: [{ effectiveFrom: Date.UTC(2027, 0, 1), in: 1.5, out: 7.5, cacheRead: 0.1 }],
    },
  ],
  [/gemini-4[-.]helium/i, { in: 1.5, out: 7.5, cacheRead: 0.1 }],
  [/gemini-3[-.]5-flash-lite/i, { in: 0.3, out: 2.5, cacheRead: 0.1 }],
  [/gemini.*flash-lite/i, { in: 0.1, out: 0.4, cacheRead: 0.25 }],
  [/gemini.*flash/i, { in: 0.3, out: 2.5, cacheRead: 0.25 }],
  [/gemini.*pro/i, { in: 1.25, out: 10, cacheRead: 0.25 }],
];

function resolvePricingTimestamp(now) {
  if (typeof now === 'number' && Number.isFinite(now)) return now;
  if (now instanceof Date && Number.isFinite(now.getTime())) return now.getTime();
  if (typeof now === 'string') {
    const parsed = Date.parse(now);
    if (Number.isFinite(parsed)) return parsed;
  }
  return Date.now();
}

function resolveScheduledRates(listed, at) {
  if (!Array.isArray(listed.schedule) || listed.schedule.length === 0) return listed;
  let active = listed;
  for (const entry of listed.schedule) {
    if (at >= entry.effectiveFrom) active = { ...active, ...entry };
  }
  return active;
}

export function estimateCostUsd({ model = '', usage = null, provider = null, now = Date.now() } = {}) {
  if (!usage) return null;
  const input = Number(usage.input ?? usage.input_tokens ?? 0) || 0;
  const output = Number(usage.output ?? usage.output_tokens ?? 0) || 0;
  const cacheRead = Number(usage.cacheRead ?? usage.cache_read_input_tokens ?? 0) || 0;
  const cacheWrite = Number(usage.cacheWrite ?? usage.cache_creation_input_tokens ?? 0) || 0;
  if (provider === 'github-models') {
    return { usd: 0, input, output, cacheRead, cacheWrite };
  }
  const listed = MODEL_PRICING.find(([re]) => re.test(String(model)))?.[1] ?? null;
  if (!listed) return { usd: null, input, output, cacheRead, cacheWrite };
  const scheduled = resolveScheduledRates(listed, resolvePricingTimestamp(now));
  const isLong = scheduled.long && input + cacheRead + cacheWrite > scheduled.long.over;
  const rates = isLong ? { ...scheduled, ...scheduled.long } : scheduled;
  const cacheReadMult =
    rates.cacheRead ?? DEFAULT_CACHE_READ_MULTIPLIERS[provider] ?? 0.1;
  const usd =
    (input * rates.in +
      cacheWrite * rates.in * 1.25 +
      cacheRead * rates.in * cacheReadMult +
      output * rates.out) /
    1_000_000;
  return { usd, input, output, cacheRead, cacheWrite };
}
