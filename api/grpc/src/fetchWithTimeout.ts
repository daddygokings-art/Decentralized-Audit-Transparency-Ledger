export const DEFAULT_FETCH_TIMEOUT_MS = Number(process.env.GRPC_FETCH_TIMEOUT_MS ?? 10000);

export class FetchTimeoutError extends Error {
  constructor(url: string, timeoutMs: number) {
    super(`ledger API request timed out after ${timeoutMs}ms: ${url}`);
    this.name = "FetchTimeoutError";
  }
}

export interface FetchWithTimeoutOptions {
  timeoutMs?: number;
  signal?: AbortSignal;
}

/** fetch with an AbortController timeout and optional caller-supplied AbortSignal. */
export async function fetchWithTimeout(
  url: string,
  init: RequestInit = {},
  options: FetchWithTimeoutOptions = {},
): Promise<Response> {
  const timeoutMs = options.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS;
  const controller = new AbortController();
  let timedOut = false;
  const onCallerAbort = (): void => controller.abort();
  if (options.signal?.aborted) controller.abort();
  else options.signal?.addEventListener("abort", onCallerAbort, { once: true });
  const timer = setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, timeoutMs);
  try {
    return await fetch(url, { ...init, signal: controller.signal });
  } catch (err) {
    if (timedOut) throw new FetchTimeoutError(url, timeoutMs);
    throw err;
  } finally {
    clearTimeout(timer);
    options.signal?.removeEventListener("abort", onCallerAbort);
  }
}
