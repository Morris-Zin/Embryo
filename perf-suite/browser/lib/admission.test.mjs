import assert from "node:assert/strict";
import test from "node:test";
import { admissionDelayMs, parseRetryAfterMs, postWithAdmissionRetry } from "./admission.mjs";

function fakeResponse(status, headers = {}) {
  return {
    status: () => status,
    headers: () => headers,
  };
}

test("parseRetryAfterMs reads seconds and HTTP dates", () => {
  assert.equal(parseRetryAfterMs("2"), 2000);
  assert.equal(parseRetryAfterMs("0.5"), 500);
  const now = Date.parse("Wed, 16 Dec 2026 09:00:00 GMT");
  assert.equal(parseRetryAfterMs("Wed, 16 Dec 2026 09:00:03 GMT", now), 3000);
  assert.equal(parseRetryAfterMs("Wed, 16 Dec 2026 08:59:59 GMT", now), 0);
  assert.equal(parseRetryAfterMs("not a date", now), null);
  assert.equal(parseRetryAfterMs(undefined, now), null);
});

test("admissionDelayMs is jittered and bounded without a Retry-After", () => {
  assert.equal(admissionDelayMs(0, null, () => 0.5), 500);
  assert.equal(admissionDelayMs(1, null, () => 0.5), 1000);
  assert.equal(admissionDelayMs(8, null, () => 0.5), 5000);
  assert.equal(admissionDelayMs(0, null, () => 0), 375);
  assert.equal(admissionDelayMs(0, null, () => 0.999), 624.75);
});

test("postWithAdmissionRetry honors Retry-After then uses bounded backoff", async () => {
  const responses = [
    fakeResponse(429, { "retry-after": "2" }),
    fakeResponse(429),
    fakeResponse(200),
  ];
  const calls = [];
  const delays = [];
  const request = {
    post: async (url, options) => {
      calls.push([url, options]);
      return responses.shift();
    },
  };
  const result = await postWithAdmissionRetry(request, "http://example.test/login", { form: { usr: "u" } }, {
    random: () => 0.5,
    sleep: async (ms) => delays.push(ms),
  });
  assert.equal(result.status(), 200);
  assert.equal(calls.length, 3);
  assert.deepEqual(delays, [2000, 1000]);
});

test("postWithAdmissionRetry stops at its time budget", async () => {
  const responses = [fakeResponse(429, { "retry-after": "2" }), fakeResponse(200)];
  let calls = 0;
  const delays = [];
  const result = await postWithAdmissionRetry({
    post: async () => {
      calls += 1;
      return responses.shift();
    },
  }, "http://example.test/login", {}, {
    budgetMs: 900,
    sleep: async (ms) => delays.push(ms),
  });
  assert.equal(result.status(), 429);
  assert.equal(calls, 1);
  assert.deepEqual(delays, []);
});
