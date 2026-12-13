const STANDARD_COLORS = [
  'black',
  'red',
  'green',
  'yellow',
  'blue',
  'magenta',
  'cyan',
  'white',
] as const;

const BRIGHT_COLORS = [
  'bright-black',
  'bright-red',
  'bright-green',
  'bright-yellow',
  'bright-blue',
  'bright-magenta',
  'bright-cyan',
  'bright-white',
] as const;

export type AnsiNamedColor = (typeof STANDARD_COLORS)[number] | (typeof BRIGHT_COLORS)[number];

export type AnsiColorValue =
  { kind: 'named'; name: AnsiNamedColor } | { kind: 'rgb'; value: string };

export type AnsiStyle = {
  fg?: AnsiColorValue;
  bg?: AnsiColorValue;
  bold?: boolean;
  dim?: boolean;
  italic?: boolean;
  underline?: boolean;
  strikethrough?: boolean;
  inverse?: boolean;
};

export type AnsiSegment = {
  text: string;
  style: AnsiStyle;
};

const MAX_CSI_BUFFER = 256;
const MAX_OSC_BUFFER = 2048;

function clampByte(value: number): number {
  return Math.max(0, Math.min(255, Math.trunc(value)));
}

function parseByte(token: string | undefined): number | undefined {
  if (token === undefined || token === '') return undefined;
  const parsed = Number.parseInt(token, 10);
  if (!Number.isFinite(parsed) || Number.isNaN(parsed) || parsed < 0 || parsed > 255) {
    return undefined;
  }
  return clampByte(parsed);
}

function colorFrom256(index: number): AnsiColorValue {
  const n = clampByte(index);
  if (n < 8) return { kind: 'named', name: STANDARD_COLORS[n] };
  if (n < 16) return { kind: 'named', name: BRIGHT_COLORS[n - 8] };
  if (n < 232) {
    const idx = n - 16;
    const r = Math.floor(idx / 36);
    const g = Math.floor((idx % 36) / 6);
    const b = idx % 6;
    const channel = (level: number) => (level === 0 ? 0 : 55 + level * 40);
    return {
      kind: 'rgb',
      value: `rgb(${channel(r)}, ${channel(g)}, ${channel(b)})`,
    };
  }
  const gray = 8 + (n - 232) * 10;
  return { kind: 'rgb', value: `rgb(${gray}, ${gray}, ${gray})` };
}

function colorEquals(a: AnsiColorValue | undefined, b: AnsiColorValue | undefined): boolean {
  if (a === b) return true;
  if (!a || !b || a.kind !== b.kind) return false;
  return a.kind === 'named'
    ? a.name === (b as { kind: 'named'; name: AnsiNamedColor }).name
    : a.value === (b as { kind: 'rgb'; value: string }).value;
}

export function stylesEqual(a: AnsiStyle, b: AnsiStyle): boolean {
  return (
    Boolean(a.bold) === Boolean(b.bold) &&
    Boolean(a.dim) === Boolean(b.dim) &&
    Boolean(a.italic) === Boolean(b.italic) &&
    Boolean(a.underline) === Boolean(b.underline) &&
    Boolean(a.strikethrough) === Boolean(b.strikethrough) &&
    Boolean(a.inverse) === Boolean(b.inverse) &&
    colorEquals(a.fg, b.fg) &&
    colorEquals(a.bg, b.bg)
  );
}

export function isPlainStyle(style: AnsiStyle): boolean {
  return (
    !style.fg &&
    !style.bg &&
    !style.bold &&
    !style.dim &&
    !style.italic &&
    !style.underline &&
    !style.strikethrough &&
    !style.inverse
  );
}

function cloneStyle(style: AnsiStyle): AnsiStyle {
  const copy: AnsiStyle = {};
  if (style.fg) copy.fg = { ...style.fg };
  if (style.bg) copy.bg = { ...style.bg };
  if (style.bold) copy.bold = true;
  if (style.dim) copy.dim = true;
  if (style.italic) copy.italic = true;
  if (style.underline) copy.underline = true;
  if (style.strikethrough) copy.strikethrough = true;
  if (style.inverse) copy.inverse = true;
  return copy;
}

function cssColor(color: AnsiColorValue): string {
  return color.kind === 'named' ? `var(--ansi-${color.name})` : color.value;
}

/**
 * Stateful streaming parser for ANSI SGR escape sequences.
 *
 * Buffers incomplete escape sequences across arbitrary chunk boundaries, tracks active SGR style
 * state per stream, and strips non-SGR CSI and OSC control sequences cleanly.
 */
export class AnsiStreamParser {
  private style: AnsiStyle = {};
  private buffer = '';
  private seenAnsi = false;

  get hasAnsi(): boolean {
    return this.seenAnsi;
  }

