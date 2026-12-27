/**
 * Verifies WebAssembly binary, runtime archive, and frontend bundle size budgets.
 *
 * Usage:
 *   node scripts/check-budgets.mjs [--manifest <path>] [--dist <path>] [--json <path>]
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { collectManifestAssets } from './manifest-assets.mjs';

const MiB = 1024 * 1024;

export const DEFAULT_BUDGETS = Object.freeze({
  /** Maximum raw byte size of any single transpiled `.wasm` core module. */
  maxWasmModuleBytes: 35 * MiB,
  /** Maximum combined raw byte size of all `.wasm` core modules in the runtime manifest. */
  maxTotalWasmBytes: 45 * MiB,
  /** Maximum size of any single JDK runtime archive (below GitHub Pages 100 MiB hard cap). */
  maxJdkArchiveBytes: 90 * MiB,
  /** Maximum size of any single language or desktop app archive. */
  maxExtraArchiveBytes: 90 * MiB,
  /** Maximum combined JS/CSS bundle size emitted under `dist/assets/` (excluding runtime blobs). */
  maxFrontendAssetsBytes: 6 * MiB,
  /** Maximum permitted peak wasm32 linear-memory footprint during smoke/browser execution. */
  maxWasmLinearMemoryBytes: 2048 * MiB,
});

function walkDirBytes(dir) {
  if (!existsSync(dir)) return 0;
  let total = 0;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      total += walkDirBytes(full);
    } else if (entry.isFile()) {
      total += statSync(full).size;
    }
  }
  return total;
}

/**
 * Evaluate runtime manifest and dist bundle sizes against configured budgets.
 * Returns a structured report with `ok`, `metrics`, `violations`, and `warnings`.
 */
export function evaluateRuntimeBudgets(
  manifest,
  { frontendAssetsBytes = 0, budgets = DEFAULT_BUDGETS } = {},
) {
  const limits = { ...DEFAULT_BUDGETS, ...budgets };
  const violations = [];
  const warnings = [];
  const wasmModules = [];
  const jdkArchives = [];
  const extraArchives = [];

  // Ensure manifest structure is consistent before computing budgets.
  collectManifestAssets(manifest);

  let totalWasmBytes = 0;
  for (const [name, entry] of Object.entries(manifest.files ?? {})) {
    if (name.endsWith('.wasm')) {
      wasmModules.push({ name, file: entry.file, size: entry.size });
      totalWasmBytes += entry.size;
      if (entry.size > limits.maxWasmModuleBytes) {
        violations.push(
          `WASM module ${name} (${(entry.size / MiB).toFixed(2)} MiB) exceeds budget ` +
            `${(limits.maxWasmModuleBytes / MiB).toFixed(2)} MiB`,
        );
      } else if (entry.size > limits.maxWasmModuleBytes * 0.9) {
        warnings.push(
          `WASM module ${name} (${(entry.size / MiB).toFixed(2)} MiB) is within 10% of budget`,
        );
      }
    }
  }

  if (totalWasmBytes > limits.maxTotalWasmBytes) {
    violations.push(
      `Total WASM size (${(totalWasmBytes / MiB).toFixed(2)} MiB) exceeds budget ` +
        `${(limits.maxTotalWasmBytes / MiB).toFixed(2)} MiB`,
    );
  }

  for (const [version, entry] of Object.entries(manifest.jdks ?? {})) {
    jdkArchives.push({ version, file: entry.file, size: entry.size });
    if (entry.size > limits.maxJdkArchiveBytes) {
      violations.push(
        `JDK ${version} archive (${(entry.size / MiB).toFixed(2)} MiB) exceeds budget ` +
          `${(limits.maxJdkArchiveBytes / MiB).toFixed(2)} MiB`,
      );
    }
  }

  for (const [lang, entry] of Object.entries(manifest.languages ?? {})) {
    for (const archive of entry.archives ?? []) {
      extraArchives.push({ kind: `language:${lang}`, file: archive.file, size: archive.size });
      if (archive.size > limits.maxExtraArchiveBytes) {
        violations.push(
          `Language ${lang} archive ${archive.file} (${(archive.size / MiB).toFixed(2)} MiB) ` +
            `exceeds budget ${(limits.maxExtraArchiveBytes / MiB).toFixed(2)} MiB`,
        );
      }
    }
  }

  for (const [appId, entry] of Object.entries(manifest.apps ?? {})) {
    extraArchives.push({ kind: `app:${appId}`, file: entry.file, size: entry.size });
    if (entry.size > limits.maxExtraArchiveBytes) {
      violations.push(
        `Desktop app ${appId} archive ${entry.file} (${(entry.size / MiB).toFixed(2)} MiB) ` +
          `exceeds budget ${(limits.maxExtraArchiveBytes / MiB).toFixed(2)} MiB`,
      );
    }
  }

  if (frontendAssetsBytes > limits.maxFrontendAssetsBytes) {
    violations.push(
      `Frontend JS/CSS bundle (${(frontendAssetsBytes / MiB).toFixed(2)} MiB) exceeds budget ` +
        `${(limits.maxFrontendAssetsBytes / MiB).toFixed(2)} MiB`,
    );
  }

  return {
    ok: violations.length === 0,
    budgets: limits,
    metrics: {
      totalWasmBytes,
      wasmModules,
      jdkArchives,
      extraArchives,
      frontendAssetsBytes,
    },
    warnings,
    violations,
  };
}

