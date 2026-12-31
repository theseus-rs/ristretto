export type WindowMeta = {
  id: number;
  title: string;
  x: number;
  y: number;
  width: number;
  height: number;
  visible: boolean;
  decorated: boolean;
  resizable: boolean;
  alwaysOnTop?: boolean;
  kind?: string;
  focused: boolean;
  cursor: string;
  zIndex: number;
};

export type FramePatch = {
  window: number;
  windowWidth: number;
  windowHeight: number;
  x: number;
  y: number;
  width: number;
  height: number;
  rgba: Uint8Array;
};

export type DisplayInputEvent = Record<string, unknown>;

export type DesktopCanvasHostOptions = {
  /** Center primary windows inside the stage and disable titlebar dragging (used by dedicated apps like DOOM). */
  centered?: boolean;
};

type WindowDom = {
  el: HTMLDivElement;
  titleEl: HTMLSpanElement;
  titlebar: HTMLDivElement;
  canvas: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D;
  meta: WindowMeta;
};

// Matches `.awt-titlebar { height: 30px }` + `.awt-window { border: 1px }` in style.css so
// undecorated popups (JPopupMenu / JComboBox) align pixel-for-pixel with decorated canvases.
const DECORATED_CANVAS_OFFSET_X = 1;
const DECORATED_CANVAS_OFFSET_Y = 31;

function isPopupWindow(meta: WindowMeta): boolean {
  return !meta.decorated || meta.kind === 'Popup';
}

const CURSOR_MAP: Record<string, string> = {
  Default: 'default',
  Crosshair: 'crosshair',
  Text: 'text',
  Wait: 'wait',
  Hand: 'pointer',
  Move: 'move',
  NResize: 'n-resize',
  SResize: 's-resize',
  EResize: 'e-resize',
  WResize: 'w-resize',
  NeResize: 'ne-resize',
  NwResize: 'nw-resize',
  SeResize: 'se-resize',
  SwResize: 'sw-resize',
};

