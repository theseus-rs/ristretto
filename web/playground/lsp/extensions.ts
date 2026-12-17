import {
  autocompletion,
  type Completion,
  type CompletionContext,
  type CompletionResult,
} from '@codemirror/autocomplete';
import { foldService } from '@codemirror/language';
import { setDiagnostics, type Action, type Diagnostic as CmDiagnostic } from '@codemirror/lint';
import {
  StateEffect,
  StateField,
  type ChangeSpec,
  type Extension,
  type Range as CmRange,
} from '@codemirror/state';
import {
  Decoration,
  EditorView,
  hoverTooltip,
  keymap,
  showTooltip,
  WidgetType,
  type DecorationSet,
  type Tooltip,
} from '@codemirror/view';
import type { JavaLspClient } from './client';
import {
  completionKindToCm,
  lspPositionToOffset,
  offsetToLspPosition,
  type LspCodeAction,
  type LspCodeLens,
  type LspDiagnostic,
  type LspDocumentHighlight,
  type LspFoldingRange,
  type LspHover,
  type LspInlayHint,
  type LspLocation,
  type LspPosition,
  type LspSemanticTokens,
  type LspSignatureHelp,
  type LspTextEdit,
  type LspWorkspaceEdit,
} from './types';

export type LspEditorHost = {
  client: JavaLspClient;
  getActiveUri: () => string;
  isJavaActive: () => boolean;
  isEmbed: () => boolean;
  flushSync: () => void;
  onNavigate: (location: LspLocation) => void;
  onApplyWorkspaceEdit: (edit: LspWorkspaceEdit) => void;
  onRunMain: () => void;
  onShowReferences: (uri: string, position: LspPosition) => void;
  onRequestRename: (view: EditorView) => void;
  onFormatDocument: (view: EditorView) => void;
};

// --- State Effects ---
export const setSemanticTokensEffect = StateEffect.define<LspSemanticTokens | null>();
export const setInlayHintsEffect = StateEffect.define<LspInlayHint[]>();
export const setCodeLensesEffect = StateEffect.define<LspCodeLens[]>();
export const setHighlightsEffect = StateEffect.define<LspDocumentHighlight[]>();
export const setSignatureHelpEffect = StateEffect.define<{
  pos: number;
  help: LspSignatureHelp;
} | null>();
export const setFoldingRangesEffect = StateEffect.define<LspFoldingRange[]>();

const SEMANTIC_TOKEN_CLASSES = [
  'cm-lsp-sem-keyword',
  'cm-lsp-sem-type',
  'cm-lsp-sem-method',
  'cm-lsp-sem-property',
  'cm-lsp-sem-variable',
  'cm-lsp-sem-string',
  'cm-lsp-sem-number',
  'cm-lsp-sem-comment',
  'cm-lsp-sem-operator',
];

// --- Widgets (rendered via CSS `attr(...)` so editor `textContent` stays 100% pure Java source) ---

class InlayHintWidget extends WidgetType {
  constructor(
    private readonly text: string,
    private readonly kind: 1 | 2,
    private readonly padLeft: boolean,
    private readonly padRight: boolean,
  ) {
    super();
  }

  eq(other: InlayHintWidget): boolean {
    return (
      other.text === this.text &&
      other.kind === this.kind &&
      other.padLeft === this.padLeft &&
      other.padRight === this.padRight
    );
  }

