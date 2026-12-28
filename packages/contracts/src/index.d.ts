export declare const RUN_EVENT_SCHEMA: 1;
export declare const RUN_EVENT_PHASES: readonly ['triage', 'ai-review', 'ai-triage'];
export declare const RUN_EVENT_KINDS: readonly ['pr', 'issue'];
export declare const RUN_EVENT_OUTCOMES: readonly ['ok', 'too-large', 'refusal', 'truncated', 'unreadable'];
export declare const RUN_EVENT_SEVERITIES: readonly ['blocking', 'maintainer', 'suggestion'];
export declare const RUN_EVENT_STATUSES: readonly [
  'waiting-on-author',
  'needs-maintainer',
  'ready-for-maintainer',
  'needs-info',
];

export type RunEventPhase = (typeof RUN_EVENT_PHASES)[number];
export type RunEventKind = (typeof RUN_EVENT_KINDS)[number];
export type RunEventOutcome = (typeof RUN_EVENT_OUTCOMES)[number];
export type RunEventSeverity = (typeof RUN_EVENT_SEVERITIES)[number];
export type RunEventStatus = (typeof RUN_EVENT_STATUSES)[number];

export interface UsageSummary {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  usd: number | null;
  models: string[];
  provider: string | null;
}

export interface RunEventFinding {
  id: string;
  severity: RunEventSeverity;
  fingerprint: string;
  new: boolean;
}

export interface RunEvent {
  schema: 1;
  phase: RunEventPhase;
  kind: RunEventKind;
  at: string;
  durationMs: number;
  repository: { id: number; ownerId: number } | null;
  number: number;
  headSha: string | null;
  defaultBranch: boolean | null;
  engine: { version: string | null; rules: string | null };
  author: { firstTime: boolean; bot: boolean; maintainer: boolean };
  language: string | null;
  mode: string | null;
  profile: string | null;
  state: 'success' | 'failure' | 'pending' | null;
  outcome: RunEventOutcome;
  approved: boolean;
  status: RunEventStatus[];
  counts: {
    blocking: number;
    maintainer: number;
    suggestion: number;
    new: number;
    resolved: number;
  };
  findings: RunEventFinding[];
  size: { label: string; lines: number } | null;
  usage: UsageSummary | null;
}

export interface ValidationResult {
  valid: boolean;
  errors: string[];
}

export declare function estimateCostUsd(params?: {
  model?: string;
  usage?: Record<string, number> | null;
  provider?: string | null;
  now?: number | Date | string;
}): {
  usd: number | null;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
} | null;

export declare function summarizeUsage(
  calls?: Array<{ model?: string; provider?: string; usage?: Record<string, number> }>,
  options?: { now?: number | Date | string },
): UsageSummary | null;

export declare function buildRunEvent(input: Record<string, unknown>): RunEvent;
export declare function validateRunEvent(event: unknown): ValidationResult;
export declare const centinelaSchema: Record<string, unknown>;
export declare const runEventSchema: Record<string, unknown>;
