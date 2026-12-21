/**
 * Full-speed Node.js (V8) WASI Preview 3 host runner for `ristretto_vm`'s `wasm_jit_guest.wasm`.
 *
 * Wasmtime 51 requires `config.guest_debug(true)` to inspect a component's internal core
 * `memory` / `__indirect_function_table`, which disables signal-based bounds checks and emits
 * per-instruction debug spills (~9x slowdown). Transpiling the exact same `wasm32-wasip3`
 * component with `jco` + `optimizeRunner` exposes `exports.memory` and
 * `exports.__indirect_function_table` directly to `ristretto:jit/compiler` at full V8 TurboFan
 * optimization while exercising real host WASI Preview 3 preopens.
 *
 * Usage:
 *   node web/scripts/run-wasi-jit-guest.mjs \
 *     --wasm <path/to/wasm_jit_guest.wasm> \
 *     --dir <host_dir>:<guest_mount> [...] \
 *     -- <guest_args...>
 */
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { transpileBytes } from '@bytecodealliance/jco-transpile';
import * as preview3Cli from '@bytecodealliance/preview3-shim/cli';
import * as preview3Clocks from '@bytecodealliance/preview3-shim/clocks';
import * as preview3Filesystem from '@bytecodealliance/preview3-shim/filesystem';
import * as preview3Http from '@bytecodealliance/preview3-shim/http';
import * as preview3Random from '@bytecodealliance/preview3-shim/random';
import { optimizeRunner } from './optimize-runner.mjs';

const scriptsDir = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(scriptsDir, '..', '..');