function domModifiers(e: MouseEvent | KeyboardEvent): number {
  let m = 0;
  // Bit positions mirror ristretto_types::Modifiers / java.awt.event.InputEvent *_DOWN_MASK.
  // Also infer SHIFT when a shifted printable character arrives without `shiftKey` (e.g. IME or
  // synthetic keyboard events) so X11 keysym translation preserves uppercase letters and symbols.
  if (
    e.shiftKey ||
    ('key' in e && e.key.length === 1 && /[A-Z!@#$%^&*()_+{}|:"<>?~]/.test(e.key))
  ) {
    m |= 1 << 6;
  }
  if (e.ctrlKey) m |= 1 << 7;
  if (e.metaKey) m |= 1 << 8;
  if (e.altKey) m |= 1 << 9;
  if ('buttons' in e) {
    if (e.buttons & 1) m |= 1 << 10;
    if (e.buttons & 4) m |= 1 << 11;
    if (e.buttons & 2) m |= 1 << 12;
  }
  return m;
}

function domMouseButton(btn: number): string {
  if (btn === 1) return 'Middle';
  if (btn === 2) return 'Right';
  return 'Left';
}

const SYMBOL_VK_MAP: Record<string, number> = {
  '!': 0x31,
  '@': 0x32,
  '#': 0x33,
  $: 0x34,
  '%': 0x35,
  '^': 0x36,
  '&': 0x37,
  '*': 0x38,
  '(': 0x39,
  ')': 0x30,
  '-': 0x2d,
  _: 0x2d,
  '=': 0x3d,
  '+': 0x3d,
  '[': 0x5b,
  '{': 0x5b,
  ']': 0x5d,
  '}': 0x5d,
  ';': 0x3b,
  ':': 0x3b,
  "'": 0xde,
  '"': 0xde,
  '`': 0xc0,
  '~': 0xc0,
  '\\': 0x5c,
  '|': 0x5c,
  ',': 0x2c,
  '<': 0x2c,
  '.': 0x2e,
  '>': 0x2e,
  '/': 0x2f,
  '?': 0x2f,
};

const CODE_VK_MAP: Record<string, number> = {
  Space: 0x20,
  Minus: 0x2d,
  Equal: 0x3d,
  BracketLeft: 0x5b,
  BracketRight: 0x5d,
  Backslash: 0x5c,
  Semicolon: 0x3b,
  Quote: 0xde,
  Backquote: 0xc0,
  Comma: 0x2c,
  Period: 0x2e,
  Slash: 0x2f,
};

function domKeyToJavaVk(e: KeyboardEvent): number {
  if (e.key.length === 1) {
    const code = e.key.toUpperCase().charCodeAt(0);
    if ((code >= 65 && code <= 90) || (code >= 48 && code <= 57)) return code;
    if (e.key === ' ') return 0x20;
    const mapped = SYMBOL_VK_MAP[e.key];
    if (mapped !== undefined) return mapped;
  }
  const fnMatch = /^F(\d{1,2})$/.exec(e.key);
  if (fnMatch) {
    const n = Number(fnMatch[1]);
    if (n >= 1 && n <= 12) return 0x6f + n;
  }
  switch (e.key) {
    case 'Enter':
      return 0x0a;
    case 'Backspace':
      return 0x08;
    case 'Tab':
      return 0x09;
    case 'Escape':
      return 0x1b;
    case 'Delete':
      return 0x7f;
    case 'Insert':
      return 0x9b;
    case 'CapsLock':
      return 0x14;
    case 'ArrowLeft':
      return 0x25;
    case 'ArrowUp':
      return 0x26;
    case 'ArrowRight':
      return 0x27;
    case 'ArrowDown':
      return 0x28;
    case 'Home':
      return 0x24;
    case 'End':
      return 0x23;
    case 'PageUp':
      return 0x21;
    case 'PageDown':
      return 0x22;
    case 'Shift':
      return 0x10;
    case 'Control':
      return 0x11;
    case 'Alt':
      return 0x12;
    case 'Meta':
      return 0x9d;
    default: {
      // Fallback to physical KeyboardEvent.code when Alt/Option composes non-ASCII characters
      // (e.g., macOS Option+Space -> U+00A0 or Option+letter while strafing in DOOM).
      if (e.code) {
        if (e.code in CODE_VK_MAP) return CODE_VK_MAP[e.code];
        const letter = /^Key([A-Z])$/.exec(e.code);
        if (letter) return letter[1].charCodeAt(0);
        const digit = /^Digit([0-9])$/.exec(e.code);
        if (digit) return digit[1].charCodeAt(0);
      }
      return e.keyCode || 0;
    }
  }
}

/**
 * Renders floating multi-window AWT/Swing surfaces onto HTML5 `<canvas>` elements and forwards
 * pointer, wheel, keyboard, focus, move, and close events back to the Ristretto worker.
 */
export class DesktopCanvasHost {
  private windows = new Map<number, WindowDom>();
  private focusedId: number | null = null;
  private dragState: {
    id: number;
    startClientX: number;
    startClientY: number;
    originX: number;
    originY: number;
    currentX: number;
    currentY: number;
  } | null = null;
  private pendingMoves = new Map<number, { x: number; y: number; expiresAt: number }>();

  constructor(
    private readonly stage: HTMLElement,
    private readonly onEvent: (event: DisplayInputEvent) => void,
    private readonly onInteraction?: () => void,
    private readonly options: DesktopCanvasHostOptions = {},
  ) {
    if (!this.options.centered) {
      window.addEventListener('pointermove', this.handleWindowDragMove);
      window.addEventListener('pointerup', this.handleWindowDragEnd);
    }
  }

  public syncWindows(list: WindowMeta[]): void {
    const seen = new Set<number>();
    for (const meta of list) {
      seen.add(meta.id);
      let entry = this.windows.get(meta.id);
      if (!entry) {
        entry = this.createWindowDom(meta);
        this.windows.set(meta.id, entry);
        this.stage.appendChild(entry.el);
      }
      this.updateWindowDom(entry, meta);
    }
    for (const [id, entry] of [...this.windows.entries()]) {
      if (!seen.has(id)) {
        entry.el.remove();
        this.windows.delete(id);
        this.pendingMoves.delete(id);
        if (this.focusedId === id) {
          this.focusedId = null;
        }
        if (this.dragState?.id === id) {
          this.dragState = null;
        }
      }
    }
  }

  public applyFrame(patch: FramePatch): void {
    const entry = this.windows.get(patch.window);
    if (!entry) return;
    if (entry.canvas.width !== patch.windowWidth || entry.canvas.height !== patch.windowHeight) {
      entry.canvas.width = Math.max(1, patch.windowWidth);
      entry.canvas.height = Math.max(1, patch.windowHeight);
    }
    if (patch.width <= 0 || patch.height <= 0) return;
    const expected = patch.width * patch.height * 4;
    if (patch.rgba.byteLength < expected) return;
    const clamped = new Uint8ClampedArray(
      patch.rgba.buffer as ArrayBuffer,
      patch.rgba.byteOffset,
      expected,
    );
    const imgData = new ImageData(clamped, patch.width, patch.height);
    entry.ctx.putImageData(imgData, patch.x, patch.y);
  }

  public clear(): void {
    for (const entry of this.windows.values()) {
      entry.el.remove();
    }
    this.windows.clear();
    this.pendingMoves.clear();
    this.dragState = null;
    this.focusedId = null;
  }

  public windowCount(): number {
    return this.windows.size;
  }

  public focusPrimaryCanvas(): void {
    const target =
      (this.focusedId !== null ? this.windows.get(this.focusedId) : undefined) ??
      [...this.windows.values()].find((entry) => entry.meta.visible && !isPopupWindow(entry.meta));
    target?.canvas.focus({ preventScroll: true });
  }

  private createWindowDom(meta: WindowMeta): WindowDom {
    const el = document.createElement('div');
    el.className = 'awt-window';
    el.dataset.windowId = String(meta.id);

    const titlebar = document.createElement('div');
    titlebar.className = 'awt-titlebar';

    const titleEl = document.createElement('span');
    titleEl.className = 'awt-title';
    titleEl.textContent = meta.title || 'Java Window';

    const controls = document.createElement('div');
    controls.className = 'awt-win-controls';
    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'awt-win-btn close';
    closeBtn.title = 'Close window';
    closeBtn.setAttribute('aria-label', 'Close window');
    closeBtn.textContent = '×';
    closeBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      this.onEvent({ type: 'WindowCloseRequested', window: meta.id });
    });
    controls.appendChild(closeBtn);
    titlebar.appendChild(titleEl);
    titlebar.appendChild(controls);

    titlebar.addEventListener('pointerdown', (e) => {
      if ((e.target as HTMLElement).closest('button')) return;
      e.preventDefault();
      this.focusWindow(meta.id);
      const entry = this.windows.get(meta.id);
      entry?.canvas.focus({ preventScroll: true });
      if (this.options.centered) return;
      const current = entry?.meta ?? meta;
      this.dragState = {
        id: meta.id,
        startClientX: e.clientX,
        startClientY: e.clientY,
        originX: current.x,
        originY: current.y,
        currentX: current.x,
        currentY: current.y,
      };
    });

    const canvas = document.createElement('canvas');
    canvas.className = 'awt-canvas';
    canvas.width = Math.max(1, meta.width);
    canvas.height = Math.max(1, meta.height);
    canvas.tabIndex = 0;

    const ctx = canvas.getContext('2d')!;

    const localCoords = (e: MouseEvent) => {
      const rect = canvas.getBoundingClientRect();
      const scaleX = rect.width > 0 ? canvas.width / rect.width : 1;
      const scaleY = rect.height > 0 ? canvas.height / rect.height : 1;
      const x = Math.round((e.clientX - rect.left) * scaleX);
      const y = Math.round((e.clientY - rect.top) * scaleY);
      const cur = this.windows.get(meta.id)?.meta ?? meta;
      return { x, y, screenX: cur.x + x, screenY: cur.y + y };
    };

    canvas.addEventListener('mousedown', (e) => {
      this.onInteraction?.();
      const cur = this.windows.get(meta.id)?.meta ?? meta;
      if (!isPopupWindow(cur)) {
        this.focusWindow(meta.id);
        canvas.focus();
      }
      const c = localCoords(e);
      this.onEvent({
        type: 'MousePressed',
        window: meta.id,
        button: domMouseButton(e.button),
        x: c.x,
        y: c.y,
        screenX: c.screenX,
        screenY: c.screenY,
        clickCount: e.detail || 1,
        modifiers: domModifiers(e),
        timestampMs: Math.round(e.timeStamp),
      });
    });

    canvas.addEventListener('mouseup', (e) => {
      const c = localCoords(e);
      this.onEvent({
        type: 'MouseReleased',
        window: meta.id,
        button: domMouseButton(e.button),
        x: c.x,
        y: c.y,
        screenX: c.screenX,
        screenY: c.screenY,
        clickCount: e.detail || 1,
        modifiers: domModifiers(e),
        timestampMs: Math.round(e.timeStamp),
      });
    });

    canvas.addEventListener('mousemove', (e) => {
      const c = localCoords(e);
      this.onEvent({
        type: 'MouseMoved',
        window: meta.id,
        x: c.x,
        y: c.y,
        screenX: c.screenX,
        screenY: c.screenY,
        modifiers: domModifiers(e),
        timestampMs: Math.round(e.timeStamp),
      });
    });

    canvas.addEventListener('mouseenter', (e) => {
      const c = localCoords(e);
      this.onEvent({
        type: 'MouseEntered',
        window: meta.id,
        x: c.x,
        y: c.y,
        screenX: c.screenX,
        screenY: c.screenY,
        modifiers: domModifiers(e),
        timestampMs: Math.round(e.timeStamp),
      });
    });

    canvas.addEventListener('mouseleave', (e) => {
      const c = localCoords(e);
      this.onEvent({
        type: 'MouseExited',
        window: meta.id,
        x: c.x,
        y: c.y,
        screenX: c.screenX,
        screenY: c.screenY,
        modifiers: domModifiers(e),
        timestampMs: Math.round(e.timeStamp),
      });
    });

    canvas.addEventListener(
      'wheel',
      (e) => {
        e.preventDefault();
        const c = localCoords(e);
        this.onEvent({
          type: 'MouseWheel',
          window: meta.id,
          x: c.x,
          y: c.y,
          screenX: c.screenX,
          screenY: c.screenY,
          deltaX: e.deltaX,
          deltaY: e.deltaY,
          modifiers: domModifiers(e),
          timestampMs: Math.round(e.timeStamp),
        });
      },
      { passive: false },
    );

    canvas.addEventListener('keydown', (e) => {
      if (
        [
          'ArrowUp',
          'ArrowDown',
          'ArrowLeft',
          'ArrowRight',
          'Tab',
          'Backspace',
          ' ',
          'Alt',
        ].includes(e.key) ||
        /^F([1-9]|1[0-2])$/.test(e.key) ||
        e.code === 'Space' ||
        ((e.ctrlKey || e.metaKey) && ['a', 'z', 'y'].includes(e.key.toLowerCase()))
      ) {
        e.preventDefault();
      }
      this.onInteraction?.();
      this.onEvent({
        type: 'KeyPressed',
        window: meta.id,
        keyCode: domKeyToJavaVk(e),
        rawCode: 0,
        keyChar: e.key.length === 1 ? e.key : null,
        modifiers: domModifiers(e),
        timestampMs: Math.round(e.timeStamp),
      });
    });

    canvas.addEventListener('keyup', (e) => {
      this.onEvent({
        type: 'KeyReleased',
        window: meta.id,
        keyCode: domKeyToJavaVk(e),
        rawCode: 0,
        keyChar: e.key.length === 1 ? e.key : null,
        modifiers: domModifiers(e),
        timestampMs: Math.round(e.timeStamp),
      });
    });

    canvas.addEventListener('contextmenu', (e) => e.preventDefault());

    el.appendChild(titlebar);
    el.appendChild(canvas);

    return { el, titleEl, titlebar, canvas, ctx, meta };
  }

  private updateWindowDom(entry: WindowDom, meta: WindowMeta): void {
    const wasVisible = entry.meta.visible;
    const isDragging = this.dragState?.id === meta.id;
    let displayX = meta.x;
    let displayY = meta.y;
    if (isDragging && this.dragState) {
      displayX = this.dragState.currentX;
      displayY = this.dragState.currentY;
    } else {
      const pending = this.pendingMoves.get(meta.id);
      if (pending) {
        if (
          (meta.x === pending.x && meta.y === pending.y) ||
          performance.now() >= pending.expiresAt
        ) {
          this.pendingMoves.delete(meta.id);
        } else {
          displayX = pending.x;
          displayY = pending.y;
        }
      }
    }
    entry.meta = { ...meta, x: displayX, y: displayY };
    const popup = isPopupWindow(meta);
    const centered = Boolean(this.options.centered && !popup);
    const offsetX = meta.decorated ? 0 : DECORATED_CANVAS_OFFSET_X;
    const offsetY = meta.decorated ? 0 : DECORATED_CANVAS_OFFSET_Y;
    entry.el.style.display = meta.visible ? 'flex' : 'none';
    if (centered) {
      entry.el.style.left = '';
      entry.el.style.top = '';
    } else {
      entry.el.style.left = `${Math.max(0, displayX + offsetX)}px`;
      entry.el.style.top = `${Math.max(0, displayY + offsetY)}px`;
    }
    const baseZ = meta.alwaysOnTop || popup ? 1000 : 10;
    entry.el.style.zIndex = String(baseZ + meta.zIndex);
    if (!popup && meta.visible && (meta.focused || (!wasVisible && this.focusedId === null))) {
      this.focusedId = meta.id;
      if (document.activeElement !== entry.canvas) {
        entry.canvas.focus({ preventScroll: true });
      }
    }
    entry.el.classList.toggle('centered', centered);
    entry.el.classList.toggle('focused', !popup && (meta.focused || this.focusedId === meta.id));
    entry.el.classList.toggle('undecorated', !meta.decorated);
    entry.titlebar.style.display = meta.decorated ? 'flex' : 'none';
    entry.titleEl.textContent = meta.title || 'Java Window';
    entry.canvas.style.cursor = CURSOR_MAP[meta.cursor] ?? 'default';
    if (entry.canvas.width !== meta.width || entry.canvas.height !== meta.height) {
      entry.canvas.width = Math.max(1, meta.width);
      entry.canvas.height = Math.max(1, meta.height);
    }
  }

  private focusWindow(id: number): void {
    if (this.focusedId === id) return;
    if (this.focusedId !== null) {
      this.onEvent({ type: 'WindowFocused', window: this.focusedId, focused: false });
    }
    this.focusedId = id;
    this.onEvent({ type: 'WindowFocused', window: id, focused: true });
    for (const [wid, entry] of this.windows) {
      entry.el.classList.toggle('focused', wid === id && !isPopupWindow(entry.meta));
    }
  }

  private handleWindowDragMove = (e: PointerEvent): void => {
    if (!this.dragState) return;
    const entry = this.windows.get(this.dragState.id);
    if (!entry) return;
    const nx = Math.max(
      0,
      this.dragState.originX + Math.round(e.clientX - this.dragState.startClientX),
    );
    const ny = Math.max(
      0,
      this.dragState.originY + Math.round(e.clientY - this.dragState.startClientY),
    );
    this.dragState.currentX = nx;
    this.dragState.currentY = ny;
    entry.meta.x = nx;
    entry.meta.y = ny;
    entry.el.style.left = `${nx}px`;
    entry.el.style.top = `${ny}px`;
  };

  private handleWindowDragEnd = (): void => {
    if (!this.dragState) return;
    const { id, currentX, currentY } = this.dragState;
    this.dragState = null;
    const entry = this.windows.get(id);
    if (entry) {
      entry.meta.x = currentX;
      entry.meta.y = currentY;
      this.pendingMoves.set(id, {
        x: currentX,
        y: currentY,
        expiresAt: performance.now() + 2000,
      });
      this.onEvent({
        type: 'WindowMoved',
        window: id,
        x: currentX,
        y: currentY,
      });
    }
  };
}
