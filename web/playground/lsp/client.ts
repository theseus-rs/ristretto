import { loadLspWorker } from '../../shared/lsp-worker-client';
import { loadRuntime } from '../../shared/runtime';
import type { JavaVersion, SourceFile } from '../../shared/protocol';
import {
  classNameToUri,
  type JsonRpcMessage,
  type LspCallHierarchyIncoming,
  type LspCallHierarchyItem,
  type LspCallHierarchyOutgoing,
  type LspCodeAction,
  type LspCodeLens,
  type LspCompletionItem,
  type LspCompletionList,
  type LspDiagnostic,
  type LspDocumentHighlight,
  type LspDocumentSymbol,
  type LspFoldingRange,
  type LspHover,
  type LspInlayHint,
  type LspLocation,
  type LspPosition,
  type LspPrepareRename,
  type LspRange,
  type LspSemanticTokens,
  type LspSignatureHelp,
  type LspStatus,
  type LspSymbolInformation,
  type LspTextEdit,
  type LspTypeHierarchyItem,
  type LspWorkspaceEdit,
} from './types';

type WorkerResponse =
  | { type: 'lsp-worker-ready' }
  | { type: 'ready' }
  | { type: 'error'; message: string }
  | { type: 'rpc-messages'; messages: JsonRpcMessage[] };

type PendingRequest = {
  resolve: (value: unknown) => void;
  reject: (reason: unknown) => void;
};

export type LspClientCallbacks = {
  onStatusChange: (status: LspStatus, detail?: string) => void;
  onDiagnostics: (uri: string, diagnostics: LspDiagnostic[]) => void;
};

/**
 * Browser-side JSON-RPC 2.0 LSP client talking to `ristretto_lsp` inside a dedicated Web Worker.
 * Shares `loadRuntime` asset caching with Run/Compile so JDK and WASM bytes are fetched only once.
 */
export class JavaLspClient {
  private worker: Worker | undefined;
  private status: LspStatus = 'idle';
  private activeVersion: JavaVersion | undefined;
  private epoch = 0;
  private nextId = 1;
  private pending = new Map<number, PendingRequest>();
  private openDocs = new Map<string, { version: number; text: string }>();
  private desiredDocs = new Map<string, string>();
  private readyPromise: Promise<void> | undefined;

  constructor(private readonly callbacks: LspClientCallbacks) {}

  get currentStatus(): LspStatus {
    return this.status;
  }

  get isReady(): boolean {
    return this.status === 'ready';
  }

  private setStatus(status: LspStatus, detail?: string) {
    this.status = status;
    this.callbacks.onStatusChange(status, detail);
  }