  toDOM(): HTMLElement {
    const span = document.createElement('span');
    span.className = `cm-lsp-inlay-hint ${this.kind === 2 ? 'cm-lsp-inlay-param' : 'cm-lsp-inlay-type'}`;
    span.dataset.hint = `${this.padLeft ? ' ' : ''}${this.text}${this.padRight ? ' ' : ''}`;
    span.setAttribute('aria-hidden', 'true');
    return span;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

class CodeLensWidget extends WidgetType {
  constructor(
    private readonly lenses: LspCodeLens[],
    private readonly indent: string,
    private readonly onRunMain: () => void,
    private readonly onShowReferences: (uri: string, pos: LspPosition) => void,
  ) {
    super();
  }

  eq(other: CodeLensWidget): boolean {
    if (other.indent !== this.indent || other.lenses.length !== this.lenses.length) return false;
    return this.lenses.every((lens, i) => {
      const o = other.lenses[i];
      return (
        o?.command?.title === lens.command?.title &&
        o?.command?.command === lens.command?.command &&
        o?.range.start.line === lens.range.start.line
      );
    });
  }

  toDOM(): HTMLElement {
    const bar = document.createElement('div');
    bar.className = 'cm-lsp-codelens-bar';
    bar.style.paddingLeft = `calc(8px + ${this.indent.length}ch)`;
    for (const lens of this.lenses) {
      const cmd = lens.command;
      if (!cmd) continue;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className =
        cmd.command === 'ristretto.run'
          ? 'cm-lsp-codelens-btn cm-lsp-codelens-run'
          : 'cm-lsp-codelens-btn';
      // Visual label rendered via CSS `::before { content: attr(data-label); }` so editor
      // `textContent` stays strictly equal to the Java source code.
      btn.dataset.label = cmd.title;
      btn.setAttribute('aria-label', cmd.title);
      btn.title = cmd.title;
      btn.addEventListener('mousedown', (event) => {
        event.preventDefault();
        event.stopPropagation();
      });
      btn.addEventListener('click', (event) => {
        event.preventDefault();
        event.stopPropagation();
        if (cmd.command === 'ristretto.run') {
          this.onRunMain();
        } else if (cmd.command === 'ristretto.showReferences' && cmd.arguments?.length) {
          const [uri, pos] = cmd.arguments as [string, LspPosition];
          this.onShowReferences(uri, pos);
        }
      });
      bar.append(btn);
    }
    return bar;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

// --- StateFields ---

const semanticTokensField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(decos, tr) {
    let next = tr.docChanged ? decos.map(tr.changes) : decos;
    for (const effect of tr.effects) {
      if (effect.is(setSemanticTokensEffect)) {
        const tokens = effect.value;
        if (!tokens || tokens.data.length === 0) {
          next = Decoration.none;
          continue;
        }
        const ranges: CmRange<Decoration>[] = [];
        let line = 0;
        let char = 0;
        for (let i = 0; i + 4 < tokens.data.length; i += 5) {
          const dLine = tokens.data[i];
          const dChar = tokens.data[i + 1];
          const len = tokens.data[i + 2];
          const typeIdx = tokens.data[i + 3];
          line += dLine;
          char = dLine === 0 ? char + dChar : dChar;
          // Apply semantic refinement only for types, methods, properties, and variables
          // so base syntax highlighting stays snappy for keywords/strings/comments.
          if (typeIdx < 1 || typeIdx > 4) continue;
          const cls = SEMANTIC_TOKEN_CLASSES[typeIdx];
          if (!cls || line + 1 > tr.state.doc.lines) continue;
          const lineInfo = tr.state.doc.line(line + 1);
          const from = Math.min(lineInfo.from + char, lineInfo.to);
          const to = Math.min(from + len, lineInfo.to);
          if (from < to) {
            ranges.push(Decoration.mark({ class: cls }).range(from, to));
          }
        }
        next = Decoration.set(ranges, true);
      }
    }
    return next;
  },
  provide: (f) => EditorView.decorations.from(f),
});

const inlayHintsField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(decos, tr) {
    let next = tr.docChanged ? decos.map(tr.changes) : decos;
    for (const effect of tr.effects) {
      if (effect.is(setInlayHintsEffect)) {
        const hints = effect.value;
        if (hints.length === 0) {
          next = Decoration.none;
          continue;
        }
        const ranges: CmRange<Decoration>[] = [];
        for (const hint of hints) {
          const pos = lspPositionToOffset(tr.state.doc, hint.position);
          const label =
            typeof hint.label === 'string'
              ? hint.label
              : hint.label.map((part) => part.value).join('');
          if (!label) continue;
          ranges.push(
            Decoration.widget({
              widget: new InlayHintWidget(
                label,
                hint.kind ?? 1,
                Boolean(hint.paddingLeft),
                Boolean(hint.paddingRight),
              ),
              side: hint.kind === 2 ? -1 : 1,
            }).range(pos),
          );
        }
        next = Decoration.set(ranges, true);
      }
    }
    return next;
  },
  provide: (f) => EditorView.decorations.from(f),
});