/** Validate a measured wasm32 linear-memory byte size against the configured ceiling. */
export function evaluateLinearMemoryBudget(
  bytes,
  maxBytes = DEFAULT_BUDGETS.maxWasmLinearMemoryBytes,
) {
  if (!Number.isFinite(bytes) || bytes < 0) {
    return { ok: false, reason: `Invalid linear memory byte count: ${bytes}` };
  }
  if (bytes > maxBytes) {
    return {
      ok: false,
      reason:
        `WASM linear memory (${(bytes / MiB).toFixed(1)} MiB) exceeds budget ` +
        `${(maxBytes / MiB).toFixed(1)} MiB`,
    };
  }
  return { ok: true, bytes, maxBytes };
}

function parseArgs(argv) {
  const webRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
  let manifestPath = join(webRoot, 'generated', 'runtime-manifest.json');
  let distDir = join(webRoot, 'dist');
  let jsonOut = null;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--manifest' && i + 1 < argv.length) {
      manifestPath = resolve(argv[++i]);
    } else if (arg === '--dist' && i + 1 < argv.length) {
      distDir = resolve(argv[++i]);
    } else if (arg === '--json' && i + 1 < argv.length) {
      jsonOut = resolve(argv[++i]);
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
  }
  return { manifestPath, distDir, jsonOut };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { manifestPath, distDir, jsonOut } = parseArgs(process.argv.slice(2));
  if (!existsSync(manifestPath)) {
    throw new Error(`Manifest not found at ${manifestPath}. Run npm run build:runtime first.`);
  }
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
  const frontendAssetsBytes = walkDirBytes(join(distDir, 'assets'));
  const report = evaluateRuntimeBudgets(manifest, { frontendAssetsBytes });

  if (jsonOut) {
    mkdirSync(dirname(jsonOut), { recursive: true });
    writeFileSync(jsonOut, `${JSON.stringify(report, null, 2)}\n`);
  }

  console.log(
    `WASM budget check: totalWasm=${(report.metrics.totalWasmBytes / MiB).toFixed(2)} MiB, ` +
      `frontendAssets=${(report.metrics.frontendAssetsBytes / MiB).toFixed(2)} MiB, ` +
      `jdks=${report.metrics.jdkArchives.length}, ` +
      `extraArchives=${report.metrics.extraArchives.length}`,
  );
  for (const warning of report.warnings) {
    console.warn(`WARNING: ${warning}`);
  }
  if (!report.ok) {
    for (const violation of report.violations) {
      console.error(`VIOLATION: ${violation}`);
    }
    process.exit(1);
  }
}
