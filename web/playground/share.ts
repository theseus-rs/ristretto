import { deflateSync, inflateSync } from 'fflate';
import {
  JAVA_25,
  isJavaCompiler,
  isJavaVersion,
  isLanguage,
  type JavaCompiler,
  type JavaVersion,
  type Language,
  type ScalaVersion,
  type SourceFile,
} from '../shared/protocol';
import { sanitizeExtraFiles } from './state';

export const SHARE_HASH_PREFIX = '#code=';
const MAX_ENCODED_LENGTH = 64 * 1024;
const MAX_DECODED_BYTES = 256 * 1024;

export type SharedState = {
  language: Language;
  scalaVersion?: ScalaVersion;
  javaVersion?: JavaVersion;
  javaCompiler?: JavaCompiler;
  className?: string;
  source: string;
  files?: SourceFile[];
};

export type EmbedOptions = {
  embed: boolean;
  autorun: boolean;
};

type WirePayload = {
  v: 1;
  l: Language;
  s?: ScalaVersion;
  j?: JavaVersion;
  k?: JavaCompiler;
  c?: string;
  src: string;
  f?: SourceFile[];
};

function toBase64Url(bytes: Uint8Array): string {
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

function fromBase64Url(text: string): Uint8Array | undefined {
  if (!text || text.length > MAX_ENCODED_LENGTH || !/^[A-Za-z0-9\-_]+$/.test(text)) {
    return undefined;
  }
  const padded =
    text.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (text.length % 4)) % 4);
  try {
    const binary = atob(padded);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) {
      bytes[i] = binary.charCodeAt(i);
    }
    return bytes;
  } catch {
    return undefined;
  }
}

export function encodeShareHash(state: SharedState): string {
  const payload: WirePayload = {
    v: 1,
    l: state.language,
    src: state.source,
  };
  if (state.language === 'scala' && state.scalaVersion && state.scalaVersion !== '3') {
    payload.s = state.scalaVersion;
  }
  if (state.language === 'java') {
    if (state.javaVersion && state.javaVersion !== JAVA_25) {
      payload.j = state.javaVersion;
    }
    if (state.javaCompiler && state.javaCompiler !== 'ristretto') {
      payload.k = state.javaCompiler;
    }
    if (state.className && state.className !== 'Main') {
      payload.c = state.className;
    }
    const files = sanitizeExtraFiles(state.files);
    if (files.length > 0) {
      payload.f = files;
    }
  }
  const encoded = new TextEncoder().encode(JSON.stringify(payload));
  const compressed = deflateSync(encoded, { level: 9 });
  return `${SHARE_HASH_PREFIX}${toBase64Url(compressed)}`;
}

export function decodeShareHash(hash: string): SharedState | undefined {
  if (!hash.startsWith(SHARE_HASH_PREFIX)) return undefined;
  const bytes = fromBase64Url(hash.slice(SHARE_HASH_PREFIX.length));
  if (!bytes) return undefined;
  try {
    const inflated = inflateSync(bytes);
    if (inflated.byteLength > MAX_DECODED_BYTES) return undefined;
    const parsed = JSON.parse(new TextDecoder().decode(inflated)) as Partial<WirePayload>;
    if (!parsed || parsed.v !== 1 || !isLanguage(parsed.l) || typeof parsed.src !== 'string') {
      return undefined;
    }
    const result: SharedState = {
      language: parsed.l,
      source: parsed.src,
    };
    if (parsed.l === 'scala') {
      result.scalaVersion = parsed.s === '2.13' ? '2.13' : '3';
    }
    if (parsed.l === 'java') {
      result.javaVersion = isJavaVersion(parsed.j) ? parsed.j : JAVA_25;
      if (isJavaCompiler(parsed.k) && parsed.k !== 'ristretto') {
        result.javaCompiler = parsed.k;
      }
      result.className = typeof parsed.c === 'string' && parsed.c.trim() ? parsed.c : 'Main';
      const files = sanitizeExtraFiles(parsed.f);
      if (files.length > 0) {
        result.files = files;
      }
    }
    return result;
  } catch {
    return undefined;
  }
}

export function parseEmbedOptions(search: string): EmbedOptions {
  const params = new URLSearchParams(search);
  const flag = (name: string) => {
    const value = params.get(name);
    return value === '1' || value === 'true';
  };
  return {
    embed: flag('embed'),
    autorun: flag('autorun'),
  };
}

export function buildShareUrl(
  baseHref: string,
  state: SharedState,
  options: { embed?: boolean; autorun?: boolean } = {},
): string {
  const url = new URL(baseHref);
  url.searchParams.delete('embed');
  url.searchParams.delete('autorun');
  if (options.embed) url.searchParams.set('embed', '1');
  if (options.autorun) url.searchParams.set('autorun', '1');
  url.hash = encodeShareHash(state);
  return url.toString();
}

export function buildEmbedHtml(embedUrl: string): string {
  const escaped = embedUrl
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
  return `<iframe src="${escaped}" width="100%" height="500" loading="lazy" style="border: 1px solid #dce4d9; border-radius: 8px;" title="Ristretto JVM Playground"></iframe>`;
}
