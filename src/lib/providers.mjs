/**
 * Zero-dependency HTTP LLM providers (`anthropic`, `openai`, `gemini`, `github-models`) plus
 * per-provider capability profiles and token-cost estimation. Portable across Actions, CLI, and
 * Cloudflare Workers (no runner globals or uninjected I/O).
 */

const ANTHROPIC_API = 'https://api.anthropic.com/v1';
const OPENAI_API = 'https://api.openai.com/v1';
const GITHUB_MODELS_API = 'https://models.github.ai/inference';
const GEMINI_API = 'https://generativelanguage.googleapis.com/v1beta';
const REQUEST_TIMEOUT_MS = 8 * 60_000;
/** What OpenAI recommends reserving for reasoning, and what fits in REQUEST_TIMEOUT_MS unstreamed. */
const REASONING_OUTPUT_TOKENS = 25_000;
/** Models whose pages list `none` and `low`, and that reason at `medium` unless told otherwise. */
const ACCEPTS_NO_EFFORT =
  /^(?:[\w.-]+\/)?gpt-(?:5\.5|5\.6-(?:sol|terra|luna)|6-(?:sol|luna))(?:-\d{4}-\d{2}-\d{2})?$/i;
const ACCEPTS_LOW_EFFORT =
  /^(?:[\w.-]+\/)?gpt-(?:5\.5|5\.6-(?:sol|terra|luna)|6-(?:sol|luna)|6\.1-(?:sol|terra))(?:-\d{4}-\d{2}-\d{2})?$/i;
/** Synthetic id prefix for Gemini tool calls that arrive without one. */
const GEMINI_CALL_PREFIX = 'gemini-call-';

export const PROVIDER_CAPABILITIES = {
  'anthropic-wif': {
    maxInputTokens: 180_000,
    supportsCaching: true,
    supportsEffort: true,
    supportsTools: true,
    cacheReadMultiplier: 0.1,
    defaultModel: 'claude-opus-5-5',
    defaultFastModel: 'claude-sonnet-5-5',
  },
  anthropic: {
    maxInputTokens: 180_000,
    supportsCaching: true,
    supportsEffort: true,
    supportsTools: true,
    cacheReadMultiplier: 0.1,
    defaultModel: 'claude-opus-5-5',
    defaultFastModel: 'claude-sonnet-5-5',
  },
  openai: {
    maxInputTokens: 120_000,
    maxOutputTokens: 16_384,
    supportsCaching: false,
    supportsEffort: false,
    supportsTools: true,
    cacheReadMultiplier: 0.5,
    defaultModel: 'gpt-6.2-sol',
    defaultFastModel: 'gpt-6-luna',
  },
  gemini: {
    maxInputTokens: 180_000,
    maxOutputTokens: 65_536,
    supportsCaching: false,
    supportsEffort: false,
    supportsTools: true,
    cacheReadMultiplier: 0.25,
    defaultModel: 'gemini-3.8-flash',
    defaultFastModel: 'gemini-3.5-flash-lite',
  },
  'github-models': {
    maxInputTokens: 7_000,
    maxOutputTokens: 16_384,
    supportsCaching: false,
    supportsEffort: false,
    supportsTools: false,
    cacheReadMultiplier: 0.5,
    defaultModel: 'openai/gpt-4.1-mini',
    defaultFastModel: 'openai/gpt-4.1-mini',
  },
};

/** USD per 1M tokens (input / output); used for operator telemetry and USD spending caps. */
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
  // Gemini 4 cache-write billing starts 2027-01-12; revisit once final write rates publish.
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
    rates.cacheRead ?? (provider ? providerCapabilities(provider).cacheReadMultiplier : 0.1);
  const usd =
    (input * rates.in +
      cacheWrite * rates.in * 1.25 +
      cacheRead * rates.in * cacheReadMult +
      output * rates.out) /
    1_000_000;
  return { usd, input, output, cacheRead, cacheWrite };
}

