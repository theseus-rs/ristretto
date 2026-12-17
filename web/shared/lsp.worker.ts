/// <reference lib="webworker" />
import { createLspEngine } from './engine';
import type { JavaVersion } from './protocol';

type IncomingWorkerMessage =
  | {
      type: 'init';
      javaVersion: JavaVersion;
      assets: [string, Uint8Array<ArrayBuffer>][];
    }
  | {
      type: 'rpc';
      message: string;
    };

const scope = self as unknown as DedicatedWorkerGlobalScope;
let engine: Awaited<ReturnType<typeof createLspEngine>> | undefined;
let queue: Promise<void> = Promise.resolve();

scope.onmessage = ({ data }: MessageEvent<IncomingWorkerMessage>) => {
  queue = queue.then(async () => {
    try {
      if (data.type === 'init') {
        engine = await createLspEngine(data.assets);
        await engine.init(data.javaVersion);
        scope.postMessage({ type: 'ready' });
        return;
      }
      if (data.type === 'rpc') {
        if (!engine) {
          scope.postMessage({ type: 'error', message: 'LSP engine is not initialized.' });
          return;
        }
        const raw = await engine.send(data.message);
        const messages = JSON.parse(raw);
        scope.postMessage({ type: 'rpc-messages', messages });
      }
    } catch (error) {
      scope.postMessage({
        type: 'error',
        message: error instanceof Error ? error.message : String(error),
      });
    }
  });
};

scope.postMessage({ type: 'lsp-worker-ready' });
