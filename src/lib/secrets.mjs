/**
 * Credential formats the `secret` rule reports. Where the issuer publishes no length, the pattern
 * asks for a minimum below the keys seen in use. A capture group holds the random part, which must
 * not look like a placeholder. Every pattern starts at a fixed prefix and never nests a quantifier,
 * so a scan stays linear on lines of any length.
 *
 * GitHub's supported patterns list most of these prefixes:
 * https://docs.github.com/en/code-security/secret-scanning/introduction/supported-secret-scanning-patterns
 */
const FORMATS = [
  { provider: 'AWS', pattern: /AKIA[0-9A-Z]{16}/g },
  { provider: 'GitHub', pattern: /gh[pousr]_[A-Za-z0-9]{36}/g },
  { provider: 'GitHub', pattern: /\bgithub_pat_([A-Za-z0-9]{22}_[A-Za-z0-9]{59})/g },
  { provider: 'Anthropic', pattern: /sk-ant-[\w-]{20,}/g },
  { provider: null, pattern: /-----BEGIN [A-Z ]*PRIVATE KEY-----/g },
  { provider: 'OpenAI', pattern: /\bsk-(?:proj|svcacct|admin)-([\w-]{40,})/g },
  // Keys without a project carry OpenAI's fixed marker in the middle.
  { provider: 'OpenAI', pattern: /\bsk-([A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20})/g },
  { provider: 'Google', pattern: /\bAIza([\w-]{35})(?![\w-])/g },
  // Auth keys, which Google AI Studio now issues for Gemini.
  { provider: 'Google', pattern: /\bAQ\.(Ab[\w-]{30,})/g },
  { provider: 'npm', pattern: /\bnpm_([A-Za-z0-9]{36})\b/g },
  { provider: 'Slack', pattern: /\b(?:xox[abeoprs]|xapp)-(\d[\w-]{20,})/g },
  {
    provider: 'Slack',
    pattern: /https:\/\/hooks\.slack\.com\/(?:services|workflows|triggers)\/([\w+/-]{40,})/g,
  },
  { provider: 'Stripe', pattern: /\b[rs]k_live_([A-Za-z0-9]{16,})/g },
  { provider: 'GitLab', pattern: /\bglpat-([\w-]{20,})/g },
  { provider: 'Hugging Face', pattern: /\bhf_([A-Za-z]{34})\b/g },
  {
    provider: 'Discord',
    pattern:
      /https:\/\/(?:ptb\.|canary\.)?discord(?:app)?\.com\/api\/(?:v\d{1,2}\/)?webhooks\/\d{17,20}\/([\w-]{60,})/g,
  },
];

const CLASSES = [/[a-z]/, /[A-Z]/, /\d/];

/** Whether a token body is filler such as `xxxx`, `YOUR_KEY_HERE` or `your-key-here`. */
function isPlaceholder(body) {
  return new Set(body).size < 8 || CLASSES.filter(pattern => pattern.test(body)).length < 2;
}

/**
 * The first credential on a line as `{ provider }`, or null. `provider` is null for a private key,
 * and the matched value is never returned, so no caller can print it.
 */
export function findSecret(text) {
  for (const { provider, pattern } of FORMATS) {
    for (const [, body] of text.matchAll(pattern)) {
      if (body === undefined || !isPlaceholder(body)) return { provider };
    }
  }
  return null;
}