export const AI_PROVIDERS = ['auto', 'anthropic', 'openai', 'gemini', 'github-models'];

const envProvider = env => String(env.CENTINELA_AI_PROVIDER ?? '').trim().toLowerCase();

/** The CENTINELA_AI_PROVIDER value when it is set but not a known provider, else null. */
export function invalidProviderSetting(env = {}) {
  const value = envProvider(env);
  return value && !AI_PROVIDERS.includes(value) ? env.CENTINELA_AI_PROVIDER : null;
}

export function resolveProvider(env = {}, config = {}) {
  const pinned = config?.ai?.provider && config.ai.provider !== 'auto' ? config.ai.provider : null;
  // An unknown pin resolves to null below, so diffs never reach a provider nobody chose.
  const configured = pinned ?? (envProvider(env) || 'auto');
  const hasWif = Boolean(
    env.ANTHROPIC_FEDERATION_RULE_ID &&
      env.ANTHROPIC_ORGANIZATION_ID &&
      (env.ACTIONS_ID_TOKEN_REQUEST_URL ||
        env.ANTHROPIC_IDENTITY_TOKEN ||
        env.ANTHROPIC_IDENTITY_TOKEN_FILE)
  );
  if (configured && configured !== 'auto') {
    if (configured === 'anthropic') {
      return hasWif ? 'anthropic-wif' : env.ANTHROPIC_API_KEY ? 'anthropic' : null;
    }
    if (configured === 'openai') return env.OPENAI_API_KEY ? 'openai' : null;
    if (configured === 'gemini') return env.GEMINI_API_KEY ? 'gemini' : null;
    if (configured === 'github-models') return env.GITHUB_MODELS_TOKEN ? 'github-models' : null;
    return null;
  }
  if (hasWif) return 'anthropic-wif';
  if (env.ANTHROPIC_API_KEY) return 'anthropic';
  if (env.GEMINI_API_KEY) return 'gemini';
  if (env.OPENAI_API_KEY) return 'openai';
  if (env.GITHUB_MODELS_TOKEN) return 'github-models';
  return null;
}

export function providerCapabilities(provider) {
  return PROVIDER_CAPABILITIES[provider] ?? PROVIDER_CAPABILITIES.anthropic;
}

function matchesProviderModel(name, provider) {
  if (!provider || provider === 'anthropic' || provider === 'anthropic-wif') {
    return /^claude-/i.test(name);
  }
  if (provider === 'gemini') return /^gemini-/i.test(name);
  if (provider === 'github-models') return /^[^/\s]+\/[^/\s]+$/.test(name);
  if (provider === 'openai') return !/^(?:claude-|gemini-)/i.test(name);
  return true;
}

/** Resolves a model name for the active provider, remapping foreign prefixes while preserving tier. */
export function resolveModelForProvider(requested, { provider, tier = null } = {}) {
  const caps = providerCapabilities(provider);
  const name = String(requested ?? '').trim();
  const inferredTier =
    tier ?? (/sonnet|haiku|mini|flash|nano|lite|luna/i.test(name) ? 'fast' : 'deep');
  const fallback = inferredTier === 'fast' ? caps.defaultFastModel : caps.defaultModel;
  if (!name) return fallback;
  if (!provider) return name;
  return matchesProviderModel(name, provider) ? name : fallback;
}

/** GPT-5.6 and later reason and bill cache writes on their own. */
export function isGpt56OrLater(model = '') {
  const match = /gpt-(\d+)(?:\.(\d+))?/i.exec(String(model));
  if (!match) return false;
  const [major, minor] = [Number(match[1]), Number(match[2] ?? 0)];
  return major > 5 || (major === 5 && minor >= 6);
}

/** The output limit sent for a call without tools that asks for `requested` tokens. */
export function outputTokenLimit({ provider, model, requested, openAiHost = false }) {
  if (openAiHost && isGpt56OrLater(model)) return REASONING_OUTPUT_TOKENS;
  return Math.min(requested, providerCapabilities(provider).maxOutputTokens ?? Infinity);
}

