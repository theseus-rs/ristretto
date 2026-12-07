import { unzipSync } from 'fflate';
import { isLanguageArchiveKey } from './manifest';

export type Tree = { dir?: Record<string, Tree>; source?: Uint8Array };

/** Extract a ZIP archive and merge its entries into an existing WASI VFS directory tree. */
export function mergeArchiveInto(tree: Tree, bytes: Uint8Array): Tree {
  tree.dir ??= Object.create(null);
  for (const [path, source] of Object.entries(unzipSync(bytes))) {
    const names = path.split('/').filter(Boolean);
    if (names.length === 0) continue;
    if (names.some((name) => name === '..' || name === '__proto__'))
      throw new Error('Invalid runtime archive path');
    const isDirectory = path.endsWith('/');
    const dirNames = isDirectory ? names : names.slice(0, -1);
    let directory = tree;
    for (const name of dirNames) {
      const existing = directory.dir![name];
      if (existing) {
        if (!existing.dir) throw new Error(`Conflicting runtime archive path: ${path}`);
        directory = existing;
      } else {
        directory = directory.dir![name] = { dir: Object.create(null) };
      }
    }
    if (!isDirectory) {
      const fileName = names.at(-1)!;
      if (directory.dir![fileName]?.dir)
        throw new Error(`Conflicting runtime archive path: ${path}`);
      directory.dir![fileName] = { source };
    }
  }
  return tree;
}

/** Merge one or more ZIP archives in order into a single WASI VFS directory tree. */
export function mergeArchives(archives: Iterable<Uint8Array>): Tree {
  const tree: Tree = { dir: Object.create(null) };
  for (const bytes of archives) mergeArchiveInto(tree, bytes);
  return tree;
}

/** Extract and merge every language archive asset into the `/languages` directory tree. */
export function extractLanguageTree(assets: Iterable<[string, Uint8Array]>): Tree {
  const archives: Uint8Array[] = [];
  for (const [name, bytes] of assets) {
    if (isLanguageArchiveKey(name)) archives.push(bytes);
  }
  return mergeArchives(archives);
}