  /** Start (or restart for a new Java version) the dedicated LSP worker in the background. */
  async start(javaVersion: JavaVersion, initialFiles: SourceFile[]): Promise<void> {
    this.updateDesiredSnapshot(initialFiles);
    if (
      this.activeVersion === javaVersion &&
      (this.status === 'ready' || this.status === 'loading')
    ) {
      if (this.status === 'ready') {
        this.syncOpenDocuments();
      }
      return this.readyPromise ?? Promise.resolve();
    }

    this.stop();
    const runEpoch = ++this.epoch;
    this.activeVersion = javaVersion;
    this.setStatus('loading', `Loading Java ${javaVersion} LSP…`);

    const promise = (async () => {
      try {
        let lastPct = -1;
        const [workerUrl, assets] = await Promise.all([
          loadLspWorker(),
          loadRuntime(
            javaVersion,
            ({ loaded, total }) => {
              if (this.epoch !== runEpoch) return;
              const pct = total > 0 ? Math.min(100, Math.round((loaded / total) * 100)) : 0;
              if (pct === lastPct) return;
              lastPct = pct;
              this.setStatus('loading', `Loading LSP ${pct}%`);
            },
            'java',
          ),
        ]);
        if (this.epoch !== runEpoch) return;

        const worker = new Worker(workerUrl, { type: 'module' });
        this.worker = worker;

        await new Promise<void>((resolve, reject) => {
          let workerStarted = false;
          worker.onmessage = ({ data }: MessageEvent<WorkerResponse>) => {
            if (this.epoch !== runEpoch || this.worker !== worker) return;
            if (data.type === 'lsp-worker-ready') {
              if (workerStarted) return;
              workerStarted = true;
              worker.postMessage({ type: 'init', javaVersion, assets });
              return;
            }
            if (data.type === 'ready') {
              worker.onmessage = (event: MessageEvent<WorkerResponse>) => {
                if (this.epoch !== runEpoch || this.worker !== worker) return;
                this.handleWorkerMessage(event.data);
              };
              resolve();
              return;
            }
            if (data.type === 'error') {
              reject(new Error(data.message));
            }
          };
          worker.onerror = (event) => {
            reject(new Error(event.message || 'Java LSP worker failed to start.'));
          };
          worker.onmessageerror = () => {
            reject(new Error('Java LSP worker message failed.'));
          };
        });

        if (this.epoch !== runEpoch) return;

        // Standard LSP 3.17 initialize handshake (UTF-16 matches CodeMirror 6 offsets).
        await this.rawRequest('initialize', {
          processId: null,
          rootUri: 'file:///workspace',
          capabilities: {
            general: { positionEncodings: ['utf-16'] },
            textDocument: {
              synchronization: { dynamicRegistration: false, didSave: true },
              hover: { contentFormat: ['markdown', 'plaintext'] },
              completion: {
                completionItem: { snippetSupport: true, documentationFormat: ['markdown'] },
              },
              publishDiagnostics: { relatedInformation: true },
              codeAction: {
                codeActionLiteralSupport: {
                  codeActionKind: { valueSet: ['quickfix', 'source.organizeImports'] },
                },
              },
              signatureHelp: { signatureInformation: { documentationFormat: ['markdown'] } },
              documentSymbol: { hierarchicalDocumentSymbolSupport: true },
              semanticTokens: {
                requests: { full: true },
                tokenTypes: [],
                tokenModifiers: [],
                formats: ['relative'],
              },
              inlayHint: {},
              codeLens: {},
              foldingRange: {},
              rename: { prepareSupport: true },
              callHierarchy: {},
              typeHierarchy: {},
            },
          },
          initializationOptions: {
            javaVersion,
            inMemoryOnly: true,
          },
        });
        if (this.epoch !== runEpoch) return;
        this.rawNotify('initialized', {});
        this.syncOpenDocuments();
        this.setStatus('ready', `Java ${javaVersion}`);
      } catch (error) {
        if (this.epoch !== runEpoch) return;
        this.worker?.terminate();
        this.worker = undefined;
        this.setStatus('error', error instanceof Error ? error.message : 'LSP unavailable');
      }
    })();

    this.readyPromise = promise;
    return promise;
  }

  /** Stop the LSP worker and clear all pending requests and tracked documents. */
  stop() {
    this.epoch++;
    this.worker?.terminate();
    this.worker = undefined;
    this.activeVersion = undefined;
    this.readyPromise = undefined;
    for (const req of this.pending.values()) {
      req.reject(new Error('LSP session stopped'));
    }
    this.pending.clear();
    this.openDocs.clear();
    if (this.status !== 'idle') {
      this.setStatus('idle');
    }
  }

  /** Synchronize the full list of playground Java files (`Main` + extra tabs) into the LSP. */
  syncFiles(files: SourceFile[]) {
    this.updateDesiredSnapshot(files);
    if (this.status === 'ready') {
      this.syncOpenDocuments();
    }
  }

  private updateDesiredSnapshot(files: SourceFile[]) {
    const next = new Map<string, string>();
    for (const file of files) {
      const uri = classNameToUri(file.className);
      next.set(uri, file.source);
    }
    this.desiredDocs = next;
  }

  private syncOpenDocuments() {
    // Close removed or renamed URIs first.
    for (const uri of [...this.openDocs.keys()]) {
      if (!this.desiredDocs.has(uri)) {
        this.openDocs.delete(uri);
        this.rawNotify('textDocument/didClose', { textDocument: { uri } });
      }
    }
    // Open new URIs and update changed URIs.
    for (const [uri, text] of this.desiredDocs) {
      const existing = this.openDocs.get(uri);
      if (!existing) {
        this.openDocs.set(uri, { version: 1, text });
        this.rawNotify('textDocument/didOpen', {
          textDocument: { uri, languageId: 'java', version: 1, text },
        });
      } else if (existing.text !== text) {
        const version = existing.version + 1;
        this.openDocs.set(uri, { version, text });
        this.rawNotify('textDocument/didChange', {
          textDocument: { uri, version },
          contentChanges: [{ text }],
        });
      }
    }
  }