function parseCliArgs(argv) {
  let wasmPath = null;
  let cacheRoot = join(repoRoot, 'target', 'wasm-jit-jco-cache');
  const preopens = {};
  const env = { DISPLAY: ':0' };
  const guestArgs = ['wasm_jit_guest'];
  let i = 0;
  while (i < argv.length) {
    const arg = argv[i];
    if (arg === '--') {
      guestArgs.push(...argv.slice(i + 1));
      break;
    } else if (arg === '--wasm' && i + 1 < argv.length) {
      wasmPath = resolve(argv[++i]);
    } else if (arg === '--cache-dir' && i + 1 < argv.length) {
      cacheRoot = resolve(argv[++i]);
    } else if (arg === '--dir' && i + 1 < argv.length) {
      const spec = argv[++i];
      const sep = spec.lastIndexOf(':');
      if (sep <= 0 || sep === spec.length - 1) {
        throw new Error(`Invalid --dir spec (expected host:guest): ${spec}`);
      }
      const hostDir = resolve(spec.slice(0, sep));
      const guestMount = spec.slice(sep + 1);
      preopens[guestMount] = hostDir;
    } else if (arg === '--env' && i + 1 < argv.length) {
      const spec = argv[++i];
      const eq = spec.indexOf('=');
      if (eq > 0) {
        env[spec.slice(0, eq)] = spec.slice(eq + 1);
      }
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
    i++;
  }
  if (!wasmPath) {
    throw new Error('Missing required --wasm <path/to/wasm_jit_guest.wasm>');
  }
  return { wasmPath, cacheRoot, preopens, env, guestArgs };
}

async function ensureTranspiled(wasmPath, cacheRoot) {
  const wasmBytes = readFileSync(wasmPath);
  const optimizerBytes = readFileSync(join(scriptsDir, 'optimize-runner.mjs'));
  let jcoVersion = 'unknown';
  try {
    const pkgPath = join(
      repoRoot,
      'web',
      'node_modules',
      '@bytecodealliance',
      'jco-transpile',
      'package.json',
    );
    jcoVersion = JSON.parse(readFileSync(pkgPath, 'utf8')).version ?? 'unknown';
  } catch {
    // Fallback if package.json cannot be read.
  }
  const digest = createHash('sha256')
    .update(`jco-wasi-jit-v2\0${jcoVersion}\0`)
    .update(wasmBytes)
    .update(optimizerBytes)
    .digest('hex')
    .slice(0, 24);
  const cacheDir = join(cacheRoot, digest);
  const entryJs = join(cacheDir, 'runner.js');
  if (!existsSync(entryJs)) {
    mkdirSync(cacheRoot, { recursive: true });
    const tmpDir = join(cacheRoot, `.tmp-${digest}-${process.pid}`);
    rmSync(tmpDir, { recursive: true, force: true });
    mkdirSync(tmpDir, { recursive: true });
    try {
      const { files } = await transpileBytes(wasmBytes, {
        name: 'runner',
        instantiation: 'async',
        asyncMode: 'sync',
        wasiShim: false,
        nodejsCompat: true,
        base64Cutoff: 0,
        emitTypescriptDeclarations: false,
      });
      optimizeRunner(files);
      for (const [name, content] of Object.entries(files)) {
        const dest = join(tmpDir, name);
        mkdirSync(dirname(dest), { recursive: true });
        writeFileSync(dest, content);
      }
      try {
        renameSync(tmpDir, cacheDir);
      } catch {
        rmSync(tmpDir, { recursive: true, force: true });
        if (!existsSync(entryJs)) {
          throw new Error(`Failed to populate jco cache at ${cacheDir}`);
        }
      }
    } catch (err) {
      rmSync(tmpDir, { recursive: true, force: true });
      throw err;
    }
  }
  return { cacheDir, entryJs };
}

function createWasmJitCompiler() {
  let coreMemory;
  let coreTable;
  let initialTableLen = 0;
  let excTag;
  const freeSlots = [];
  const activeSlots = new Set();
  const GROW_BATCH = 256;
  let compiled = 0;
  let released = 0;
  let compileMs = 0;

  return {
    __bindCore(memory, table) {
      coreMemory = memory;
      coreTable = table;
      initialTableLen = table.length;
      if (typeof WebAssembly.Tag === 'function') {
        excTag = new WebAssembly.Tag({ parameters: ['i64'] });
      }
    },
    __stats() {
      return { compiled, released, compileMs };
    },
    compile(bytes) {
      if (!coreMemory || !coreTable) {
        throw 'Wasm JIT host not bound to guest memory/table';
      }
      const started = performance.now();
      try {
        const mod = new WebAssembly.Module(bytes);
        const env = {
          memory: coreMemory,
          __indirect_function_table: coreTable,
        };
        if (excTag) {
          env.__ristretto_exc_tag = excTag;
        }
        const instance = new WebAssembly.Instance(mod, { env });
        const fn = instance.exports.f;
        if (typeof fn !== 'function') {
          throw 'Compiled Wasm JIT module missing exported function `f`';
        }
        let slot;
        if (freeSlots.length > 0) {
          slot = freeSlots.pop();
        } else {
          const base = coreTable.grow(GROW_BATCH);
          for (let i = GROW_BATCH - 1; i >= 1; i--) {
            freeSlots.push(base + i);
          }
          slot = base;
        }
        coreTable.set(slot, fn);
        activeSlots.add(slot);
        compiled++;
        compileMs += performance.now() - started;
        return slot;
      } catch (err) {
        throw err instanceof Error ? err.message : String(err);
      }
    },
    release(slot) {
      if (
        !coreTable ||
        !Number.isInteger(slot) ||
        slot < initialTableLen ||
        !activeSlots.delete(slot)
      ) {
        return;
      }
      try {
        coreTable.set(slot, null);
        freeSlots.push(slot);
        released++;
      } catch {
        // Ignore out-of-bounds release during teardown.
      }
    },
  };
}

class GuestExit extends Error {
  constructor(code) {
    super(`guest exit ${code}`);
    this.code = code;
  }
}

async function main() {
  const { wasmPath, cacheRoot, preopens, env, guestArgs } = parseCliArgs(process.argv.slice(2));
  const { cacheDir, entryJs } = await ensureTranspiled(wasmPath, cacheRoot);

  preview3Filesystem._setPreopens(preopens);
  preview3Cli._setArgs(guestArgs);
  preview3Cli._setEnv(env);
  preview3Cli._setCwd('/');

  const jitCompiler = createWasmJitCompiler();

  const exitShim = {
    exit(status) {
      const code = status && status.tag === 'err' ? 1 : 0;
      throw new GuestExit(code);
    },
    exitWithCode(code) {
      throw new GuestExit(Number(code) & 0xff);
    },
  };

  const httpClientShim = {
    send(req) {
      const payload = { tag: 'HTTP-request-denied' };
      if (req && typeof req._resolve === 'function') {
        req._resolve({ tag: 'err', val: payload });
      }
      throw Object.assign(new Error(payload.tag), { payload });
    },
  };

  const preview3Base = {
    'wasi:cli/environment': preview3Cli.environment,
    'wasi:cli/exit': exitShim,
    'wasi:cli/stderr': preview3Cli.stderr,
    'wasi:cli/stdin': preview3Cli.stdin,
    'wasi:cli/stdout': preview3Cli.stdout,
    'wasi:cli/terminal-input': preview3Cli.terminalInput,
    'wasi:cli/terminal-output': preview3Cli.terminalOutput,
    'wasi:cli/terminal-stderr': preview3Cli.terminalStderr,
    'wasi:cli/terminal-stdin': preview3Cli.terminalStdin,
    'wasi:cli/terminal-stdout': preview3Cli.terminalStdout,
    'wasi:clocks/monotonic-clock': preview3Clocks.monotonicClock,
    'wasi:clocks/system-clock': preview3Clocks.systemClock,
    'wasi:filesystem/preopens': preview3Filesystem.preopens,
    'wasi:filesystem/types': preview3Filesystem.types,
    'wasi:http/client': httpClientShim,
    'wasi:http/types': preview3Http.types,
    'wasi:random/insecure-seed': preview3Random.insecureSeed,
    'wasi:random/random': preview3Random.random,
  };
  const preview3Versioned = Object.fromEntries(
    ['0.3.0', '0.3.2'].flatMap((version) =>
      Object.entries(preview3Base).map(([key, value]) => [`${key}@${version}`, value]),
    ),
  );
  const imports = {
    ...preview3Base,
    ...preview3Versioned,
    'ristretto:jit/compiler': jitCompiler,
  };

  const { instantiate } = await import(pathToFileURL(entryJs).href);
  const component = await instantiate(
    async (name) => WebAssembly.compile(readFileSync(join(cacheDir, name))),
    imports,
    async (module, importObject) => {
      const instance = await WebAssembly.instantiate(module, importObject);
      const exports = instance.exports;
      if (
        exports.memory instanceof WebAssembly.Memory &&
        exports.__indirect_function_table instanceof WebAssembly.Table
      ) {
        jitCompiler.__bindCore(exports.memory, exports.__indirect_function_table);
      }
      return instance;
    },
  );

  let exitCode = 0;
  try {
    const runExport =
      component.run ?? component['wasi:cli/run@0.3.0'] ?? component['wasi:cli/run@0.3.2'];
    if (!runExport || typeof runExport.run !== 'function') {
      throw new Error('Transpiled WASI guest missing wasi:cli/run export');
    }
    const res = await runExport.run();
    if (res && typeof res === 'object' && res.tag === 'err') {
      exitCode = 1;
    }
  } catch (err) {
    if (err instanceof GuestExit) {
      exitCode = err.code;
    } else if (err && typeof err === 'object' && err.cause instanceof GuestExit) {
      exitCode = err.cause.code;
    } else {
      throw err;
    }
  } finally {
    const stats = jitCompiler.__stats();
    await new Promise((res) =>
      process.stderr.write(
        `[jco-wasi-jit-host] compiled=${stats.compiled} released=${stats.released} compile_ms=${stats.compileMs.toFixed(1)}\n`,
        res,
      ),
    );
    if (typeof preview3Cli._flush === 'function') {
      await preview3Cli._flush();
    }
  }
  process.exit(exitCode);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
