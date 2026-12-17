import {
  symbolKindLabel,
  uriToDisplayName,
  type LspCallHierarchyIncoming,
  type LspCallHierarchyItem,
  type LspCallHierarchyOutgoing,
  type LspCodeAction,
  type LspDiagnostic,
  type LspDocumentSymbol,
  type LspLocation,
  type LspPosition,
  type LspTypeHierarchyItem,
  type LspWorkspaceEdit,
} from './types';

export type ProblemItem = {
  uri: string;
  diagnostic: LspDiagnostic;
  quickFixes: LspCodeAction[];
};

export type OutlineViewMode = 'symbols' | 'references' | 'calls' | 'types';

export type CallHierarchyResult = {
  root: LspCallHierarchyItem;
  incoming: LspCallHierarchyIncoming[];
  outgoing: LspCallHierarchyOutgoing[];
};

export type TypeHierarchyResult = {
  root: LspTypeHierarchyItem;
  supertypes: LspTypeHierarchyItem[];
  subtypes: LspTypeHierarchyItem[];
};

/** Render the compact symbol breadcrumb trail above the Java editor. */
export function renderBreadcrumbs(
  container: HTMLElement,
  fileName: string,
  symbols: LspDocumentSymbol[],
  cursorPos: LspPosition,
  onSelectPosition: (pos: LspPosition) => void,
) {
  container.replaceChildren();
  const trail = findSymbolTrail(symbols, cursorPos);

  const fileBtn = document.createElement('button');
  fileBtn.type = 'button';
  fileBtn.className = 'breadcrumb-item breadcrumb-file';
  fileBtn.textContent = fileName;
  fileBtn.onclick = () => onSelectPosition({ line: 0, character: 0 });
  container.append(fileBtn);

  for (const sym of trail) {
    const sep = document.createElement('span');
    sep.className = 'breadcrumb-sep';
    sep.setAttribute('aria-hidden', 'true');
    sep.textContent = '›';
    container.append(sep);

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'breadcrumb-item';
    btn.dataset.kind = symbolKindLabel(sym.kind);
    btn.textContent = sym.name;
    btn.onclick = () => onSelectPosition(sym.selectionRange.start);
    container.append(btn);
  }
}

function findSymbolTrail(symbols: LspDocumentSymbol[], pos: LspPosition): LspDocumentSymbol[] {
  for (const sym of symbols) {
    if (positionInRange(pos, sym.range.start, sym.range.end)) {
      const childTrail = sym.children?.length ? findSymbolTrail(sym.children, pos) : [];
      return [sym, ...childTrail];
    }
  }
  return [];
}

function positionInRange(pos: LspPosition, start: LspPosition, end: LspPosition): boolean {
  const afterStart =
    pos.line > start.line || (pos.line === start.line && pos.character >= start.character);
  const beforeEnd =
    pos.line < end.line || (pos.line === end.line && pos.character <= end.character);
  return afterStart && beforeEnd;
}