  reset(): void {
    this.style = {};
    this.buffer = '';
    this.seenAnsi = false;
  }

  push(chunk: string): AnsiSegment[] {
    if (!chunk && !this.buffer) return [];
    const input = this.buffer + chunk;
    this.buffer = '';
    const segments: AnsiSegment[] = [];
    let index = 0;

    const emitText = (text: string) => {
      if (!text) return;
      const last = segments.at(-1);
      if (last && stylesEqual(last.style, this.style)) {
        last.text += text;
      } else {
        segments.push({ text, style: cloneStyle(this.style) });
      }
    };

    while (index < input.length) {
      const esc = input.indexOf('\x1b', index);
      if (esc === -1) {
        emitText(input.slice(index));
        break;
      }
      if (esc > index) emitText(input.slice(index, esc));

      if (esc + 1 >= input.length) {
        this.buffer = '\x1b';
        break;
      }

      const introducer = input[esc + 1];
      if (introducer === '[') {
        let end = esc + 2;
        let complete = false;
        let malformed = false;
        while (end < input.length) {
          const code = input.charCodeAt(end);
          if (code >= 0x40 && code <= 0x7e) {
            complete = true;
            break;
          }
          if (code >= 0x20 && code <= 0x3f) {
            end++;
            continue;
          }
          malformed = true;
          break;
        }
        if (complete) {
          this.seenAnsi = true;
          if (input[end] === 'm') {
            this.applySgr(input.slice(esc + 2, end));
          }
          index = end + 1;
          continue;
        }
        if (malformed) {
          index = end;
          continue;
        }
        if (input.length - esc <= MAX_CSI_BUFFER) {
          this.buffer = input.slice(esc);
        }
        break;
      }

      if (introducer === ']') {
        let end = esc + 2;
        let complete = false;
        let incompleteSt = false;
        while (end < input.length) {
          const code = input.charCodeAt(end);
          if (code === 0x07) {
            complete = true;
            end += 1;
            break;
          }
          if (code === 0x1b) {
            if (end + 1 >= input.length) {
              incompleteSt = true;
              break;
            }
            if (input[end + 1] === '\\') {
              complete = true;
              end += 2;
              break;
            }
          }
          end++;
        }
        if (complete) {
          this.seenAnsi = true;
          index = end;
          continue;
        }
        if (incompleteSt || input.length - esc <= MAX_OSC_BUFFER) {
          this.buffer = input.slice(esc);
        }
        break;
      }

      // 3-byte charset designation sequences such as ESC ( B.
      if (introducer === '(' || introducer === ')' || introducer === '*' || introducer === '+') {
        if (esc + 2 >= input.length) {
          this.buffer = input.slice(esc);
          break;
        }
        this.seenAnsi = true;
        index = esc + 3;
        continue;
      }

      const nextCode = input.charCodeAt(esc + 1);
      if (nextCode >= 0x40 && nextCode <= 0x7e) {
        this.seenAnsi = true;
        index = esc + 2;
        continue;
      }

      index = esc + 1;
    }

    return segments;
  }

  flush(): AnsiSegment[] {
    this.buffer = '';
    return [];
  }

  private applySgr(params: string): void {
    const parts = params.length === 0 ? ['0'] : params.split(';');
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i];
      if (part.includes(':')) {
        this.applyColonSgr(part);
        continue;
      }
      const code = part === '' ? 0 : Number.parseInt(part, 10);
      if (Number.isNaN(code)) continue;

