import type { JavaVersion, Target } from './protocol';
import manifest from '../generated/runtime-manifest.json';
import { createRuntimeLoader, type Progress } from './assets';

const loader = createRuntimeLoader({
  manifest,
  assetRoot: new URL(`${import.meta.env.BASE_URL}runtime/`, location.origin),
});

/** Fetch only the selected JDK and share verified WASM and language assets across targets. */
export function loadRuntime(
  version: JavaVersion,
  onProgress: (progress: Progress) => void,
  target: Target = 'java',
) {
  return loader.loadRuntime(version, onProgress, target);
}

/** Fetch and verify a bundled desktop application archive (e.g. JPC + FreeDOS + Shareware DOOM). */
export function loadAppAsset(appId: string, onProgress: (progress: Progress) => void) {
  return loader.loadAppAsset(appId, onProgress);
}