/** Whether OpenAI serves this model's tool calls only through the Responses API. */
export function lacksChatTools({ model, openAiHost = false }) {
  return openAiHost && isGpt56OrLater(model) && !ACCEPTS_NO_EFFORT.test(model);
}

/** OpenAI itself, regional hosts included; compatible servers may have lower output limits. */
function isOpenAiUrl(baseUrl) {
  try {
    const { protocol, hostname } = new URL(baseUrl);
    return protocol === 'https:' && /(?:^|\.)api\.openai\.com$/.test(hostname);
  } catch {
    return false;
  }
}

function flattenText(value) {
  if (typeof value === 'string') return value;
  if (!Array.isArray(value)) return '';
  return value
    .filter(b => b && b.type === 'text' && typeof b.text === 'string')
    .map(b => b.text)
    .join('\n\n');
}

const GEMINI_SCHEMA_KEYS = new Set([
  'type',
  'format',
  'description',
  'nullable',
  'enum',
  'items',
  'properties',
  'required',
  'minimum',
  'maximum',
  'minItems',
  'maxItems',
]);

/** Sanitizes a JSON Schema to Gemini's OpenAPI Schema subset, rewriting nullable unions. */
export function sanitizeGeminiSchema(schema) {
  if (!schema || typeof schema !== 'object') return schema;
  if (Array.isArray(schema)) return schema.map(sanitizeGeminiSchema);
  const out = {};
  for (const [key, value] of Object.entries(schema)) {
    if (!GEMINI_SCHEMA_KEYS.has(key)) continue;
    if (key === 'type' && Array.isArray(value)) {
      const nonNull = value.filter(t => t !== 'null');
      out.type = nonNull[0] ?? 'string';
      if (value.includes('null')) out.nullable = true;
      continue;
    }
    if (key === 'properties' && value && typeof value === 'object') {
      out.properties = Object.fromEntries(
        Object.entries(value).map(([k, v]) => [k, sanitizeGeminiSchema(v)])
      );
      continue;
    }
    out[key] = sanitizeGeminiSchema(value);
  }
  return out;
}

/** Ensures OpenAI strict `json_schema` compatibility (additionalProperties: false, complete required). */
export function sanitizeOpenAiStrictSchema(schema) {
  if (!schema || typeof schema !== 'object') return schema;
  if (Array.isArray(schema)) return schema.map(sanitizeOpenAiStrictSchema);
  const out = { ...schema };
  if (out.type === 'object' && out.properties && typeof out.properties === 'object') {
    const reqSet = new Set(Array.isArray(out.required) ? out.required : []);
    const props = {};
    for (const [k, v] of Object.entries(out.properties)) {
      const child = sanitizeOpenAiStrictSchema(v);
      if (!reqSet.has(k) && child && typeof child === 'object' && typeof child.type === 'string') {
        props[k] = { ...child, type: [child.type, 'null'] };
      } else {
        props[k] = child;
      }
    }
    out.properties = props;
    out.required = Object.keys(props);
    out.additionalProperties = false;
  } else if (out.items) {
    out.items = sanitizeOpenAiStrictSchema(out.items);
  }
  return out;
}

