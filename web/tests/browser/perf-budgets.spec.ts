import { expect, test } from '@playwright/test';

const COLD_FIRST_RUN_BUDGET_MS = 180_000;
const WARM_RERUN_BUDGET_MS = 45_000;
const MAX_JS_HEAP_BYTES = 1_536 * 1024 * 1024;

test('playground cold and warm runs stay within latency and memory budgets', async ({ page }) => {
  test.setTimeout(300_000);
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  let wasmTransferBytes = 0;
  let archiveTransferBytes = 0;
  page.on('response', (response) => {
    const url = response.url();
    const len = Number(response.headers()['content-length'] ?? '0');
    if (Number.isFinite(len) && len > 0) {
      if (url.endsWith('.wasm')) wasmTransferBytes += len;
      else if (url.endsWith('.zip')) archiveTransferBytes += len;
    }
  });

  await page.goto('./');

  // 1. Cold run: includes downloading/instantiating WASM + JDK runtime and running Main.
  const coldStart = Date.now();
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Stop', exact: true })).toBeDisabled({
    timeout: COLD_FIRST_RUN_BUDGET_MS,
  });
  await expect(page.locator('#status')).toContainText('Finished successfully', { timeout: 5_000 });
  const coldElapsedMs = Date.now() - coldStart;
  expect(
    coldElapsedMs,
    `cold first execution took ${coldElapsedMs} ms (budget ${COLD_FIRST_RUN_BUDGET_MS} ms)`,
  ).toBeLessThanOrEqual(COLD_FIRST_RUN_BUDGET_MS);

  // 2. Warm re-run: worker and runtime archives are already live in memory.
  const warmStart = Date.now();
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Stop', exact: true })).toBeDisabled({
    timeout: WARM_RERUN_BUDGET_MS,
  });
  await expect(page.locator('#status')).toContainText('Finished successfully', { timeout: 5_000 });
  const warmElapsedMs = Date.now() - warmStart;
  expect(
    warmElapsedMs,
    `warm re-execution took ${warmElapsedMs} ms (budget ${WARM_RERUN_BUDGET_MS} ms)`,
  ).toBeLessThanOrEqual(WARM_RERUN_BUDGET_MS);

  // 3. Verify browser memory footprint remains bounded (Chromium exposes performance.memory).
  const heapUsed = await page.evaluate(() => {
    const perf = performance as Performance & { memory?: { usedJSHeapSize: number } };
    return perf.memory?.usedJSHeapSize ?? 0;
  });
  if (heapUsed > 0) {
    expect(heapUsed).toBeLessThanOrEqual(MAX_JS_HEAP_BYTES);
  }

  // Record observed transfer telemetry in test annotations for CI visibility.
  test.info().annotations.push({
    type: 'perf-budget',
    description:
      `cold=${coldElapsedMs}ms warm=${warmElapsedMs}ms ` +
      `wasmBytes=${wasmTransferBytes} archiveBytes=${archiveTransferBytes} heapBytes=${heapUsed}`,
  });
  expect(errors).toEqual([]);
});