/** Render the Problems panel listing diagnostics across all open Java tabs with quick fixes. */
export function renderProblemsPanel(
  listEl: HTMLElement,
  emptyEl: HTMLElement,
  badgeEl: HTMLElement,
  problems: ProblemItem[],
  lspReady: boolean,
  onNavigate: (loc: LspLocation) => void,
  onApplyEdit: (edit: LspWorkspaceEdit) => void,
) {
  listEl.replaceChildren();
  const errorCount = problems.filter((p) => (p.diagnostic.severity ?? 1) === 1).length;
  const totalCount = problems.length;

  if (totalCount === 0) {
    badgeEl.hidden = true;
    badgeEl.textContent = '';
    badgeEl.dataset.severity = '';
    emptyEl.hidden = false;
    emptyEl.querySelector('p')!.textContent = lspReady
      ? 'No problems detected in your Java workspace.'
      : 'Waiting for Java LSP…';
    return;
  }

  badgeEl.hidden = false;
  badgeEl.textContent = String(totalCount);
  badgeEl.dataset.severity = errorCount > 0 ? 'error' : 'warning';
  emptyEl.hidden = true;

  for (const item of problems) {
    const row = document.createElement('div');
    const sev =
      item.diagnostic.severity === 2
        ? 'warning'
        : item.diagnostic.severity === 3
          ? 'info'
          : 'error';
    row.className = `problem-item problem-${sev}`;

    const mainBtn = document.createElement('button');
    mainBtn.type = 'button';
    mainBtn.className = 'problem-nav';
    mainBtn.onclick = () => onNavigate({ uri: item.uri, range: item.diagnostic.range });

    const sevIcon = document.createElement('span');
    sevIcon.className = 'problem-icon';
    sevIcon.setAttribute('aria-hidden', 'true');
    sevIcon.textContent = sev === 'error' ? '✕' : sev === 'warning' ? '⚠' : 'ℹ';

    const body = document.createElement('span');
    body.className = 'problem-body';

    const msg = document.createElement('span');
    msg.className = 'problem-message';
    msg.textContent = item.diagnostic.message.split('\n')[0] ?? item.diagnostic.message;

    const meta = document.createElement('span');
    meta.className = 'problem-meta';
    const fileLabel = uriToDisplayName(item.uri);
    const locStr = `${fileLabel}:${item.diagnostic.range.start.line + 1}:${item.diagnostic.range.start.character + 1}`;
    meta.textContent = item.diagnostic.code ? `${locStr} · ${item.diagnostic.code}` : locStr;

    body.append(msg, meta);
    mainBtn.append(sevIcon, body);
    row.append(mainBtn);

    const actionable = item.quickFixes.filter((fix) => Boolean(fix.edit));
    if (actionable.length > 0) {
      const actionsRow = document.createElement('div');
      actionsRow.className = 'problem-actions';
      for (const fix of actionable.slice(0, 3)) {
        const fixBtn = document.createElement('button');
        fixBtn.type = 'button';
        fixBtn.className = 'problem-fix-btn';
        fixBtn.textContent = fix.title;
        fixBtn.onclick = () => {
          if (fix.edit) onApplyEdit(fix.edit);
        };
        actionsRow.append(fixBtn);
      }
      row.append(actionsRow);
    }

    listEl.append(row);
  }
}