function createCodeLensField(host: LspEditorHost) {
  return StateField.define<DecorationSet>({
    create: () => Decoration.none,
    update(decos, tr) {
      let next = tr.docChanged ? decos.map(tr.changes) : decos;
      for (const effect of tr.effects) {
        if (effect.is(setCodeLensesEffect)) {
          const lenses = effect.value;
          if (lenses.length === 0 || host.isEmbed()) {
            next = Decoration.none;
            continue;
          }
          const byLine = new Map<number, LspCodeLens[]>();
          for (const lens of lenses) {
            const list = byLine.get(lens.range.start.line) ?? [];
            list.push(lens);
            byLine.set(lens.range.start.line, list);
          }
          const ranges: CmRange<Decoration>[] = [];
          for (const [lineIdx, lineLenses] of [...byLine.entries()].sort((a, b) => a[0] - b[0])) {
            if (lineIdx + 1 > tr.state.doc.lines) continue;
            const lineInfo = tr.state.doc.line(lineIdx + 1);
            const indent = lineInfo.text.match(/^[\t ]*/)?.[0] ?? '';
            ranges.push(
              Decoration.widget({
                widget: new CodeLensWidget(
                  lineLenses,
                  indent,
                  host.onRunMain,
                  host.onShowReferences,
                ),
                block: true,
                side: -1,
              }).range(lineInfo.from),
            );
          }
          next = Decoration.set(ranges, true);
        }
      }
      return next;
    },
    provide: (f) => EditorView.decorations.from(f),
  });
}

const highlightsField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(decos, tr) {
    let next = tr.docChanged ? decos.map(tr.changes) : decos;
    for (const effect of tr.effects) {
      if (effect.is(setHighlightsEffect)) {
        const items = effect.value;
        const ranges: CmRange<Decoration>[] = [];
        for (const h of items) {
          const from = lspPositionToOffset(tr.state.doc, h.range.start);
          const to = lspPositionToOffset(tr.state.doc, h.range.end);
          if (from < to) {
            ranges.push(
              Decoration.mark({
                class:
                  h.kind === 3 ? 'cm-lsp-highlight cm-lsp-highlight-write' : 'cm-lsp-highlight',
              }).range(from, to),
            );
          }
        }
        next = Decoration.set(ranges, true);
      }
    }
    return next;
  },
  provide: (f) => EditorView.decorations.from(f),
});

const signatureHelpField = StateField.define<Tooltip | null>({
  create: () => null,
  update(tooltip, tr) {
    let next = tooltip;
    if (tr.docChanged && next) {
      next = { ...next, pos: tr.changes.mapPos(next.pos) };
    }
    for (const effect of tr.effects) {
      if (effect.is(setSignatureHelpEffect)) {
        const payload = effect.value;
        if (!payload || payload.help.signatures.length === 0) {
          next = null;
          continue;
        }
        next = {
          pos: Math.min(payload.pos, tr.state.doc.length),
          above: true,
          strictSide: false,
          arrow: false,
          create: () => ({ dom: renderSignatureHelpDom(payload.help) }),
        };
      }
    }
    return next;
  },
  provide: (f) => showTooltip.from(f),
});

const foldingRangesField = StateField.define<LspFoldingRange[]>({
  create: () => [],
  update(ranges, tr) {
    let next = ranges;
    for (const effect of tr.effects) {
      if (effect.is(setFoldingRangesEffect)) {
        next = effect.value;
      }
    }
    return next;
  },
});

const lspFoldService = foldService.of((state, lineStart) => {
  const ranges = state.field(foldingRangesField, false);
  if (!ranges || ranges.length === 0) return null;
  const lineNum = state.doc.lineAt(lineStart).number - 1;
  const match = ranges.find((r) => r.startLine === lineNum && r.endLine > r.startLine);
  if (!match) return null;
  const startLine = state.doc.line(match.startLine + 1);
  const endLine = state.doc.line(Math.min(match.endLine + 1, state.doc.lines));
  return { from: startLine.to, to: endLine.to };
});

// --- Helpers for applying Diagnostics, TextEdits, Hover & Signature DOM ---

export function applyLspDiagnostics(
  view: EditorView,
  diagnostics: LspDiagnostic[],
  quickFixesByDiagIndex: Map<number, LspCodeAction[]>,
  onApplyWorkspaceEdit: (edit: LspWorkspaceEdit) => void,
) {
  const doc = view.state.doc;
  const cmDiags: CmDiagnostic[] = diagnostics.map((diag, idx) => {
    const from = lspPositionToOffset(doc, diag.range.start);
    let to = lspPositionToOffset(doc, diag.range.end);
    if (to <= from && from < doc.length) {
      to = Math.min(from + 1, doc.length);
    }
    const severity =
      diag.severity === 2
        ? 'warning'
        : diag.severity === 3 || diag.severity === 4
          ? 'info'
          : 'error';
    const fixes = quickFixesByDiagIndex.get(idx) ?? [];
    const actions: Action[] = fixes
      .filter((fix) => Boolean(fix.edit))
      .map((fix) => ({
        name: fix.title,
        apply: () => {
          if (fix.edit) onApplyWorkspaceEdit(fix.edit);
        },
      }));
    return {
      from,
      to,
      severity,
      source: diag.code ? `ristretto[${diag.code}]` : 'ristretto',
      message: diag.message,
      actions: actions.length > 0 ? actions : undefined,
    };
  });
  view.dispatch(setDiagnostics(view.state, cmDiags));
}

