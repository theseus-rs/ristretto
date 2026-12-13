export const JAVA_8 = 8;
export const JAVA_11 = 11;
export const JAVA_17 = 17;
export const JAVA_21 = 21;
export const JAVA_25 = 25;
export const JAVA_VERSIONS = [JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25] as const;
export type JavaVersion = (typeof JAVA_VERSIONS)[number];
export const isJavaVersion = (value: unknown): value is JavaVersion =>
  JAVA_VERSIONS.some((version) => version === value);

export const JAVA_COMPILERS = ['ristretto', 'openjdk'] as const;
export type JavaCompiler = (typeof JAVA_COMPILERS)[number];
export const isJavaCompiler = (value: unknown): value is JavaCompiler =>
  JAVA_COMPILERS.some((compiler) => compiler === value);

export const LANGUAGES = ['java', 'kotlin', 'groovy', 'scala', 'clojure'] as const;
export type Language = (typeof LANGUAGES)[number];
export type ScalaVersion = '2.13' | '3';
export type ScriptTarget = 'kotlin' | 'groovy' | 'scala2' | 'scala3' | 'clojure';
export type Target = 'java' | ScriptTarget;
export const isLanguage = (value: unknown): value is Language =>
  LANGUAGES.some((language) => language === value);

export function executionTarget(language: Language, scalaVersion: ScalaVersion): Target {
  return language === 'scala' ? (scalaVersion === '2.13' ? 'scala2' : 'scala3') : language;
}

export type SourceFile = {
  className: string;
  source: string;
};

export type BytecodeClass = {
  name: string;
  size: number;
  disassembly: string;
};

export type DependencyEntry = {
  target: string;
  package: string;
  location: string;
  jdkInternal: boolean;
  missing: boolean;
};

export type ClassDependencies = {
  name: string;
  package: string;
  dependencies: DependencyEntry[];
};

export type JdkInternalDependency = {
  origin: string;
  target: string;
  module: string;
  replacement: string;
};

export type Request = {
  javaVersion: JavaVersion;
  id: number;
  action: 'compile' | 'check' | 'run' | 'jshell';
  language?: Language;
  compiler?: JavaCompiler;
  scalaVersion?: ScalaVersion;
  className: string;
  source: string;
  files?: SourceFile[];
  includeBytecode?: boolean;
  includeJar?: boolean;
  includeDependencies?: boolean;
  operation?: 'input' | 'complete' | 'cancel';
  cursor?: number;
  measureCollections?: boolean;
};
export type Event =
  | {
      id: number;
      type: 'phase';
      phase: 'loading' | 'compiling' | 'checking' | 'running' | 'evaluating';
    }
  | { id: number; type: 'progress'; loaded: number; total: number }
  | { id: number; type: 'compiled'; classes: number }
  | { id: number; type: 'bytecode'; classes: BytecodeClass[] }
  | { id: number; type: 'jar'; filename: string; size: number; entries: string[]; base64: string }
  | {
      id: number;
      type: 'dependencies';
      summary: string;
      modules: string[];
      classes: ClassDependencies[];
      jdkInternals: JdkInternalDependency[];
    }
  | { id: number; type: 'checked' }
  | { id: number; type: 'output'; stream: 'stdout' | 'stderr'; text: string }
  | {
      id: number;
      type: 'done';
      exitCode?: number;
      fatal?: boolean;
      gc?: {
        completed: number;
        objectsSwept: number;
        bytesFreed: number;
        liveBytesBefore: number;
        liveBytesAfter: number;
      };
    }
  | {
      id: number;
      type: 'ready';
      continuation: boolean;
      closed: boolean;
      reset: boolean;
      edit?: string;
      download?: string;
      filename?: string;
    }
  | { id: number; type: 'completions'; anchor: number; suggestions: string[] }
  // A reported error has already been handled by Java; only update the failure state.
  | { id: number; type: 'error'; message: string; reported?: boolean; fatal?: boolean };

export type WorkerControlMessage = { type: 'worker-ready' };

export type WorkerLike = {
  onmessage: ((event: MessageEvent) => void) | null;
  postMessage(message: unknown): void;
};

export function isWorkerReadyMessage(data: unknown): data is WorkerControlMessage {
  return (
    typeof data === 'object' &&
    data !== null &&
    'type' in data &&
    (data as { type?: unknown }).type === 'worker-ready'
  );
}

/**
 * Wait for a module worker's `worker-ready` signal before posting its initial payload so
 * browsers that load blob-backed module workers asynchronously cannot drop the first message.
 */
export function sendWhenWorkerReady(
  worker: WorkerLike,
  payload: unknown,
  onEvent: (event: MessageEvent<Event>) => void,
  shouldSend: () => boolean = () => true,
  onError?: (error: unknown) => void,
) {
  let sent = false;
  worker.onmessage = (message: MessageEvent<Event | WorkerControlMessage>) => {
    if (isWorkerReadyMessage(message.data)) {
      if (sent) return;
      sent = true;
      worker.onmessage = onEvent;
      if (shouldSend()) {
        try {
          worker.postMessage(payload);
        } catch (error) {
          onError?.(error);
        }
      }
      return;
    }
    onEvent(message as MessageEvent<Event>);
  };
}

/** Decide whether a warm Java worker can safely be reused after a terminal event. */
export function shouldKeepWorker(
  language: Language,
  event: Extract<Event, { type: 'done' | 'error' }>,
): boolean {
  if (language !== 'java' || event.fatal) return false;
  if (event.type === 'done') return true;
  return !(
    event.message.includes('Output exceeded') ||
    event.message.includes('already running') ||
    event.message.includes('Missing Java runtime assets') ||
    event.message.includes('Java session stopped') ||
    event.message.includes('Java exited without a result')
  );
}

export const LOAD_TIMEOUT = 120_000;
export const COMPILE_TIMEOUT = 600_000;
// Script execution includes booting the language compiler inside the interpreted JVM.
// Scala 3 can exceed ten minutes on Firefox's WebAssembly engine.
export const SCRIPT_TIMEOUT = 900_000;
export const RUN_TIMEOUT = 30_000;
export const OUTPUT_LIMIT = 1024 * 1024;

/** Decode the runner's NDJSON and independently preserve split UTF-8 on each Java stream. */
export class EventDecoder {
  private decoder = new TextDecoder();
  private streams = { stdout: new TextDecoder(), stderr: new TextDecoder() };
  private pending = '';
  constructor(private readonly emit: (event: Event) => void) {}

  push(bytes: Uint8Array) {
    this.pending += this.decoder.decode(bytes, { stream: true });
    let end: number;
    while ((end = this.pending.indexOf('\n')) >= 0) {
      const line = this.pending.slice(0, end);
      this.pending = this.pending.slice(end + 1);
      if (!line) continue;
      const event = JSON.parse(line);
      if (event.type === 'output') {
        if (event.stream !== 'stdout' && event.stream !== 'stderr')
          throw new Error('Invalid output stream');
        const stream = event.stream as 'stdout' | 'stderr';
        const text = this.streams[stream].decode(new Uint8Array(event.bytes), { stream: true });
        if (text) this.emit({ id: event.id, type: 'output', stream, text });
      } else {
        if (['done', 'error', 'ready', 'completions'].includes(event.type)) this.flush(event.id);
        this.emit(event);
      }
    }
    if (this.pending.length > 8 * OUTPUT_LIMIT)
      throw new Error('Runner output record is too large');
  }

  flush(id: number) {
    for (const stream of ['stdout', 'stderr'] as const) {
      const text = this.streams[stream].decode();
      if (text) this.emit({ id, type: 'output', stream, text });
    }
  }
}