      switch (code) {
        case 0:
          this.style = {};
          break;
        case 1:
          this.style.bold = true;
          break;
        case 2:
          this.style.dim = true;
          break;
        case 3:
          this.style.italic = true;
          break;
        case 4:
          this.style.underline = true;
          break;
        case 7:
          this.style.inverse = true;
          break;
        case 9:
          this.style.strikethrough = true;
          break;
        case 21:
        case 22:
          delete this.style.bold;
          delete this.style.dim;
          break;
        case 23:
          delete this.style.italic;
          break;
        case 24:
          delete this.style.underline;
          break;
        case 27:
          delete this.style.inverse;
          break;
        case 29:
          delete this.style.strikethrough;
          break;
        case 38:
        case 48: {
          const target = code === 38 ? 'fg' : 'bg';
          const mode = parts[i + 1];
          if (mode === '5') {
            const idx = parseByte(parts[i + 2]);
            if (idx !== undefined) this.style[target] = colorFrom256(idx);
            i += 2;
          } else if (mode === '2') {
            const r = parseByte(parts[i + 2]);
            const g = parseByte(parts[i + 3]);
            const b = parseByte(parts[i + 4]);
            if (r !== undefined && g !== undefined && b !== undefined) {
              this.style[target] = { kind: 'rgb', value: `rgb(${r}, ${g}, ${b})` };
            }
            i += 4;
          }
          break;
        }
        case 39:
          delete this.style.fg;
          break;
        case 49:
          delete this.style.bg;
          break;
        default:
          if (code >= 30 && code <= 37) {
            this.style.fg = { kind: 'named', name: STANDARD_COLORS[code - 30] };
          } else if (code >= 40 && code <= 47) {
            this.style.bg = { kind: 'named', name: STANDARD_COLORS[code - 40] };
          } else if (code >= 90 && code <= 97) {
            this.style.fg = { kind: 'named', name: BRIGHT_COLORS[code - 90] };
          } else if (code >= 100 && code <= 107) {
            this.style.bg = { kind: 'named', name: BRIGHT_COLORS[code - 100] };
          }
          break;
      }
    }
  }

  private applyColonSgr(part: string): void {
    const sub = part.split(':');
    const code = Number.parseInt(sub[0], 10);
    if (code === 38 || code === 48) {
      const target = code === 38 ? 'fg' : 'bg';
      if (sub[1] === '5') {
        const idx = parseByte(sub[2]);
        if (idx !== undefined) this.style[target] = colorFrom256(idx);
      } else if (sub[1] === '2') {
        // ITU T.416 permits an optional colorspace ID: 38:2:<cs>:r:g:b or 38:2:r:g:b.
        const offset = sub.length >= 6 ? 3 : 2;
        const r = parseByte(sub[offset]);
        const g = parseByte(sub[offset + 1]);
        const b = parseByte(sub[offset + 2]);
        if (r !== undefined && g !== undefined && b !== undefined) {
          this.style[target] = { kind: 'rgb', value: `rgb(${r}, ${g}, ${b})` };
        }
      }
      return;
    }
    if (code === 4) {
      if (sub[1] === '0') delete this.style.underline;
      else this.style.underline = true;
    }
  }
}

export type AnsiPresentation = {
  className: string;
  color?: string;
  backgroundColor?: string;
};

/** Compute CSS classes and optional inline RGB/swapped colors for an ANSI style. */
export function ansiPresentation(style: AnsiStyle): AnsiPresentation {
  const classes: string[] = [];
  if (style.bold) classes.push('ansi-bold');
  if (style.dim) classes.push('ansi-dim');
  if (style.italic) classes.push('ansi-italic');
  if (style.underline) classes.push('ansi-underline');
  if (style.strikethrough) classes.push('ansi-strikethrough');

  let color: string | undefined;
  let backgroundColor: string | undefined;

  if (style.inverse) {
    if (!style.fg && !style.bg) {
      classes.push('ansi-inverse');
    } else {
      color = style.bg ? cssColor(style.bg) : 'var(--surface)';
      backgroundColor = style.fg ? cssColor(style.fg) : 'var(--text)';
    }
  } else {
    if (style.fg) {
      if (style.fg.kind === 'named') classes.push(`ansi-fg-${style.fg.name}`);
      else color = style.fg.value;
    }
    if (style.bg) {
      if (style.bg.kind === 'named') classes.push(`ansi-bg-${style.bg.name}`);
      else backgroundColor = style.bg.value;
    }
  }

  return {
    className: classes.join(' '),
    ...(color ? { color } : {}),
    ...(backgroundColor ? { backgroundColor } : {}),
  };
}

/**
 * Append parsed ANSI segments into a stream container (`stdout` or `stderr`), preserving plain
 * text nodes when unstyled and merging adjacent spans with identical styles.
 */
export function appendAnsiSegments(
  container: HTMLElement,
  segments: readonly AnsiSegment[],
  hasAnsi: boolean,
): void {
  if (hasAnsi) container.dataset.ansi = 'true';
  for (const segment of segments) {
    if (!segment.text) continue;
    if (isPlainStyle(segment.style)) {
      const last = container.lastChild;
      if (last && last.nodeType === Node.TEXT_NODE) {
        last.textContent += segment.text;
      } else {
        container.append(document.createTextNode(segment.text));
      }
      continue;
    }

    const presentation = ansiPresentation(segment.style);
    const last = container.lastChild;
    if (
      last instanceof HTMLSpanElement &&
      last.className === presentation.className &&
      last.style.color === (presentation.color ?? '') &&
      last.style.backgroundColor === (presentation.backgroundColor ?? '')
    ) {
      last.textContent += segment.text;
      continue;
    }

    const span = document.createElement('span');
    if (presentation.className) span.className = presentation.className;
    if (presentation.color) span.style.color = presentation.color;
    if (presentation.backgroundColor) span.style.backgroundColor = presentation.backgroundColor;
    span.append(document.createTextNode(segment.text));
    container.append(span);
  }
}
