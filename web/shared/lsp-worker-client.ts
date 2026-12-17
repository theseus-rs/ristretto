import lspWorkerScript from './lsp.worker?worker&url';

// Cache the bundled LSP worker script in memory for offline/version-switch reuse.
let lspWorkerUrl: Promise<string> | undefined;

export function loadLspWorker(): Promise<string> {
  if (import.meta.env.DEV) return Promise.resolve(lspWorkerScript);
  return (lspWorkerUrl ??= fetch(lspWorkerScript)
    .then(async (response) => {
      if (!response.ok) {
        throw new Error(`Could not load Java LSP worker (${response.status}).`);
      }
      return URL.createObjectURL(new Blob([await response.text()], { type: 'text/javascript' }));
    })
    .catch((error) => {
      lspWorkerUrl = undefined;
      throw error;
    }));
}
