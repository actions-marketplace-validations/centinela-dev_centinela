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