/** Parses an Anthropic SSE response stream into a final Anthropic message object. */
export async function parseAnthropicSse(response) {
  const reader = response.body?.getReader?.();
  if (!reader) return response.json();
  const decoder = new TextDecoder();
  let buffer = '';
  let model = '';
  let stop_reason = 'end_turn';
  const usage = {
    input_tokens: 0,
    output_tokens: 0,
    cache_read_input_tokens: 0,
    cache_creation_input_tokens: 0,
  };
  const blocks = new Map();

  const handleEvent = raw => {
    const dataLines = raw
      .split(/\r?\n/)
      .filter(line => line.startsWith('data:'))
      .map(line => line.slice(5).trimStart());
    if (!dataLines.length) return;
    const payload = dataLines.join('\n');
    if (payload === '[DONE]') return;
    let evt;
    try {
      evt = JSON.parse(payload);
    } catch {
      return;
    }
    if (evt.type === 'error') {
      throw new Error(`centinela: Anthropic stream error: ${evt.error?.message ?? payload}`);
    }
    if (evt.type === 'message_start' && evt.message) {
      model = evt.message.model ?? model;
      const u = evt.message.usage ?? {};
      usage.input_tokens = u.input_tokens ?? usage.input_tokens;
      usage.output_tokens = u.output_tokens ?? usage.output_tokens;
      usage.cache_read_input_tokens = u.cache_read_input_tokens ?? usage.cache_read_input_tokens;
      usage.cache_creation_input_tokens =
        u.cache_creation_input_tokens ?? usage.cache_creation_input_tokens;
    } else if (evt.type === 'content_block_start' && evt.content_block) {
      const b = { ...evt.content_block };
      if (b.type === 'tool_use') b._json = '';
      blocks.set(evt.index, b);
    } else if (evt.type === 'content_block_delta' && evt.delta) {
      const b = blocks.get(evt.index);
      if (!b) return;
      if (evt.delta.type === 'text_delta' && typeof evt.delta.text === 'string') {
        b.text = `${b.text ?? ''}${evt.delta.text}`;
      } else if (evt.delta.type === 'input_json_delta' && typeof evt.delta.partial_json === 'string') {
        b._json = `${b._json ?? ''}${evt.delta.partial_json}`;
      }
    } else if (evt.type === 'message_delta') {
      if (evt.delta?.stop_reason) stop_reason = evt.delta.stop_reason;
      if (evt.usage?.output_tokens !== undefined) usage.output_tokens = evt.usage.output_tokens;
    }
  };

  while (true) {
    const { value, done } = await reader.read();
    if (value) buffer += decoder.decode(value, { stream: !done });
    const parts = buffer.split(/\r?\n\r?\n/);
    buffer = done ? '' : (parts.pop() ?? '');
    for (const part of parts) handleEvent(part);
    if (done) {
      if (buffer.trim()) handleEvent(buffer);
      break;
    }
  }

  const content = [...blocks.entries()]
    .sort(([a], [b]) => a - b)
    .map(([, b]) => {
      if (b.type === 'tool_use') {
        let input = b.input ?? {};
        if (b._json) {
          try {
            input = JSON.parse(b._json);
          } catch {
            input = {};
          }
        }
        return { type: 'tool_use', id: b.id, name: b.name, input };
      }
      return b;
    });
  return { model, stop_reason, content, usage };
}

