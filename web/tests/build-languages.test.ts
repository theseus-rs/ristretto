import assert from 'node:assert/strict';
import { test } from 'node:test';
import { fetchArtifactBytes, parseRetryAfterMs } from '../scripts/build-languages.mjs';

const ENTRY = {
  file: 'kotlin-scripting-jvm-host-2.4.10.jar',
  url: 'https://repo1.maven.org/maven2/org/jetbrains/kotlin/kotlin-scripting-jvm-host/2.4.10/kotlin-scripting-jvm-host-2.4.10.jar',
};

test('parseRetryAfterMs handles delta seconds, HTTP dates, and invalid values', () => {
  assert.equal(parseRetryAfterMs('5'), 5000);
  assert.equal(parseRetryAfterMs(' 0 '), 0);
  const now = Date.parse('Sun, 06 Dec 2026 22:11:55 GMT');
  assert.equal(parseRetryAfterMs('Sun, 06 Dec 2026 22:12:07 GMT', now), 12_000);
  assert.equal(parseRetryAfterMs('Sun, 06 Dec 2026 22:11:00 GMT', now), 0);
  assert.equal(parseRetryAfterMs('not-a-date', now), undefined);
  assert.equal(parseRetryAfterMs(null, now), undefined);
});

test('fetchArtifactBytes retries HTTP 429 honoring Retry-After and succeeds', async () => {
  const payload = Uint8Array.from([1, 2, 3, 4]);
  const delays: number[] = [];
  let calls = 0;
  const fetchImpl = async () => {
    calls++;
    if (calls === 1) {
      return new Response('rate limited', {
        status: 429,
        headers: { 'Retry-After': '3' },
      });
    }
    if (calls === 2) {
      return new Response('rate limited', { status: 429 });
    }
    return new Response(payload, { status: 200 });
  };

  const bytes = await fetchArtifactBytes(ENTRY, {
    maxAttempts: 4,
    baseDelayMs: 100,
    maxDelayMs: 10_000,
    fetchImpl,
    sleep: async (ms: number) => {
      delays.push(ms);
    },
    random: () => 0.5,
  });

  assert.equal(calls, 3);
  assert.deepEqual(Array.from(bytes), [1, 2, 3, 4]);
  assert.deepEqual(delays, [3000, 250]);
});

test('fetchArtifactBytes retries transient network errors and 503 responses', async () => {
  const delays: number[] = [];
  let calls = 0;
  const fetchImpl = async () => {
    calls++;
    if (calls === 1) throw new TypeError('fetch failed');
    if (calls === 2) return new Response('unavailable', { status: 503 });
    return new Response('ok', { status: 200 });
  };

  const bytes = await fetchArtifactBytes(ENTRY, {
    maxAttempts: 4,
    baseDelayMs: 200,
    maxDelayMs: 5000,
    fetchImpl,
    sleep: async (ms: number) => {
      delays.push(ms);
    },
    random: () => 0,
  });

  assert.equal(calls, 3);
  assert.equal(bytes.toString('utf8'), 'ok');
  assert.deepEqual(delays, [200, 400]);
});

test('fetchArtifactBytes fails immediately on non-retryable 404', async () => {
  let calls = 0;
  const delays: number[] = [];
  await assert.rejects(
    fetchArtifactBytes(ENTRY, {
      maxAttempts: 5,
      fetchImpl: async () => {
        calls++;
        return new Response('missing', { status: 404 });
      },
      sleep: async (ms: number) => {
        delays.push(ms);
      },
    }),
    /Could not download kotlin-scripting-jvm-host-2\.4\.10\.jar: 404/,
  );
  assert.equal(calls, 1);
  assert.deepEqual(delays, []);
});

test('fetchArtifactBytes throws final status after exhausting retries on 429', async () => {
  let calls = 0;
  const delays: number[] = [];
  await assert.rejects(
    fetchArtifactBytes(ENTRY, {
      maxAttempts: 3,
      baseDelayMs: 50,
      maxDelayMs: 1000,
      fetchImpl: async () => {
        calls++;
        return new Response('rate limited', {
          status: 429,
          headers: { 'Retry-After': '999' },
        });
      },
      sleep: async (ms: number) => {
        delays.push(ms);
      },
      random: () => 0,
    }),
    /Could not download kotlin-scripting-jvm-host-2\.4\.10\.jar: 429/,
  );
  assert.equal(calls, 3);
  assert.deepEqual(delays, [1000, 1000]);
});
