export function parseRetryAfterMs(value, now = Date.now()) {
  if (value === undefined || value === null || value === "") return null;
  const text = String(value).trim();
  if (/^\d+(?:\.\d+)?$/.test(text)) return Number(text) * 1000;
  const date = Date.parse(text);
  return Number.isNaN(date) ? null : Math.max(0, date - now);
}

export function admissionDelayMs(attempt, retryAfterMs = null, random = Math.random, { baseMs = 500, maxMs = 5000 } = {}) {
  if (Number.isFinite(retryAfterMs)) return Math.max(0, retryAfterMs);
  const bounded = Math.min(maxMs, baseMs * 2 ** attempt);
  return bounded * (0.75 + random() * 0.5);
}

export async function postWithAdmissionRetry(request, url, options, {
  maxAttempts = 8,
  budgetMs = 30_000,
  random = Math.random,
  sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  now = Date.now,
} = {}) {
  const deadline = now() + budgetMs;
  for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
    const response = await request.post(url, options);
    if (response.status() !== 429 || attempt + 1 === maxAttempts) return response;
    const retryAfterMs = parseRetryAfterMs(response.headers()["retry-after"], now());
    const delay = admissionDelayMs(attempt, retryAfterMs, random);
    if (now() + delay > deadline) return response;
    await sleep(delay);
  }
}