export function lspTextEditsToChanges(
  doc: EditorView['state']['doc'],
  edits: LspTextEdit[],
): ChangeSpec[] {
  return edits
    .map((edit) => ({
      from: lspPositionToOffset(doc, edit.range.start),
      to: lspPositionToOffset(doc, edit.range.end),
      insert: edit.newText,
    }))
    .sort((a, b) => a.from - b.from);
}

function renderHoverDom(hover: LspHover): HTMLElement {
  const dom = document.createElement('div');
  dom.className = 'cm-lsp-hover';
  const raw =
    typeof hover.contents === 'string'
      ? hover.contents
      : 'value' in hover.contents
        ? hover.contents.value
        : '';
  const codeBlockMatch = raw.match(/^```java\n([\s\S]*?)\n```(?:\n\n---\n\n([\s\S]*))?$/);
  if (codeBlockMatch) {
    const pre = document.createElement('pre');
    pre.className = 'cm-lsp-hover-sig';
    pre.textContent = codeBlockMatch[1];
    dom.append(pre);
    if (codeBlockMatch[2]) {
      const docDiv = document.createElement('div');
      docDiv.className = 'cm-lsp-hover-doc';
      docDiv.textContent = codeBlockMatch[2];
      dom.append(docDiv);
    }
  } else {
    const pre = document.createElement('pre');
    pre.className = 'cm-lsp-hover-sig';
    pre.textContent = raw;
    dom.append(pre);
  }
  return dom;
}

function renderSignatureHelpDom(help: LspSignatureHelp): HTMLElement {
  const dom = document.createElement('div');
  dom.className = 'cm-lsp-signature';
  const activeSig = help.signatures[help.activeSignature ?? 0] ?? help.signatures[0];
  if (!activeSig) return dom;

  const activeParamIdx = help.activeParameter ?? activeSig.activeParameter ?? 0;
  const line = document.createElement('code');
  line.className = 'cm-lsp-signature-label';

  const openIdx = activeSig.label.indexOf('(');
  const closeIdx = activeSig.label.lastIndexOf(')');
  if (openIdx >= 0 && closeIdx > openIdx && activeSig.parameters?.length) {
    line.append(document.createTextNode(activeSig.label.slice(0, openIdx + 1)));
    activeSig.parameters.forEach((param, idx) => {
      if (idx > 0) line.append(document.createTextNode(', '));
      const text =
        typeof param.label === 'string'
          ? param.label
          : activeSig.label.slice(param.label[0], param.label[1]);
      if (idx === activeParamIdx) {
        const strong = document.createElement('strong');
        strong.className = 'cm-lsp-signature-active';
        strong.textContent = text;
        line.append(strong);
      } else {
        line.append(document.createTextNode(text));
      }
    });
    line.append(document.createTextNode(activeSig.label.slice(closeIdx)));
  } else {
    line.textContent = activeSig.label;
  }
  dom.append(line);
  if (help.signatures.length > 1) {
    const count = document.createElement('span');
    count.className = 'cm-lsp-signature-count';
    count.textContent = ` (${(help.activeSignature ?? 0) + 1}/${help.signatures.length})`;
    dom.append(count);
  }
  return dom;
}

// --- Main Extension Bundle ---

