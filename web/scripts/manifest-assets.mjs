export const GITHUB_PAGES_FILE_LIMIT = 100 * 1024 * 1024;
export const ASSET_SIZE_WARNING_LIMIT = 85 * 1024 * 1024;

/** Collect every unique asset in a runtime manifest (deduplicated by filename). */
export function collectManifestAssets(manifest) {
  const byFile = new Map();
  const record = (entry, label) => {
    if (!entry || typeof entry !== 'object') {
      throw new Error(`Missing manifest asset entry for ${label}`);
    }
    const existing = byFile.get(entry.file);
    if (existing && (existing.sha256 !== entry.sha256 || existing.size !== entry.size)) {
      throw new Error(`Conflicting manifest entries for asset: ${entry.file}`);
    }
    byFile.set(entry.file, entry);
  };
  for (const [name, entry] of Object.entries(manifest.files ?? {})) {
    record(entry, `files.${name}`);
  }
  for (const [version, entry] of Object.entries(manifest.jdks ?? {})) {
    record(entry, `jdks.${version}`);
  }
  for (const [target, entry] of Object.entries(manifest.languages ?? {})) {
    if (!Array.isArray(entry?.archives) || entry.archives.length === 0) {
      throw new Error(`Language '${target}' must define at least one archive`);
    }
    for (const [index, archive] of entry.archives.entries()) {
      record(archive, `languages.${target}.archives[${index}]`);
    }
  }
  for (const [appId, entry] of Object.entries(manifest.apps ?? {})) {
    record(entry, `apps.${appId}`);
  }
  return [...byFile.values()];
}

/** Validate runtime manifest integrity and GitHub Pages per-file size limits. */
export function validateManifestAssets(
  manifest,
  {
    fileLimit = GITHUB_PAGES_FILE_LIMIT,
    warningLimit = ASSET_SIZE_WARNING_LIMIT,
    warn = console.warn,
  } = {},
) {
  const assets = collectManifestAssets(manifest);
  for (const item of assets) {
    if (
      typeof item.file !== 'string' ||
      !item.file ||
      item.file.includes('/') ||
      item.file.includes('..')
    ) {
      throw new Error(`Invalid manifest asset filename: ${item.file}`);
    }
    if (typeof item.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(item.sha256)) {
      throw new Error(`Invalid SHA-256 digest for asset: ${item.file}`);
    }
    if (!Number.isSafeInteger(item.size) || item.size <= 0) {
      throw new Error(`Invalid size for asset: ${item.file}`);
    }
    if (item.size >= fileLimit) {
      throw new Error(
        `Asset exceeds GitHub's ${(fileLimit / 1024 / 1024).toFixed(0)} MiB file limit: ` +
          `${item.file} (${(item.size / 1024 / 1024).toFixed(1)} MiB)`,
      );
    }
    if (warningLimit > 0 && item.size >= warningLimit) {
      warn(
        `Warning: runtime asset ${item.file} is ${(item.size / 1024 / 1024).toFixed(1)} MiB ` +
          `(approaching GitHub's ${(fileLimit / 1024 / 1024).toFixed(0)} MiB per-file limit).`,
      );
    }
  }
  return assets;
}