  private handleWorkerMessage(data: WorkerResponse) {
    if (data.type === 'error') {
      this.setStatus('error', data.message);
      return;
    }
    if (data.type !== 'rpc-messages') return;
    for (const msg of data.messages) {
      if (msg.id !== undefined && msg.id !== null && typeof msg.id === 'number') {
        const entry = this.pending.get(msg.id);
        if (entry) {
          this.pending.delete(msg.id);
          if (msg.error) {
            entry.reject(new Error(msg.error.message));
          } else {
            entry.resolve(msg.result);
          }
        }
      } else if (msg.method === 'textDocument/publishDiagnostics') {
        const params = msg.params as { uri: string; diagnostics: LspDiagnostic[] } | undefined;
        if (params?.uri) {
          this.callbacks.onDiagnostics(params.uri, params.diagnostics ?? []);
        }
      }
    }
  }

  private rawRequest<T>(method: string, params: unknown): Promise<T> {
    if (!this.worker) return Promise.reject(new Error('LSP worker is not running'));
    const id = this.nextId++;
    const payload = JSON.stringify({ jsonrpc: '2.0', id, method, params });
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, {
        resolve: (value) => resolve(value as T),
        reject,
      });
      this.worker!.postMessage({ type: 'rpc', message: payload });
    });
  }

  private rawNotify(method: string, params: unknown) {
    if (!this.worker) return;
    const payload = JSON.stringify({ jsonrpc: '2.0', method, params });
    this.worker.postMessage({ type: 'rpc', message: payload });
  }

  private request<T>(method: string, params: unknown): Promise<T | null> {
    if (this.status !== 'ready') return Promise.resolve(null);
    return this.rawRequest<T>(method, params).catch(() => null);
  }

  hover(uri: string, position: LspPosition) {
    return this.request<LspHover | null>('textDocument/hover', {
      textDocument: { uri },
      position,
    });
  }

  async completion(uri: string, position: LspPosition): Promise<LspCompletionItem[]> {
    const res = await this.request<LspCompletionList | LspCompletionItem[] | null>(
      'textDocument/completion',
      { textDocument: { uri }, position },
    );
    if (!res) return [];
    return Array.isArray(res) ? res : res.items;
  }

  async definition(uri: string, position: LspPosition): Promise<LspLocation | null> {
    const res = await this.request<LspLocation | LspLocation[] | null>('textDocument/definition', {
      textDocument: { uri },
      position,
    });
    if (!res) return null;
    return Array.isArray(res) ? (res[0] ?? null) : res;
  }

  async typeDefinition(uri: string, position: LspPosition): Promise<LspLocation | null> {
    const res = await this.request<LspLocation | LspLocation[] | null>(
      'textDocument/typeDefinition',
      { textDocument: { uri }, position },
    );
    if (!res) return null;
    return Array.isArray(res) ? (res[0] ?? null) : res;
  }

  async implementation(uri: string, position: LspPosition): Promise<LspLocation[]> {
    const res = await this.request<LspLocation | LspLocation[] | null>(
      'textDocument/implementation',
      { textDocument: { uri }, position },
    );
    if (!res) return [];
    return Array.isArray(res) ? res : [res];
  }

  async references(
    uri: string,
    position: LspPosition,
    includeDeclaration = true,
  ): Promise<LspLocation[]> {
    return (
      (await this.request<LspLocation[]>('textDocument/references', {
        textDocument: { uri },
        position,
        context: { includeDeclaration },
      })) ?? []
    );
  }

  async documentHighlights(uri: string, position: LspPosition): Promise<LspDocumentHighlight[]> {
    return (
      (await this.request<LspDocumentHighlight[]>('textDocument/documentHighlight', {
        textDocument: { uri },
        position,
      })) ?? []
    );
  }

  async documentSymbols(uri: string): Promise<LspDocumentSymbol[]> {
    return (
      (await this.request<LspDocumentSymbol[]>('textDocument/documentSymbol', {
        textDocument: { uri },
      })) ?? []
    );
  }

  async workspaceSymbols(query: string): Promise<LspSymbolInformation[]> {
    return (await this.request<LspSymbolInformation[]>('workspace/symbol', { query })) ?? [];
  }

  prepareRename(uri: string, position: LspPosition) {
    return this.request<LspPrepareRename | null>('textDocument/prepareRename', {
      textDocument: { uri },
      position,
    });
  }

  rename(uri: string, position: LspPosition, newName: string) {
    return this.request<LspWorkspaceEdit | null>('textDocument/rename', {
      textDocument: { uri },
      position,
      newName,
    });
  }

  async codeActions(uri: string, range: LspRange): Promise<LspCodeAction[]> {
    return (
      (await this.request<LspCodeAction[]>('textDocument/codeAction', {
        textDocument: { uri },
        range,
        context: { diagnostics: [] },
      })) ?? []
    );
  }

  signatureHelp(uri: string, position: LspPosition) {
    return this.request<LspSignatureHelp | null>('textDocument/signatureHelp', {
      textDocument: { uri },
      position,
    });
  }

  semanticTokens(uri: string) {
    return this.request<LspSemanticTokens | null>('textDocument/semanticTokens/full', {
      textDocument: { uri },
    });
  }

  async inlayHints(uri: string, range: LspRange): Promise<LspInlayHint[]> {
    return (
      (await this.request<LspInlayHint[]>('textDocument/inlayHint', {
        textDocument: { uri },
        range,
      })) ?? []
    );
  }

  async codeLenses(uri: string): Promise<LspCodeLens[]> {
    return (
      (await this.request<LspCodeLens[]>('textDocument/codeLens', {
        textDocument: { uri },
      })) ?? []
    );
  }

  async foldingRanges(uri: string): Promise<LspFoldingRange[]> {
    return (
      (await this.request<LspFoldingRange[]>('textDocument/foldingRange', {
        textDocument: { uri },
      })) ?? []
    );
  }

  async formatting(uri: string, tabSize = 4, insertSpaces = true): Promise<LspTextEdit[]> {
    return (
      (await this.request<LspTextEdit[]>('textDocument/formatting', {
        textDocument: { uri },
        options: {
          tabSize,
          insertSpaces,
          trimTrailingWhitespace: true,
          insertFinalNewline: true,
          trimFinalNewlines: true,
        },
      })) ?? []
    );
  }

  async prepareCallHierarchy(uri: string, position: LspPosition): Promise<LspCallHierarchyItem[]> {
    return (
      (await this.request<LspCallHierarchyItem[]>('textDocument/prepareCallHierarchy', {
        textDocument: { uri },
        position,
      })) ?? []
    );
  }

  async incomingCalls(item: LspCallHierarchyItem): Promise<LspCallHierarchyIncoming[]> {
    return (
      (await this.request<LspCallHierarchyIncoming[]>('callHierarchy/incomingCalls', { item })) ??
      []
    );
  }

  async outgoingCalls(item: LspCallHierarchyItem): Promise<LspCallHierarchyOutgoing[]> {
    return (
      (await this.request<LspCallHierarchyOutgoing[]>('callHierarchy/outgoingCalls', { item })) ??
      []
    );
  }

  async prepareTypeHierarchy(uri: string, position: LspPosition): Promise<LspTypeHierarchyItem[]> {
    return (
      (await this.request<LspTypeHierarchyItem[]>('textDocument/prepareTypeHierarchy', {
        textDocument: { uri },
        position,
      })) ?? []
    );
  }

  async supertypes(item: LspTypeHierarchyItem): Promise<LspTypeHierarchyItem[]> {
    return (await this.request<LspTypeHierarchyItem[]>('typeHierarchy/supertypes', { item })) ?? [];
  }

  async subtypes(item: LspTypeHierarchyItem): Promise<LspTypeHierarchyItem[]> {
    return (await this.request<LspTypeHierarchyItem[]>('typeHierarchy/subtypes', { item })) ?? [];
  }
}
