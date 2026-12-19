import type { JavaVersion, Target } from './protocol';
import { resolveRuntimeAssets, type Asset, type RuntimeManifest } from './manifest';

export const RUNTIME_CACHE_NAME = 'ristretto-playground-assets-v2';

export type Progress = { loaded: number; total: number };

export type AssetCache = Pick<Cache, 'match' | 'put' | 'delete'>;

export type AssetCacheStorage = {
  open(cacheName: string): Promise<AssetCache>;
};

export type RuntimeLoaderOptions = {
  manifest: RuntimeManifest;
  assetRoot: URL;
  cacheName?: string;
  fetchImpl?: typeof fetch;
  cacheStorage?: AssetCacheStorage | null;
};

/** Create a verified, cached runtime asset loader for a manifest and asset root URL. */
export function createRuntimeLoader({
  manifest,
  assetRoot,
  cacheName = RUNTIME_CACHE_NAME,
  fetchImpl,
  cacheStorage,
}: RuntimeLoaderOptions) {
  const retained = new Map<string, Promise<Uint8Array<ArrayBuffer>>>();

  async function fetchAsset(entry: Asset, report: (size: number) => void) {
    let cache: AssetCache | undefined;
    try {
      const storage =
        cacheStorage === null
          ? undefined
          : (cacheStorage ?? (typeof caches !== 'undefined' ? caches : undefined));
      cache = await storage?.open(cacheName);
    } catch {
      /* Browser storage is optional. */
    }
    const url = new URL(entry.file, assetRoot).href;
    let response: Response | undefined;
    try {
      response = await cache?.match(url);
    } catch {
      /* Fetch when cache reads fail. */
    }
    const cached = !!response;
    response ??= await (fetchImpl ?? fetch)(url);
    if (!response.ok) throw new Error(`Could not load runtime (${response.status}). Try again.`);
    const chunks: Uint8Array[] = [];
    const reader = response.body?.getReader();
    if (!reader) throw new Error('The browser could not read a runtime asset.');
    let size = 0;
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      chunks.push(value);
      size += value.byteLength;
      report(size);
    }
    const bytes = new Uint8Array(size);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.length;
    }
    const digest = await crypto.subtle.digest('SHA-256', bytes);
    const hash = [...new Uint8Array(digest)]
      .map((byte) => byte.toString(16).padStart(2, '0'))
      .join('');
    if (size !== entry.size || hash !== entry.sha256) {
      try {
        await cache?.delete(url);
      } catch {
        /* Retry can fetch a fresh asset. */
      }
      throw new Error('The downloaded runtime was incomplete. Try again.');
    }
    if (!cached) {
      try {
        await cache?.put(url, new Response(bytes));
      } catch {
        /* Continue without persistent cache. */
      }
    }
    return bytes;
  }

  /** Fetch only the selected JDK and share verified WASM and language assets across targets. */
  async function loadRuntime(
    version: JavaVersion,
    onProgress: (progress: Progress) => void,
    target: Target = 'java',
  ): Promise<[string, Uint8Array<ArrayBuffer>][]> {
    const entries = resolveRuntimeAssets(manifest, version, target);
    const loaded = new Map<string, number>();
    const total = entries.reduce((sum, [, entry]) => sum + entry.size, 0);
    return Promise.all(
      entries.map(async ([name, entry]) => {
        const report = (size: number) => {
          loaded.set(name, size);
          onProgress({ loaded: [...loaded.values()].reduce((a, b) => a + b, 0), total });
        };
        let asset = retained.get(entry.sha256);
        if (!asset) {
          asset = fetchAsset(entry, report).catch((error) => {
            retained.delete(entry.sha256);
            throw error;
          });
          retained.set(entry.sha256, asset);
        }
        const bytes = await asset;
        report(bytes.length);
        return [name, bytes] as [string, Uint8Array<ArrayBuffer>];
      }),
    );
  }

  /** Fetch and SHA-256 verify an optional bundled desktop application asset (such as JPC + DOOM). */
  async function loadAppAsset(
    appId: string,
    onProgress: (progress: Progress) => void,
  ): Promise<Uint8Array<ArrayBuffer>> {
    const entry = manifest.apps?.[appId];
    if (!entry) throw new Error(`Missing bundled app asset: ${appId}`);
    const report = (size: number) => onProgress({ loaded: size, total: entry.size });
    let asset = retained.get(entry.sha256);
    if (!asset) {
      asset = fetchAsset(entry, report).catch((error) => {
        retained.delete(entry.sha256);
        throw error;
      });
      retained.set(entry.sha256, asset);
    }
    const bytes = await asset;
    report(bytes.length);
    return bytes;
  }

  return { loadRuntime, loadAppAsset };
}
