import type { JavaVersion, ScriptTarget, Target } from './protocol';

export const LANGUAGE_ARCHIVE_PREFIX = 'language/';

export type Asset = {
  file: string;
  sha256: string;
  size: number;
};

export type JdkManifestEntry = Asset & {
  version: string;
};

export type LanguageManifestEntry = {
  version: string;
  javaVersion: number;
  archives: readonly Asset[];
};

export type RuntimeManifest = {
  files: Record<string, Asset>;
  jdks: Record<string, JdkManifestEntry>;
  languages: Record<ScriptTarget, LanguageManifestEntry>;
  apps?: Record<string, Asset>;
};

export function languageArchiveKey(index: number, file: string): string {
  return `${LANGUAGE_ARCHIVE_PREFIX}${index}/${file}`;
}

export function isLanguageArchiveKey(name: string): boolean {
  return name === 'language.zip' || name.startsWith(LANGUAGE_ARCHIVE_PREFIX);
}

/** Resolve all runtime assets required for the chosen Java version and execution target. */
export function resolveRuntimeAssets(
  manifest: RuntimeManifest,
  version: JavaVersion,
  target: Target = 'java',
): [string, Asset][] {
  const jdk = manifest.jdks[String(version)];
  if (!jdk) throw new Error(`Missing JDK manifest entry for Java ${version}`);
  const entries: [string, Asset][] = [...Object.entries(manifest.files), ['jdk.zip', jdk]];
  if (target !== 'java') {
    const language = manifest.languages[target];
    if (!language?.archives?.length)
      throw new Error(`Missing language archives for target: ${target}`);
    for (const [index, archive] of language.archives.entries()) {
      entries.push([languageArchiveKey(index, archive.file), archive]);
    }
  }
  return entries;
}
