import {
  isJavaCompiler,
  isJavaVersion,
  isLanguage,
  type JavaCompiler,
  type JavaVersion,
  type Language,
  type ScalaVersion,
  type SourceFile,
  type Target,
} from '../shared/protocol';

export const MAX_EXTRA_FILES = 16;

export type Draft = {
  source: string;
  className: string;
  example: string;
  files?: SourceFile[];
  activeFile?: number;
};
export type PlaygroundState = {
  language: Language;
  scalaVersion: ScalaVersion;
  javaVersion: JavaVersion;
  javaCompiler: JavaCompiler;
  drafts: Partial<Record<Target, Draft>>;
};
export const storageKey = 'ristretto-playground-source-v2';
export const legacyStorageKey = 'ristretto-playground-source-v1';

/** Protects saved localStorage drafts while viewing an unedited shared `#code=...` URL. */
export class DraftPersistence {
  private dirty: boolean;

  constructor(fromSharedUrl: boolean) {
    this.dirty = !fromSharedUrl;
  }

  get canPersist(): boolean {
    return this.dirty;
  }

  markEdited(): void {
    this.dirty = true;
  }

  shouldRememberBeforeLanguageSwitch(): boolean {
    return this.dirty;
  }

  onLanguageSwitched(): void {
    this.dirty = true;
  }
}

export function sanitizeExtraFiles(raw: unknown): SourceFile[] {
  if (!Array.isArray(raw)) return [];
  const result: SourceFile[] = [];
  for (const item of raw) {
    if (result.length >= MAX_EXTRA_FILES) break;
    if (
      item &&
      typeof item === 'object' &&
      typeof (item as SourceFile).className === 'string' &&
      typeof (item as SourceFile).source === 'string'
    ) {
      result.push({
        className: (item as SourceFile).className,
        source: (item as SourceFile).source,
      });
    }
  }
  return result;
}

/** Invalid or unavailable storage must never prevent editing. */
export function restoreState(raw: string | null, legacy: string | null): PlaygroundState {
  const result: PlaygroundState = {
    language: 'java',
    scalaVersion: '3',
    javaVersion: 25,
    javaCompiler: 'ristretto',
    drafts: {},
  };
  try {
    const saved = parse(raw);
    const old = parse(legacy);
    const version = saved?.javaVersion ?? old?.javaVersion;
    if (isJavaVersion(version)) result.javaVersion = version;
    if (isJavaCompiler(saved?.javaCompiler)) result.javaCompiler = saved.javaCompiler;
    if (isLanguage(saved?.language)) result.language = saved.language;
    if (saved?.scalaVersion === '2.13') result.scalaVersion = '2.13';
    for (const target of ['java', 'kotlin', 'groovy', 'scala2', 'scala3', 'clojure'] as const) {
      const draft = saved?.drafts?.[target] ?? (target === 'java' ? old : undefined);
      if (typeof draft?.source === 'string' && typeof draft?.className === 'string') {
        const entry: Draft = {
          source: draft.source,
          className: draft.className,
          example: typeof draft.example === 'string' ? draft.example : 'hello',
        };
        const files = target === 'java' ? sanitizeExtraFiles(draft.files) : [];
        if (files.length > 0) {
          entry.files = files;
          const active =
            typeof draft.activeFile === 'number' &&
            Number.isInteger(draft.activeFile) &&
            draft.activeFile >= 0 &&
            draft.activeFile <= files.length
              ? draft.activeFile
              : 0;
          entry.activeFile = active;
        }
        result.drafts[target] = entry;
      }
    }
  } catch {
    /* Fall back to the initial examples. */
  }
  return result;
}

function parse(raw: string | null) {
  try {
    return JSON.parse(raw ?? 'null');
  } catch {
    return null;
  }
}