/** Render the Outline tab body (Symbols, References, Call Hierarchy, or Type Hierarchy). */
export function renderOutlinePanel(
  contentEl: HTMLElement,
  mode: OutlineViewMode,
  state: {
    uri: string;
    symbols: LspDocumentSymbol[];
    references: LspLocation[];
    callHierarchy: CallHierarchyResult | null;
    typeHierarchy: TypeHierarchyResult | null;
    lspReady: boolean;
  },
  onNavigate: (loc: LspLocation) => void,
) {
  contentEl.replaceChildren();

  if (!state.lspReady) {
    contentEl.append(emptyNote('Waiting for Java LSP…'));
    return;
  }

  if (mode === 'symbols') {
    if (state.symbols.length === 0) {
      contentEl.append(emptyNote('No symbols declared in this file.'));
      return;
    }
    const list = document.createElement('ul');
    list.className = 'outline-tree';
    const appendSymbols = (syms: LspDocumentSymbol[], depth: number) => {
      for (const sym of syms) {
        const li = document.createElement('li');
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'outline-row';
        btn.style.paddingLeft = `${10 + depth * 16}px`;
        btn.onclick = () => onNavigate({ uri: state.uri, range: sym.selectionRange });

        const badge = document.createElement('span');
        const kind = symbolKindLabel(sym.kind);
        badge.className = `outline-kind outline-kind-${kind}`;
        badge.textContent = kind.slice(0, 1).toUpperCase();
        badge.title = kind;

        const name = document.createElement('span');
        name.className = 'outline-name';
        name.textContent = sym.name;

        const line = document.createElement('span');
        line.className = 'outline-loc';
        line.textContent = `Ln ${sym.selectionRange.start.line + 1}`;

        btn.append(badge, name, line);
        li.append(btn);
        list.append(li);
        if (sym.children?.length) {
          appendSymbols(sym.children, depth + 1);
        }
      }
    };
    appendSymbols(state.symbols, 0);
    contentEl.append(list);
    return;
  }

  if (mode === 'references') {
    if (state.references.length === 0) {
      contentEl.append(
        emptyNote(
          'Click a reference Code Lens or press Shift+F12 on any symbol to list references.',
        ),
      );
      return;
    }
    const list = document.createElement('ul');
    list.className = 'outline-tree';
    for (const loc of state.references) {
      const li = document.createElement('li');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'outline-row';
      btn.onclick = () => onNavigate(loc);

      const file = document.createElement('span');
      file.className = 'outline-name';
      file.textContent = uriToDisplayName(loc.uri);

      const pos = document.createElement('span');
      pos.className = 'outline-loc';
      pos.textContent = `Ln ${loc.range.start.line + 1}, Col ${loc.range.start.character + 1}`;

      btn.append(file, pos);
      li.append(btn);
      list.append(li);
    }
    contentEl.append(list);
    return;
  }

  if (mode === 'calls') {
    const ch = state.callHierarchy;
    if (!ch) {
      contentEl.append(
        emptyNote(
          'Place the cursor on a method and click Call Hierarchy to inspect callers and callees.',
        ),
      );
      return;
    }
    contentEl.append(
      hierarchySection(
        'Selected Method',
        [
          {
            label: ch.root.name,
            detail: ch.root.detail,
            loc: { uri: ch.root.uri, range: ch.root.selectionRange },
          },
        ],
        onNavigate,
      ),
      hierarchySection(
        `Incoming Calls (${ch.incoming.length})`,
        ch.incoming.map((inc) => ({
          label: inc.from.name,
          detail: inc.from.detail,
          loc: { uri: inc.from.uri, range: inc.fromRanges[0] ?? inc.from.selectionRange },
        })),
        onNavigate,
      ),
      hierarchySection(
        `Outgoing Calls (${ch.outgoing.length})`,
        ch.outgoing.map((out) => ({
          label: out.to.name,
          detail: out.to.detail,
          loc: { uri: out.to.uri, range: out.to.selectionRange },
        })),
        onNavigate,
      ),
    );
    return;
  }

  if (mode === 'types') {
    const th = state.typeHierarchy;
    if (!th) {
      contentEl.append(
        emptyNote(
          'Place the cursor on a class or interface and click Type Hierarchy to inspect supertypes and subtypes.',
        ),
      );
      return;
    }
    contentEl.append(
      hierarchySection(
        'Selected Type',
        [
          {
            label: th.root.name,
            detail: th.root.detail,
            loc: { uri: th.root.uri, range: th.root.selectionRange },
          },
        ],
        onNavigate,
      ),
      hierarchySection(
        `Supertypes (${th.supertypes.length})`,
        th.supertypes.map((sup) => ({
          label: sup.name,
          detail: sup.detail,
          loc: { uri: sup.uri, range: sup.selectionRange },
        })),
        onNavigate,
      ),
      hierarchySection(
        `Subtypes (${th.subtypes.length})`,
        th.subtypes.map((sub) => ({
          label: sub.name,
          detail: sub.detail,
          loc: { uri: sub.uri, range: sub.selectionRange },
        })),
        onNavigate,
      ),
    );
  }
}

function hierarchySection(
  heading: string,
  entries: { label: string; detail?: string; loc: LspLocation }[],
  onNavigate: (loc: LspLocation) => void,
): HTMLElement {
  const section = document.createElement('div');
  section.className = 'hierarchy-section';
  const title = document.createElement('h4');
  title.className = 'hierarchy-heading';
  title.textContent = heading;
  section.append(title);
  if (entries.length === 0) {
    const none = document.createElement('p');
    none.className = 'hierarchy-empty';
    none.textContent = 'None';
    section.append(none);
    return section;
  }
  const list = document.createElement('ul');
  list.className = 'outline-tree';
  for (const entry of entries) {
    const li = document.createElement('li');
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'outline-row';
    btn.onclick = () => onNavigate(entry.loc);

    const name = document.createElement('span');
    name.className = 'outline-name';
    name.textContent = entry.label;

    const detail = document.createElement('span');
    detail.className = 'outline-loc';
    detail.textContent = entry.detail
      ? `${entry.detail} · Ln ${entry.loc.range.start.line + 1}`
      : `${uriToDisplayName(entry.loc.uri)}:${entry.loc.range.start.line + 1}`;

    btn.append(name, detail);
    li.append(btn);
    list.append(li);
  }
  section.append(list);
  return section;
}

function emptyNote(message: string): HTMLElement {
  const div = document.createElement('div');
  div.className = 'empty-bytecode';
  const p = document.createElement('p');
  p.textContent = message;
  div.append(p);
  return div;
}
