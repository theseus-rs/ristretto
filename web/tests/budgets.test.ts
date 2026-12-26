import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  DEFAULT_BUDGETS,
  evaluateLinearMemoryBudget,
  evaluateRuntimeBudgets,
} from '../scripts/check-budgets.mjs';

const MiB = 1024 * 1024;
const hashA = 'a'.repeat(64);
const hashB = 'b'.repeat(64);
const hashC = 'c'.repeat(64);
const hashD = 'd'.repeat(64);

function sampleManifest() {
  return {
    files: {
      'runner.core.wasm': {
        file: `${hashA.slice(0, 16)}-runner.core.wasm`,
        sha256: hashA,
        size: 18 * MiB,
      },
    },
    jdks: {
      '25': {
        version: '25.0.5.1.2',
        file: `${hashB.slice(0, 16)}-jdk-25.zip`,
        sha256: hashB,
        size: 52 * MiB,
      },
    },
    languages: {
      kotlin: {
        version: '2.4.10',
        javaVersion: 25,
        archives: [
          {
            file: `${hashC.slice(0, 16)}-kotlin.zip`,
            sha256: hashC,
            size: 60 * MiB,
          },
        ],
      },
    },
    apps: {
      jpc: {
        file: `${hashD.slice(0, 16)}-jpc.zip`,
        sha256: hashD,
        size: 12 * MiB,
      },
    },
  };
}

test('passes when WASM modules, archives, and frontend bundle are within budget', () => {
  const report = evaluateRuntimeBudgets(sampleManifest(), {
    frontendAssetsBytes: 2 * MiB,
  });
  assert.equal(report.ok, true);
  assert.deepEqual(report.violations, []);
  assert.equal(report.metrics.totalWasmBytes, 18 * MiB);
  assert.equal(report.metrics.frontendAssetsBytes, 2 * MiB);
});

test('emits warning when a WASM module is within 10% of budget and fails above budget', () => {
  const near = sampleManifest();
  near.files['runner.core.wasm'].size = Math.floor(DEFAULT_BUDGETS.maxWasmModuleBytes * 0.95);
  const nearReport = evaluateRuntimeBudgets(near);
  assert.equal(nearReport.ok, true);
  assert.equal(nearReport.warnings.length, 1);

  const over = sampleManifest();
  over.files['runner.core.wasm'].size = DEFAULT_BUDGETS.maxWasmModuleBytes + 1;
  const overReport = evaluateRuntimeBudgets(over);
  assert.equal(overReport.ok, false);
  assert.match(overReport.violations[0], /WASM module runner\.core\.wasm/);
});

test('flags oversized JDK, language, app, and frontend JS/CSS bundles', () => {
  const manifest = sampleManifest();
  manifest.jdks['25'].size = DEFAULT_BUDGETS.maxJdkArchiveBytes + 1024;
  manifest.languages.kotlin.archives[0].size = DEFAULT_BUDGETS.maxExtraArchiveBytes + 1024;
  manifest.apps.jpc.size = DEFAULT_BUDGETS.maxExtraArchiveBytes + 1024;

  const report = evaluateRuntimeBudgets(manifest, {
    frontendAssetsBytes: DEFAULT_BUDGETS.maxFrontendAssetsBytes + 1024,
  });
  assert.equal(report.ok, false);
  assert.equal(report.violations.length, 4);
});

test('validates wasm32 linear-memory budget bounds', () => {
  assert.equal(evaluateLinearMemoryBudget(512 * MiB).ok, true);
  assert.equal(evaluateLinearMemoryBudget(DEFAULT_BUDGETS.maxWasmLinearMemoryBytes + 1).ok, false);
  assert.equal(evaluateLinearMemoryBudget(-1).ok, false);
  assert.equal(evaluateLinearMemoryBudget(Number.NaN).ok, false);
});
