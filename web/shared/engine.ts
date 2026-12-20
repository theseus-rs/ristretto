import { filesystem, http } from '@bytecodealliance/preview2-shim';
import { WASIShim } from '@bytecodealliance/preview2-shim/instantiation';
import {
  cli as preview3Cli,
  clocks as preview3Clocks,
  filesystem as preview3Filesystem,
  http as preview3Http,
  random as preview3Random,
} from '@bytecodealliance/preview3-shim';
import { instantiate, type ImportObject } from '../generated/runner.js';
import { extractLanguageTree, mergeArchives, type Tree } from './archive';
import { EventDecoder, OUTPUT_LIMIT, type Event, type Request } from './protocol';

const encoder = new TextEncoder();
type Assets = [string, Uint8Array<ArrayBuffer>][];

const openAt = filesystem.types.Descriptor.prototype.openAt;
const statAt = filesystem.types.Descriptor.prototype.statAt;
// The shim reports ENOTDIR when an intermediate directory is missing. Java libraries
// rely on ENOENT to distinguish an absent configuration file from a broken path.
filesystem.types.Descriptor.prototype.openAt = function (...args) {
  try {
    return openAt.apply(this, args);
  } catch (error) {
    if (error === 'not-directory') {
      const [flags, path] = args;
      const segments = path.split('/');
      for (let count = 1; count < segments.length; count++) {
        try {
          statAt.call(this, flags, segments.slice(0, count).join('/') || '.');
        } catch (parentError) {
          if (parentError === 'no-entry') throw parentError;
          break;
        }
      }
    }
    throw error;
  }
};

// @bytecodealliance/preview3-shim enqueues bytes one-by-one into a ReadableStream inside
// readViaStream, causing millions of JSPI round-trips when reading JDK archives. Yielding
// Uint8Array chunks directly from the in-memory preview2 stream preserves semantics while
// letting jco's PendingValueQueue copy whole 64 KiB blocks at once.
const preview2ReadViaStream = filesystem.types.Descriptor.prototype.readViaStream;
let capturingReadStream = false;
let capturedReadStream: ReturnType<typeof preview2ReadViaStream> | undefined;
filesystem.types.Descriptor.prototype.readViaStream = function (offset) {
  const stream = preview2ReadViaStream.call(this, offset);
  if (capturingReadStream) {
    capturedReadStream = stream;
    // Hand preview3-shim a closed stub so its eager ReadableStream.pull() never steals bytes.
    return {
      blockingRead() {
        throw { tag: 'closed' };
      },
    } as unknown as ReturnType<typeof preview2ReadViaStream>;
  }
  return stream;
};
const preview3ReadViaStream = preview3Filesystem.types.Descriptor.prototype.readViaStream;
preview3Filesystem.types.Descriptor.prototype.readViaStream = function (offset) {
  capturedReadStream = undefined;
  capturingReadStream = true;
  let fallback: ReturnType<typeof preview3ReadViaStream>;
  try {
    fallback = preview3ReadViaStream.call(this, offset);
  } finally {
    capturingReadStream = false;
  }
  const input = capturedReadStream as ReturnType<typeof preview2ReadViaStream> | undefined;
  capturedReadStream = undefined;
  if (!input) return fallback;
  type ReadResult = { tag: 'ok'; val: undefined } | { tag: 'err'; val: { tag: string } };
  let resolveResult!: (value: ReadResult) => void;
  const result = new Promise<ReadResult>((resolve) => {
    resolveResult = resolve;
  });
  let settled = false;
  const settle = (value: ReadResult) => {
    if (!settled) {
      settled = true;
      resolveResult(value);
    }
  };
  const stream = {
    [Symbol.iterator]() {
      let chunkSize = 4096n;
      return {
        next(): IteratorResult<Uint8Array> {
          try {
            const bytes = input.blockingRead(chunkSize);
            if (chunkSize < 65536n) chunkSize *= 2n;
            if (bytes.byteLength === 0) {
              settle({ tag: 'ok', val: undefined });
              return { done: true, value: undefined };
            }
            return { done: false, value: bytes };
          } catch (error) {
            if (
              typeof error === 'object' &&
              error !== null &&
              'tag' in error &&
              error.tag === 'closed'
            ) {
              settle({ tag: 'ok', val: undefined });
              return { done: true, value: undefined };
            }
            const tag =
              typeof error === 'string'
                ? error
                : typeof error === 'object' &&
                    error !== null &&
                    'tag' in error &&
                    typeof error.tag === 'string'
                  ? error.tag
                  : 'other';
            settle({ tag: 'err', val: { tag } });
            return { done: true, value: undefined };
          }
        },
        return(): IteratorResult<Uint8Array> {
          settle({ tag: 'ok', val: undefined });
          return { done: true, value: undefined };
        },
      };
    },
  };
  return [stream, result] as unknown as ReturnType<typeof preview3ReadViaStream>;
};