export function createJavaLspExtensions(host: LspEditorHost): Extension[] {
  const completionSource = async (context: CompletionContext): Promise<CompletionResult | null> => {
    if (!host.isJavaActive() || !host.client.isReady) return null;
    const word = context.matchBefore(/[A-Za-z0-9_$]*/);
    const charBefore =
      context.pos > 0 ? context.state.doc.sliceString(context.pos - 1, context.pos) : '';
    const triggeredByDot = charBefore === '.' || charBefore === '@';
    if (!context.explicit && !triggeredByDot && (!word || word.from === word.to)) {
      return null;
    }

    host.flushSync();
    const pos = offsetToLspPosition(context.state.doc, context.pos);
    const uri = host.getActiveUri();
    const items = await host.client.completion(uri, pos);
    if (items.length === 0) return null;

    const options: Completion[] = items.map((item, idx) => {
      const hasSnippetPlaceholder = item.insertTextFormat === 2 && item.insertText?.includes('$0');
      const plainInsert = item.insertText ? item.insertText.replace('$0', '') : item.label;
      return {
        label: item.label,
        type: completionKindToCm(item.kind),
        detail: item.detail,
        info:
          typeof item.documentation === 'string' ? item.documentation : item.documentation?.value,
        boost: -idx,
        apply: (view, _completion, from, to) => {
          const changes: ChangeSpec[] = [{ from, to, insert: plainInsert }];
          let extraOffset = 0;
          if (item.additionalTextEdits?.length) {
            for (const edit of item.additionalTextEdits) {
              const eFrom = lspPositionToOffset(view.state.doc, edit.range.start);
              const eTo = lspPositionToOffset(view.state.doc, edit.range.end);
              changes.push({ from: eFrom, to: eTo, insert: edit.newText });
              if (eTo <= from) {
                extraOffset += edit.newText.length - (eTo - eFrom);
              }
            }
          }
          const cursorRel = hasSnippetPlaceholder
            ? item.insertText!.indexOf('$0')
            : plainInsert.length;
          const anchor = from + extraOffset + cursorRel;
          view.dispatch({
            changes,
            selection: { anchor },
          });
        },
      };
    });

    return {
      from: word ? word.from : context.pos,
      options,
      validFor: /^[A-Za-z0-9_$]*$/,
    };
  };

  const lspHover = hoverTooltip(
    async (view, pos) => {
      if (!host.isJavaActive() || !host.client.isReady) return null;
      host.flushSync();
      const lspPos = offsetToLspPosition(view.state.doc, pos);
      const hover = await host.client.hover(host.getActiveUri(), lspPos);
      if (!hover) return null;
      const from = hover.range ? lspPositionToOffset(view.state.doc, hover.range.start) : pos;
      const to = hover.range ? lspPositionToOffset(view.state.doc, hover.range.end) : pos;
      return {
        pos: from,
        end: to,
        above: true,
        create: () => ({ dom: renderHoverDom(hover) }),
      };
    },
    { hoverTime: 300 },
  );

  const cmdClickGoto = EditorView.domEventHandlers({
    mousedown: (event, view) => {
      if (!host.isJavaActive() || !host.client.isReady) return false;
      if (!(event.metaKey || event.ctrlKey) || event.button !== 0) return false;
      const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
      if (pos === null) return false;
      event.preventDefault();
      host.flushSync();
      const lspPos = offsetToLspPosition(view.state.doc, pos);
      void host.client.definition(host.getActiveUri(), lspPos).then((loc) => {
        if (loc) host.onNavigate(loc);
      });
      return true;
    },
  });

  const lspKeymap = keymap.of([
    {
      key: 'F12',
      run: (view) => {
        if (!host.isJavaActive() || !host.client.isReady) return false;
        host.flushSync();
        const lspPos = offsetToLspPosition(view.state.doc, view.state.selection.main.head);
        void host.client.definition(host.getActiveUri(), lspPos).then((loc) => {
          if (loc) host.onNavigate(loc);
        });
        return true;
      },
    },
    {
      key: 'Shift-F12',
      run: (view) => {
        if (!host.isJavaActive() || !host.client.isReady) return false;
        host.flushSync();
        const lspPos = offsetToLspPosition(view.state.doc, view.state.selection.main.head);
        host.onShowReferences(host.getActiveUri(), lspPos);
        return true;
      },
    },
    {
      key: 'F2',
      run: (view) => {
        if (!host.isJavaActive() || !host.client.isReady) return false;
        host.flushSync();
        host.onRequestRename(view);
        return true;
      },
    },
    {
      key: 'Shift-Alt-f',
      run: (view) => {
        if (!host.isJavaActive() || !host.client.isReady) return false;
        host.onFormatDocument(view);
        return true;
      },
    },
  ]);

  return [
    autocompletion({
      override: [completionSource],
      activateOnTyping: true,
      maxRenderedOptions: 40,
    }),
    lspHover,
    cmdClickGoto,
    lspKeymap,
    semanticTokensField,
    inlayHintsField,
    createCodeLensField(host),
    highlightsField,
    signatureHelpField,
    foldingRangesField,
    lspFoldService,
  ];
}