/** Zero-SDK Anthropic HTTP adapter using `x-api-key` header and real SSE streaming. */
export function createAnthropicFetchModel({ apiKey, baseUrl = ANTHROPIC_API, fetchImpl = fetch }) {
  const headers = (betas = []) => ({
    'x-api-key': apiKey,
    'anthropic-version': '2023-06-01',
    'content-type': 'application/json',
    ...(betas.length ? { 'anthropic-beta': betas.join(',') } : {}),
  });

  async function post(endpoint, body, { betas = [], stream = false } = {}) {
    const response = await fetchImpl(`${baseUrl.replace(/\/+$/, '')}${endpoint}`, {
      method: 'POST',
      headers: headers(betas),
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    if (!response.ok) {
      throw new Error(`centinela: Anthropic API ${endpoint} failed with ${response.status}: ${await response.text()}`);
    }
    return stream ? parseAnthropicSse(response) : response.json();
  }

  const create = async params => {
    const { betas = [], fallbacks: _fallbacks, ...payload } = params;
    return post('/messages', payload, { betas, stream: false });
  };

  return {
    provider: 'anthropic',
    capabilities: providerCapabilities('anthropic'),
    messages: {
      create,
      countTokens: async params => {
        const { model, system, messages } = params;
        return post('/messages/count_tokens', { model, system, messages });
      },
    },
    beta: {
      messages: {
        stream: params => ({
          finalMessage: () => {
            const { betas = [], fallbacks: _fallbacks, ...payload } = params;
            return post('/messages', { ...payload, stream: true }, { betas, stream: true });
          },
        }),
      },
    },
  };
}

/** Zero-SDK OpenAI-compatible HTTP adapter (OpenAI, OpenRouter, Ollama, GitHub Models). */
export function createOpenAiFetchModel({
  apiKey,
  baseUrl = OPENAI_API,
  provider = 'openai',
  fetchImpl = fetch,
}) {
  const endpoint = `${baseUrl.replace(/\/+$/, '')}/chat/completions`;
  const caps = {
    ...providerCapabilities(provider),
    openAiHost: provider === 'openai' && isOpenAiUrl(baseUrl),
  };

  function toOpenAiMessages(system, messages = []) {
    const out = [];
    const sysText = flattenText(system);
    if (sysText) out.push({ role: 'system', content: sysText });
    for (const msg of messages) {
      if (typeof msg.content === 'string') {
        out.push({ role: msg.role, content: msg.content });
        continue;
      }
      if (!Array.isArray(msg.content)) continue;
      if (msg.role === 'assistant') {
        const text = flattenText(msg.content) || null;
        const toolCalls = msg.content
          .filter(b => b.type === 'tool_use')
          .map(b => ({
            id: b.id,
            type: 'function',
            function: { name: b.name, arguments: JSON.stringify(b.input ?? {}) },
          }));
        out.push({
          role: 'assistant',
          content: text,
          ...(toolCalls.length ? { tool_calls: toolCalls } : {}),
        });
      } else {
        const toolResults = msg.content.filter(b => b.type === 'tool_result');
        if (toolResults.length) {
          for (const tr of toolResults) {
            out.push({
              role: 'tool',
              tool_call_id: tr.tool_use_id,
              content: typeof tr.content === 'string' ? tr.content : JSON.stringify(tr.content ?? ''),
            });
          }
        } else {
          out.push({ role: msg.role, content: flattenText(msg.content) });
        }
      }
    }
    return out;
  }

  async function create(params) {
    const model = resolveModelForProvider(params.model, { provider });
    const hasTools = Boolean(params.tools?.length && caps.supportsTools);
    const body = {
      model,
      messages: toOpenAiMessages(params.system, params.messages),
      max_completion_tokens: outputTokenLimit({
        provider,
        model,
        requested: params.max_tokens ?? 4096,
        openAiHost: caps.openAiHost && !hasTools,
      }),
    };
    if (hasTools) {
      body.tools = params.tools.map(t => ({
        type: 'function',
        function: { name: t.name, description: t.description, parameters: t.input_schema },
      }));
    }
    if (provider === 'openai') {
      if (hasTools) {
        // Over chat completions these models reject tools at any other effort.
        if (ACCEPTS_NO_EFFORT.test(model)) body.reasoning_effort = 'none';
      } else if (params.output_config?.effort === 'low' && ACCEPTS_LOW_EFFORT.test(model)) {
        body.reasoning_effort = 'low';
      }
    }
    const schema = params.output_config?.format?.schema;
    if (schema) {
      body.response_format = {
        type: 'json_schema',
        json_schema: {
          name: 'centinela_output',
          strict: true,
          schema: sanitizeOpenAiStrictSchema(schema),
        },
      };
    }

    const response = await fetchImpl(endpoint, {
      method: 'POST',
      headers: {
        authorization: `Bearer ${apiKey}`,
        'content-type': 'application/json',
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    if (!response.ok) {
      throw new Error(`centinela: ${provider} API failed with ${response.status}: ${await response.text()}`);
    }
    const data = await response.json();
    const choice = data.choices?.[0];
    const message = choice?.message ?? {};
    const content = [];
    if (typeof message.content === 'string' && message.content) {
      content.push({ type: 'text', text: message.content });
    }
    for (const tc of message.tool_calls ?? []) {
      let input = {};
      try {
        input = JSON.parse(tc.function?.arguments ?? '{}');
      } catch {
        input = {};
      }
      content.push({
        type: 'tool_use',
        id: tc.id,
        name: tc.function?.name,
        input,
      });
    }
    const hasRefusal = typeof message.refusal === 'string' && message.refusal.length > 0;
    const stopMap = {
      tool_calls: 'tool_use',
      length: 'max_tokens',
      content_filter: 'refusal',
    };
    const promptTokens = data.usage?.prompt_tokens ?? 0;
    const cachedTokens = data.usage?.prompt_tokens_details?.cached_tokens ?? 0;
    const writtenTokens = data.usage?.prompt_tokens_details?.cache_write_tokens ?? 0;
    return {
      model: data.model ?? model,
      stop_reason: hasRefusal ? 'refusal' : (stopMap[choice?.finish_reason] ?? 'end_turn'),
      content,
      usage: {
        input_tokens: Math.max(0, promptTokens - cachedTokens - writtenTokens),
        output_tokens: data.usage?.completion_tokens ?? 0,
        cache_read_input_tokens: cachedTokens,
        cache_creation_input_tokens: writtenTokens,
      },
    };
  }

  return {
    provider,
    capabilities: caps,
    messages: { create },
    beta: {
      messages: {
        stream: params => ({ finalMessage: () => create(params) }),
      },
    },
  };
}

const GEMINI_REFUSAL_REASONS = new Set([
  'SAFETY',
  'RECITATION',
  'PROHIBITED_CONTENT',
  'BLOCKLIST',
  'SPII',
]);

/** The id Gemini gave a call, if any: it must come back with the call and its result. */
const geminiCallId = id => (id && !String(id).startsWith(GEMINI_CALL_PREFIX) ? { id } : {});

/** Zero-SDK Gemini REST adapter using `x-goog-api-key` header only (never URL query strings). */
export function createGeminiFetchModel({ apiKey, baseUrl = GEMINI_API, fetchImpl = fetch }) {
  const caps = providerCapabilities('gemini');

  function toGeminiContents(messages = []) {
    const toolNames = new Map();
    const contents = [];
    for (const msg of messages) {
      const role = msg.role === 'assistant' ? 'model' : 'user';
      if (typeof msg.content === 'string') {
        contents.push({ role, parts: [{ text: msg.content }] });
        continue;
      }
      if (!Array.isArray(msg.content)) continue;
      const parts = [];
      for (const block of msg.content) {
        if (block.type === 'text' && block.text) parts.push({ text: block.text });
        else if (block.type === 'tool_use') {
          if (block.id && block.name) toolNames.set(block.id, block.name);
          parts.push({
            functionCall: { ...geminiCallId(block.id), name: block.name, args: block.input ?? {} },
            ...(block.thoughtSignature ? { thoughtSignature: block.thoughtSignature } : {}),
          });
        } else if (block.type === 'tool_result') {
          parts.push({
            functionResponse: {
              ...geminiCallId(block.tool_use_id),
              name: block.name || toolNames.get(block.tool_use_id) || 'tool',
              response: {
                output: typeof block.content === 'string' ? block.content : JSON.stringify(block.content ?? ''),
              },
            },
          });
        }
      }
      if (parts.length) contents.push({ role, parts });
    }
    return contents;
  }

  async function create(params) {
    const model = resolveModelForProvider(params.model, { provider: 'gemini' });
    const endpoint = `${baseUrl.replace(/\/+$/, '')}/models/${encodeURIComponent(model)}:generateContent`;
    const sysText = flattenText(params.system);
    const generationConfig = {
      maxOutputTokens: Math.min(params.max_tokens ?? 8192, caps.maxOutputTokens),
    };
    const schema = params.output_config?.format?.schema;
    if (schema) {
      generationConfig.responseMimeType = 'application/json';
      generationConfig.responseSchema = sanitizeGeminiSchema(schema);
    }
    const body = {
      ...(sysText ? { systemInstruction: { parts: [{ text: sysText }] } } : {}),
      contents: toGeminiContents(params.messages),
      generationConfig,
    };
    if (params.tools?.length) {
      body.tools = [
        {
          functionDeclarations: params.tools.map(t => ({
            name: t.name,
            description: t.description,
            parameters: sanitizeGeminiSchema(t.input_schema),
          })),
        },
      ];
    }

    const response = await fetchImpl(endpoint, {
      method: 'POST',
      headers: {
        'x-goog-api-key': apiKey,
        'content-type': 'application/json',
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    if (!response.ok) {
      throw new Error(`centinela: Gemini API failed with ${response.status}: ${await response.text()}`);
    }
    const data = await response.json();
    const candidate = data.candidates?.[0];
    const parts = candidate?.content?.parts ?? [];
    const content = [];
    let toolIdx = 0;
    for (const part of parts) {
      if (part.thought === true) continue;
      if (typeof part.text === 'string' && part.text) {
        content.push({ type: 'text', text: part.text });
      } else if (part.functionCall) {
        content.push({
          type: 'tool_use',
          id: part.functionCall.id || `${GEMINI_CALL_PREFIX}${++toolIdx}`,
          name: part.functionCall.name,
          input: part.functionCall.args ?? {},
          ...(part.thoughtSignature ? { thoughtSignature: part.thoughtSignature } : {}),
        });
      }
    }
    const hasTools = content.some(b => b.type === 'tool_use');
    const finish = candidate?.finishReason;
    const blocked = Boolean(data.promptFeedback?.blockReason) || GEMINI_REFUSAL_REASONS.has(finish);
    const stop_reason = hasTools
      ? 'tool_use'
      : blocked
        ? 'refusal'
        : finish === 'MAX_TOKENS'
          ? 'max_tokens'
          : 'end_turn';
    const promptTokens = data.usageMetadata?.promptTokenCount ?? 0;
    const cachedTokens = data.usageMetadata?.cachedContentTokenCount ?? 0;
    const thoughtsTokens = data.usageMetadata?.thoughtsTokenCount ?? 0;
    return {
      model,
      stop_reason,
      content,
      usage: {
        input_tokens: Math.max(0, promptTokens - cachedTokens),
        output_tokens: (data.usageMetadata?.candidatesTokenCount ?? 0) + thoughtsTokens,
        cache_read_input_tokens: cachedTokens,
        cache_creation_input_tokens: 0,
      },
    };
  }

  return {
    provider: 'gemini',
    capabilities: caps,
    messages: { create },
    beta: {
      messages: {
        stream: params => ({ finalMessage: () => create(params) }),
      },
    },
  };
}

/** Instantiates a zero-SDK HTTP provider model (`anthropic`, `openai`, `gemini`, or `github-models`). */
export function createFetchProvider({ provider, env = {}, fetchImpl = fetch }) {
  if (provider === 'anthropic') {
    return createAnthropicFetchModel({
      apiKey: env.ANTHROPIC_API_KEY,
      baseUrl: env.ANTHROPIC_BASE_URL || ANTHROPIC_API,
      fetchImpl,
    });
  }
  if (provider === 'openai') {
    return createOpenAiFetchModel({
      apiKey: env.OPENAI_API_KEY,
      baseUrl: env.OPENAI_BASE_URL || OPENAI_API,
      provider: 'openai',
      fetchImpl,
    });
  }
  if (provider === 'github-models') {
    return createOpenAiFetchModel({
      apiKey: env.GITHUB_MODELS_TOKEN,
      baseUrl: env.GITHUB_MODELS_BASE_URL || GITHUB_MODELS_API,
      provider: 'github-models',
      fetchImpl,
    });
  }
  if (provider === 'gemini') {
    return createGeminiFetchModel({
      apiKey: env.GEMINI_API_KEY,
      baseUrl: env.GEMINI_BASE_URL || GEMINI_API,
      fetchImpl,
    });
  }
  throw new Error(`centinela: unsupported AI provider "${provider}"`);
}