type ComponentSetup = {
  args: string[];
  env?: Record<string, string>;
  includeLanguages: boolean;
  onStdout: (bytes: Uint8Array) => void;
  onStderr: (bytes: Uint8Array) => void;
};

/** Generate CSPRNG bytes for in-memory `/dev/urandom` and `/dev/random` WASI device files. */
function randomDeviceBytes(size: number): Uint8Array<ArrayBuffer> {
  const buf = new Uint8Array(size);
  for (let offset = 0; offset < size; offset += 65536) {
    crypto.getRandomValues(buf.subarray(offset, Math.min(size, offset + 65536)));
  }
  return buf;
}

/**
 * Host implementation of the `ristretto:jit/compiler` WIT interface.
 *
 * Dynamically compiles Cranelift-emitted Wasm JIT modules linked directly against the guest
 * component's shared linear memory (`env.memory`), growable indirect function table
 * (`env.__indirect_function_table`), and shared `WebAssembly.Tag` (`env.__ristretto_exc_tag`) so
 * Rust -> JIT, JIT -> JIT, and JIT -> helper calls execute via pure `call_indirect` with zero JS
 * crossings at runtime.
 */
type WasmTagCtor = new (desc: { parameters: string[] }) => WebAssembly.ImportValue;

function createWasmJitCompiler() {
  let coreMemory: WebAssembly.Memory | undefined;
  let coreTable: WebAssembly.Table | undefined;
  let excTag: WebAssembly.ImportValue | undefined;
  const freeSlots: number[] = [];
  const GROW_BATCH = 256;
  let compiled = 0;
  let released = 0;

  return {
    __bindCore(memory: WebAssembly.Memory, table: WebAssembly.Table) {
      coreMemory = memory;
      coreTable = table;
      const TagCtor = (WebAssembly as unknown as { Tag?: WasmTagCtor }).Tag;
      if (typeof TagCtor === 'function') {
        excTag = new TagCtor({ parameters: ['i64'] });
      }
    },
    __stats() {
      return { compiled, released, tableLength: coreTable?.length ?? 0 };
    },
    compile(bytes: Uint8Array): number {
      if (!coreMemory || !coreTable) {
        throw 'Wasm JIT host not bound to guest memory/table';
      }
      try {
        const mod = new WebAssembly.Module(bytes as BufferSource);
        const env: WebAssembly.ModuleImports = {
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
        let slot: number;
        if (freeSlots.length > 0) {
          slot = freeSlots.pop()!;
        } else {
          const base = coreTable.grow(GROW_BATCH);
          for (let i = GROW_BATCH - 1; i >= 1; i--) {
            freeSlots.push(base + i);
          }
          slot = base;
        }
        coreTable.set(slot, fn);
        compiled++;
        return slot;
      } catch (err) {
        throw err instanceof Error ? err.message : String(err);
      }
    },
    release(slot: number): void {
      if (!coreTable) return;
      try {
        coreTable.set(slot, null);
        freeSlots.push(slot);
        released++;
      } catch {
        // Ignore out-of-bounds slot release during session teardown.
      }
    },
  };
}

/**
 * Mount the in-memory WASI filesystem and instantiate the shared playground component with
 * Preview 2 and Preview 3 shims (network disabled).
 */
async function instantiatePlaygroundComponent(assets: Assets, setup: ComponentSetup) {
  const files = new Map(assets);
  const jdk = files.get('jdk.zip');
  if (!jdk) throw new Error('Missing runtime archive: jdk.zip');
  const fonts = files.get('fonts.zip');
  const root: Tree = {
    dir: {
      dev: {
        dir: {
          urandom: { source: randomDeviceBytes(65536) },
          random: { source: randomDeviceBytes(65536) },
        },
      },
      jdk: mergeArchives([jdk]),
      ...(fonts
        ? {
            usr: {
              dir: {
                share: {
                  dir: {
                    fonts: mergeArchives([fonts]),
                  },
                },
              },
            },
          }
        : {}),
      ...(setup.includeLanguages ? { languages: extractLanguageTree(assets) } : {}),
      workspace: { dir: {} },
      tmp: { dir: {} },
    },
  };
  filesystem._setFileData(root);
  filesystem._setPreopens({ '/': root });
  // The published shim returns an empty symlink target for regular files. WASI canonicalize
  // requires EINVAL instead. Our runtime archive dereferences every link at build time.
  filesystem.types.Descriptor.prototype.readlinkAt = () => {
    throw 'invalid';
  };
  preview3Cli._setCwd('/workspace');
  preview3Cli._setEnv(setup.env ?? {});
  preview3Cli._setArgs(setup.args);
  preview3Cli._setStdin({
    blockingRead() {
      throw { tag: 'closed' };
    },
  });
  preview3Cli._setStdout({ write: setup.onStdout });
  preview3Cli._setStderr({ write: setup.onStderr });
  const shim = new WASIShim({
    sandbox: { enableNetwork: false },
    http: {
      ...http,
      outgoingHandler: {
        handle() {
          throw { tag: 'http-request-denied' };
        },
      },
    },
  });
  const preview2Imports = shim.getImportObject();
  const preview3Base = {
    'wasi:cli/environment': preview3Cli.environment,
    'wasi:cli/exit': preview3Cli.exit,
    'wasi:cli/stderr': preview3Cli.stderr,
    'wasi:cli/stdin': preview3Cli.stdin,
    'wasi:cli/stdout': preview3Cli.stdout,
    'wasi:cli/terminal-input': preview3Cli.terminalInput,
    'wasi:cli/terminal-output': preview3Cli.terminalOutput,
    'wasi:cli/terminal-stderr': preview3Cli.terminalStderr,
    'wasi:cli/terminal-stdin': preview3Cli.terminalStdin,
    'wasi:cli/terminal-stdout': preview3Cli.terminalStdout,
    'wasi:cli/types': {},
    'wasi:clocks/monotonic-clock': {
      ...preview2Imports['wasi:clocks/monotonic-clock'],
      ...preview3Clocks.monotonicClock,
    },
    'wasi:clocks/system-clock': preview3Clocks.systemClock,
    'wasi:clocks/types': preview3Clocks.types,
    'wasi:filesystem/preopens': {
      getDirectories() {
        return filesystem.preopens
          .getDirectories()
          .map(([descriptor, path]) => [
            preview3Filesystem.types.Descriptor._wrap(descriptor as never),
            path,
          ]);
      },
    },
    'wasi:filesystem/types': preview3Filesystem.types,
    'wasi:http/client': {
      send(req: unknown) {
        const payload = { tag: 'HTTP-request-denied' } as const;
        if (req instanceof preview3Http.types.Request) {
          (
            req as {
              _resolve?: (result: { tag: 'err'; val: { tag: string } }) => void;
            }
          )._resolve?.({ tag: 'err', val: payload });
        }
        throw Object.assign(new Error(payload.tag), { payload });
      },
    },
    'wasi:http/types': preview3Http.types,
    'wasi:random/insecure-seed': preview3Random.insecureSeed,
    'wasi:random/random': preview3Random.random,
  };
  const preview3Versioned = Object.fromEntries(
    ['0.3.0', '0.3.2'].flatMap((version) =>
      Object.entries(preview3Base).map(([key, value]) => [`${key}@${version}`, value]),
    ),
  );
  const jitCompiler = createWasmJitCompiler();
  // Jco's JS uses unversioned keys; its declarations also include versioned aliases.
  const imports = {
    ...preview2Imports,
    ...shim.getImportObject({ asVersion: '0.2.12' }),
    ...preview3Base,
    ...preview3Versioned,
    'ristretto:jit/compiler': jitCompiler,
  } as unknown as ImportObject;
  return {
    root,
    jitCompiler,
    component: await instantiate(
      async (name) => {
        const bytes = files.get(name);
        if (!bytes) throw new Error(`Missing runtime module: ${name}`);
        return WebAssembly.compile(bytes);
      },
      imports,
      async (module, importObject) => {
        const instance = await WebAssembly.instantiate(module, importObject);
        const exports = instance.exports as Record<string, unknown>;
        if (
          exports.memory instanceof WebAssembly.Memory &&
          exports.__indirect_function_table instanceof WebAssembly.Table
        ) {
          jitCompiler.__bindCore(exports.memory, exports.__indirect_function_table);
        }
        return instance;
      },
    ),
  };
}

/** Instantiate once per worker. Repeated calls retain JShell's VM and in-memory files. */
export async function createEngine(assets: Assets, emit: (event: Event) => void) {
  let request: Request;
  let executing = false;
  let terminal: Event | undefined;
  let stopped = false;
  let outputSize = 0;
  let outputChunks = 0;
  let outputLimitExceeded = false;
  let stopComponent: (() => void) | undefined;
  let notifyTerminal: (() => void) | undefined;
  const send = (event: Event) => {
    if (terminal || event.id !== request?.id) return;
    if (event.type === 'output') {
      outputSize += encoder.encode(event.text).length;
      if (outputSize > OUTPUT_LIMIT) {
        outputLimitExceeded = true;
        stopped = true;
        terminal = {
          id: request.id,
          type: 'error',
          message: 'Output exceeded 1 MiB; session stopped.',
        };
        notifyTerminal?.();
        stopComponent?.();
        return;
      }
    }
    if (['error', 'done', 'ready', 'completions'].includes(event.type)) {
      terminal = event;
      notifyTerminal?.();
      return;
    }
    emit(event);
  };
  const decoder = new EventDecoder(send);
  const stderr = new TextDecoder();
  const { component } = await instantiatePlaygroundComponent(assets, {
    args: ['ristretto_playground'],
    includeLanguages: true,
    onStdout: (bytes) => {
      outputChunks++;
      decoder.push(bytes);
    },
    onStderr: (bytes) => {
      outputChunks++;
      send({
        id: request.id,
        type: 'output',
        stream: 'stderr',
        text: stderr.decode(bytes, { stream: true }),
      });
    },
  });
  const drainOutput = async (closing: boolean) => {
    if (closing) {
      try {
        await preview3Cli._shutdown();
      } catch {
        // Ignore shutdown failures when the guest already exited or trapped.
      }
      return;
    }
    // preview3-shim transfers stdout/stderr chunks asynchronously on a persistent stream
    // that stays open across requests, and jco schedules stream completion on setTimeout.
    // Wait for queued stream reads to deliver the terminal event without closing the reader.
    for (let idleTicks = 0; !terminal && idleTicks < 5;) {
      const before = outputChunks;
      await new Promise<void>((resolve) => {
        const finish = () => {
          notifyTerminal = undefined;
          clearTimeout(timer);
          resolve();
        };
        const timer = setTimeout(finish, 0);
        notifyTerminal = finish;
      });
      idleTicks = outputChunks === before ? idleTicks + 1 : 0;
    }
    await preview3Cli._flush();
  };
  stopComponent = () => (component as { _util?: { stop?: () => void } })._util?.stop?.();
  return {
    async execute(next: Request) {
      if (stopped) {
        emit({
          id: next.id,
          type: 'error',
          message: 'Java session stopped. Restart the session.',
          fatal: true,
        });
        return false;
      }
      if (executing) {
        if (request.id !== next.id) {
          emit({ id: next.id, type: 'error', message: 'A Java request is already running.' });
        }
        return true;
      }
      executing = true;
      request = next;
      terminal = undefined;
      outputSize = 0;
      outputLimitExceeded = false;
      try {
        if (!(await component.startRequest(JSON.stringify(request)))) {
          throw new Error('A Java request is already running.');
        }
        const turns = new MessageChannel();
        try {
          while (!outputLimitExceeded && !(await component.pollRequest())) {
            await new Promise<void>((resume) => {
              turns.port1.onmessage = () => resume();
              turns.port2.postMessage(null);
            });
          }
        } finally {
          turns.port1.close();
          turns.port2.close();
        }
        await drainOutput(outputLimitExceeded);
        decoder.flush(request.id);
        if (!terminal) throw new Error('Java exited without a result.');
      } catch (error) {
        // A host exit or trap bypasses the guest's request-slot cleanup.
        stopped = true;
        await drainOutput(true);
        decoder.flush(request.id);
        if (
          typeof error === 'object' &&
          error !== null &&
          'exitError' in error &&
          'code' in error
        ) {
          const exitCode = Number(error.code);
          if (exitCode === 0) {
            send({ id: request.id, type: 'done', exitCode });
          } else {
            send({
              id: request.id,
              type: 'error',
              message: `Java exited unsuccessfully (code ${exitCode}).`,
            });
          }
        } else {
          send({
            id: request.id,
            type: 'error',
            message: error instanceof Error ? error.message : String(error),
          });
        }
      } finally {
        executing = false;
      }
      // A caller may submit the next JShell input as soon as it receives ready.
      const finalEvent = terminal as Event | undefined;
      if (finalEvent) {
        emit(
          stopped && (finalEvent.type === 'error' || finalEvent.type === 'done')
            ? { ...finalEvent, fatal: true }
            : finalEvent,
        );
      }
      return !stopped;
    },
  };
}

/**
 * Instantiate the playground WASI component purely for Java LSP requests inside a dedicated
 * worker. Mounts only `/jdk`, `/workspace`, and `/tmp` with zero JVM execution overhead.
 */
export async function createLspEngine(assets: Assets) {
  const { component } = await instantiatePlaygroundComponent(assets, {
    args: ['ristretto_lsp'],
    includeLanguages: false,
    onStdout: () => {},
    onStderr: () => {},
  });

  return {
    async init(javaVersion: number) {
      const error = await component.lspInit(javaVersion);
      if (error) throw new Error(error);
    },
    async send(jsonRpc: string) {
      return await component.lspMessage(jsonRpc);
    },
  };
}

/**
 * Instantiate the playground WASI component for an interactive AWT / Swing / Applet / JNLP
 * desktop session inside a dedicated worker (no 30-second timeout).
 */
export async function createDesktopEngine(
  assets: Assets,
  onConsole?: (stream: 'stdout' | 'stderr', text: string) => void,
) {
  const stdoutDec = new TextDecoder();
  const stderrDec = new TextDecoder();
  const { component, root, jitCompiler } = await instantiatePlaygroundComponent(assets, {
    args: ['ristretto_desktop'],
    env: { DISPLAY: ':0' },
    includeLanguages: false,
    onStdout: (bytes) => onConsole?.('stdout', stdoutDec.decode(bytes, { stream: true })),
    onStderr: (bytes) => onConsole?.('stderr', stderrDec.decode(bytes, { stream: true })),
  });

  return {
    getJitStats() {
      return jitCompiler.__stats();
    },
    async stageFile(path: string, data: Uint8Array) {
      const err = await component.guiStageFile(path, data);
      if (err) throw new Error(err);
    },
    async start(requestJson: string) {
      const err = await component.guiStart(requestJson);
      if (err) throw new Error(err);
    },
    async poll() {
      return await component.guiPoll();
    },
    async pushEvent(eventJson: string) {
      await component.guiPushEvent(eventJson);
    },
    async takeFrames() {
      return await component.guiTakeFrames();
    },
    async takeAudio() {
      return await component.guiTakeAudio();
    },
    async stop() {
      await component.guiStop();
      if (root.dir?.workspace) {
        root.dir.workspace.dir = {};
      }
    },
  };
}
