import type { Text } from '@codemirror/state';

export type LspPosition = {
  line: number;
  character: number;
};

export type LspRange = {
  start: LspPosition;
  end: LspPosition;
};

export type LspLocation = {
  uri: string;
  range: LspRange;
};

export type LspDiagnosticRelated = {
  location: LspLocation;
  message: string;
};

export type LspDiagnostic = {
  range: LspRange;
  severity?: 1 | 2 | 3 | 4;
  code?: string | number;
  source?: string;
  message: string;
  relatedInformation?: LspDiagnosticRelated[];
  tags?: number[];
};

export type LspMarkupContent = {
  kind: 'plaintext' | 'markdown';
  value: string;
};

export type LspHover = {
  contents: LspMarkupContent | string | { language: string; value: string };
  range?: LspRange;
};

export type LspTextEdit = {
  range: LspRange;
  newText: string;
};

export type LspWorkspaceEdit = {
  changes?: Record<string, LspTextEdit[]>;
};

export type LspCompletionItem = {
  label: string;
  kind?: number;
  detail?: string;
  documentation?: string | LspMarkupContent;
  sortText?: string;
  insertText?: string;
  insertTextFormat?: 1 | 2;
  additionalTextEdits?: LspTextEdit[];
};

export type LspCompletionList = {
  isIncomplete: boolean;
  items: LspCompletionItem[];
};

export type LspDocumentSymbol = {
  name: string;
  detail?: string;
  kind: number;
  range: LspRange;
  selectionRange: LspRange;
  children?: LspDocumentSymbol[];
};

export type LspSymbolInformation = {
  name: string;
  kind: number;
  location: LspLocation;
  containerName?: string;
};

export type LspCommand = {
  title: string;
  command: string;
  arguments?: unknown[];
};

export type LspCodeAction = {
  title: string;
  kind?: string;
  isPreferred?: boolean;
  edit?: LspWorkspaceEdit;
  command?: LspCommand;
};

export type LspParameterInfo = {
  label: string | [number, number];
  documentation?: string | LspMarkupContent;
};

export type LspSignatureInfo = {
  label: string;
  documentation?: string | LspMarkupContent;
  parameters?: LspParameterInfo[];
  activeParameter?: number;
};

export type LspSignatureHelp = {
  signatures: LspSignatureInfo[];
  activeSignature?: number;
  activeParameter?: number;
};

export type LspSemanticTokens = {
  resultId?: string;
  data: number[];
};

export type LspInlayHint = {
  position: LspPosition;
  label: string | { value: string }[];
  kind?: 1 | 2;
  paddingLeft?: boolean;
  paddingRight?: boolean;
};

export type LspCodeLens = {
  range: LspRange;
  command?: LspCommand;
};

export type LspDocumentHighlight = {
  range: LspRange;
  kind?: 1 | 2 | 3;
};

export type LspFoldingRange = {
  startLine: number;
  startCharacter?: number;
  endLine: number;
  endCharacter?: number;
  kind?: string;
};

export type LspPrepareRename =
  LspRange | { range: LspRange; placeholder: string } | { defaultBehavior: boolean };

export type LspCallHierarchyItem = {
  name: string;
  kind: number;
  detail?: string;
  uri: string;
  range: LspRange;
  selectionRange: LspRange;
  data?: unknown;
};

export type LspCallHierarchyIncoming = {
  from: LspCallHierarchyItem;
  fromRanges: LspRange[];
};

export type LspCallHierarchyOutgoing = {
  to: LspCallHierarchyItem;
  fromRanges: LspRange[];
};

export type LspTypeHierarchyItem = {
  name: string;
  kind: number;
  detail?: string;
  uri: string;
  range: LspRange;
  selectionRange: LspRange;
  data?: unknown;
};

export type JsonRpcMessage = {
  jsonrpc: '2.0';
  id?: number | string | null;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: { code: number; message: string; data?: unknown };
};

export type LspStatus = 'idle' | 'loading' | 'ready' | 'error';

/** Convert a CodeMirror 6 UTF-16 document offset to a 0-based LSP Position. */
export function offsetToLspPosition(doc: Text, offset: number): LspPosition {
  const clamped = Math.max(0, Math.min(offset, doc.length));
  const line = doc.lineAt(clamped);
  return {
    line: line.number - 1,
    character: clamped - line.from,
  };
}

/** Convert a 0-based LSP Position to a clamped CodeMirror 6 UTF-16 document offset. */
export function lspPositionToOffset(doc: Text, pos: LspPosition): number {
  const lineNum = Math.max(1, Math.min(pos.line + 1, doc.lines));
  const line = doc.line(lineNum);
  return Math.max(line.from, Math.min(line.from + pos.character, line.to));
}

/** Build the canonical virtual workspace URI for a Java class name. */
export function classNameToUri(className: string): string {
  const clean = className.trim() || 'Main';
  const rel = clean.replace(/\./g, '/');
  return `file:///workspace/${encodeURI(rel)}.java`;
}

/** Convert a workspace URI back to a simple display filename (`Main.java`). */
export function uriToDisplayName(uri: string): string {
  const stripped = uri.replace(/^file:\/\/\/workspace\//, '');
  const parts = decodeURI(stripped).split('/');
  return parts.at(-1) || 'Main.java';
}

/** Map LSP SymbolKind numeric codes to concise human labels. */
export function symbolKindLabel(kind: number): string {
  switch (kind) {
    case 5:
      return 'class';
    case 6:
      return 'method';
    case 8:
      return 'field';
    case 9:
      return 'constructor';
    case 10:
      return 'enum';
    case 11:
      return 'interface';
    case 13:
      return 'variable';
    default:
      return 'symbol';
  }
}

/** Map LSP CompletionItemKind numeric codes to CodeMirror 6 completion icon types. */
export function completionKindToCm(kind?: number): string {
  switch (kind) {
    case 2:
    case 3:
    case 4:
      return 'method';
    case 5:
    case 10:
      return 'property';
    case 6:
      return 'variable';
    case 7:
      return 'class';
    case 8:
      return 'interface';
    case 9:
      return 'namespace';
    case 13:
      return 'enum';
    case 14:
      return 'keyword';
    case 21:
      return 'constant';
    default:
      return 'text';
  }
}
