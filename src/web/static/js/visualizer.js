// Falling-note piano visualizer on a <canvas>, colored per MIDI track.
// Key geometry comes from the backend (Api.get_piano_layout, the tested
// utils.piano_layout math), normalized to width 1.0.

import { darker, lighter, noteColor, rgba } from "./color.js";

const KEYBOARD_HEIGHT_RATIO = 0.22;
const LOOKAHEAD_SECONDS = 3.0;
const MIN_BAR_HEIGHT = 3;
const BAR_MARGIN_RATIO = 0.12;
const BAR_CORNER_RADIUS = 5;
const KEY_CORNER_RADIUS = 3;
const BLACK_KEY_HEIGHT_RATIO = 0.62;
const HIT_LINE_HEIGHT = 3;
const GRID_STEP_SECONDS = 0.5;
const NOTE_MIN = 21;
const NOTE_MAX = 108;

const OUT_OF_RANGE_ALPHA = 0.35;
// Neon-tube notes (skin.note_style === "neon"): dim fill, bright outline.
const NEON_FILL_ALPHA = 0.16;
const NEON_LINE_WIDTH = 1.5;
const NEON_GLOW_BLUR = 10;
// Scanlines (skin.scanlines): one dark row every SCANLINE_PERIOD px.
const SCANLINE_PERIOD = 3;
const SCANLINE_ALPHA = 0.18;
const OUT_OF_RANGE_KEY_SHADE = "rgba(0, 0, 0, 0.55)";
const CHORD_EPSILON = 0.001;  // notes starting this close together are one chord
const OCTAVE_LINE_ALPHA = 40 / 255;  // the faint C lines on skins without the HUD grid
const KEY_LABEL_MIN_WIDTH = 11;  // px a white key needs for its "C4" label

const clampNote = (note) => Math.max(NOTE_MIN, Math.min(NOTE_MAX, note));

/** Mirrors keys::fold: shift by octaves into [low, high]. */
export function foldNote(note, low, high) {
  while (note < low) note += 12;
  while (note > high) note -= 12;
  return note;
}

/** Index of the first element of sorted `values` that is >= target. */
function bisectLeft(values, target) {
  let lo = 0;
  let hi = values.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (values[mid] < target) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export class Visualizer {
  constructor(canvas, layout) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d");
    this.layout = layout.map(([note, x, width, white]) => ({ note, x, width, white }));
    this.byNote = new Map(this.layout.map((key) => [key.note, key]));
    this.skin = null;
    this.palette = null;
    this.muted = new Set();
    this.range = null;
    this.scanlines = this.makeScanlinePattern();
    this.clear();
    new ResizeObserver(() => this.resize()).observe(canvas);
    this.resize();
  }

  /**
   * notes: [[start, end, note, track, isDrum], ...] as written, sorted by start;
   * shifts: {melodic, drums} semitones the song is transposed by (see setShift).
   */
  load(notes, shifts = {}) {
    this.written = notes;
    this.starts = notes.map((n) => n[0]);
    this.maxDuration = notes.reduce((max, n) => Math.max(max, n[1] - n[0]), 0);
    this.tracks = new Set(notes.map((n) => n[3]));
    this.setShift(shifts);
  }

  /**
   * Show the song transposed: drum-channel notes move by `drums` (0 in Audio
   * mode, where they pick percussion sounds), all others by `melodic`. Done
   * here so a transpose change only sends two numbers, not every note.
   */
  setShift({ melodic = 0, drums = 0 }) {
    this.notes = melodic || drums
      ? this.written.map(([start, end, note, track, isDrum]) =>
        [start, end, Math.max(0, Math.min(127, note + (isDrum ? drums : melodic))), track, isDrum])
      : this.written;
  }

  clear() {
    this.load([]);
  }

  setMuted(tracks) {
    this.muted = new Set(tracks);
  }

  /** [low, high] playable in WWM mode (out-of-range notes get octave-folded), or null to hide. */
  setRange(range) {
    this.range = range;
  }

  setSkin(skin, palette) {
    this.skin = skin;
    this.palette = palette;
    this.keyboardKey = null;  // redraw the cached keyboard in the new colors
  }

  /** A tiling pattern of one dark row per period - one fill per frame, not a line per row. */
  makeScanlinePattern() {
    const tile = document.createElement("canvas");
    tile.width = 1;
    tile.height = SCANLINE_PERIOD;
    const context = tile.getContext("2d");
    context.fillStyle = `rgba(0, 0, 0, ${SCANLINE_ALPHA})`;
    context.fillRect(0, 0, 1, 1);
    return this.ctx.createPattern(tile, "repeat");
  }

  resize() {
    const ratio = window.devicePixelRatio || 1;
    this.width = this.canvas.clientWidth;
    this.height = this.canvas.clientHeight;
    this.canvas.width = Math.round(this.width * ratio);
    this.canvas.height = Math.round(this.height * ratio);
    this.ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  }

  /** Notes overlapping the lookahead window (see PianoVisualizer.__visible_events). */
  visible(position) {
    const windowStart = position - 0.5;
    const windowEnd = position + LOOKAHEAD_SECONDS;
    const visible = [];
    for (let i = bisectLeft(this.starts, windowStart - this.maxDuration); i < this.notes.length; i++) {
      const note = this.notes[i];
      if (note[0] > windowEnd) break;
      if (!this.muted.has(note[3]) && note[1] >= windowStart) visible.push(note);
    }
    return visible;
  }

  /**
   * The next `count` chords starting at or after `from` (unmuted, shifted):
   * [{start, notes: [note, ...]}] - same-instant notes are one chord, as the engine plays them.
   */
  upcoming(from, count) {
    const chords = [];
    for (let i = bisectLeft(this.starts, from); i < this.notes.length; i++) {
      const [start, , note, track] = this.notes[i];
      if (this.muted.has(track)) continue;
      const last = chords[chords.length - 1];
      if (last && start - last.start < CHORD_EPSILON) {
        last.notes.push(note);
      } else {
        if (chords.length === count) break;
        chords.push({ start, notes: [note] });
      }
    }
    return chords;
  }

  /** Draw one frame at `position` seconds; returns live stats for the HUD readouts. */
  render(position) {
    if (!this.palette || !this.width) return { voices: 0, density: 0, tracks: 0 };
    const { ctx, width, height, palette, skin } = this;
    const keyboardHeight = height * KEYBOARD_HEIGHT_RATIO;
    const fallHeight = height - keyboardHeight;
    const background = ctx.createLinearGradient(0, 0, 0, height);
    background.addColorStop(0, palette.BACKGROUND);
    background.addColorStop(1, palette.BACKGROUND_1);
    ctx.fillStyle = background;
    ctx.fillRect(0, 0, width, height);
    const visible = this.visible(position);
    const sounding = new Map();
    for (const [start, end, note, track, isDrum] of visible) {
      if (start <= position && position <= end) {
        sounding.set(clampNote(note), noteColor(skin.note_colors, track, isDrum));
      }
    }
    this.drawGrid(position, fallHeight, skin.hud);
    this.drawNotes(visible, position, fallHeight);
    if (skin.scanlines) {
      this.ctx.fillStyle = this.scanlines;
      this.ctx.fillRect(0, 0, width, fallHeight);
    }
    this.drawHitLine(fallHeight);
    this.drawKeyboard(fallHeight, keyboardHeight, sounding);
    if (this.range) this.drawRange(visible, position, fallHeight, keyboardHeight);
    const recent = bisectLeft(this.starts, position + 1e-9) - bisectLeft(this.starts, position - 1);
    const tracks = [...this.tracks].filter((t) => !this.muted.has(t)).length;
    return { voices: sounding.size, density: recent, tracks };
  }

  /** A line at every C (faint unless `hud`), plus time lines on hud skins. */
  drawGrid(position, fallHeight, hud) {
    const { ctx, width } = this;
    const pixelsPerSecond = fallHeight / LOOKAHEAD_SECONDS;
    ctx.lineWidth = 1;
    // (Non-hud skins' BORDER can equal their background: lines there use the muted text color.)
    ctx.strokeStyle = hud ? rgba(this.palette.BORDER, 90 / 255) : rgba(this.palette.TEXT_MUTED, OCTAVE_LINE_ALPHA);
    ctx.beginPath();
    for (const key of this.layout) {
      if (key.note % 12 === 0) {
        const x = Math.round(key.x * width) + 0.5;
        ctx.moveTo(x, 0);
        ctx.lineTo(x, fallHeight);
      }
    }
    ctx.stroke();
    if (!hud) return;
    const first = Math.ceil(position / GRID_STEP_SECONDS);
    const last = Math.floor((position + LOOKAHEAD_SECONDS) / GRID_STEP_SECONDS);
    for (let step = first; step <= last; step++) {
      const y = Math.round(fallHeight - (step * GRID_STEP_SECONDS - position) * pixelsPerSecond) + 0.5;
      ctx.strokeStyle = rgba(this.palette.BORDER, (step % 2 === 0 ? 200 : 90) / 255);
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(width, y);
      ctx.stroke();
    }
  }

  drawNotes(visible, position, fallHeight) {
    const { ctx, width, skin } = this;
    const pixelsPerSecond = fallHeight / LOOKAHEAD_SECONDS;
    for (const [start, end, note, track, isDrum] of visible) {
      const key = this.byNote.get(clampNote(note));
      const keyX = key.x * width;
      const keyWidth = key.width * width;
      let top = Math.max(fallHeight - (end - position) * pixelsPerSecond, 0);
      let bottom = Math.min(fallHeight - (start - position) * pixelsPerSecond, fallHeight);
      if (bottom - top < MIN_BAR_HEIGHT) bottom = top + MIN_BAR_HEIGHT;
      const margin = Math.max(1, keyWidth * BAR_MARGIN_RATIO);
      const x = keyX + margin;
      const barWidth = keyWidth - margin * 2;
      const color = noteColor(skin.note_colors, track, isDrum);
      const radius = Math.min(BAR_CORNER_RADIUS, skin.radius_sm, barWidth / 2);
      const sounding = start <= position && position <= end;
      // Only sounding notes glow: haloing every falling bar is the costliest
      // part of a frame on dense songs, and glow reads best as "being hit".
      const glowing = skin.neon_glow && sounding;
      const folded = this.range && (note < this.range[0] || note > this.range[1]);
      ctx.globalAlpha = folded ? OUT_OF_RANGE_ALPHA : 1;
      ctx.setLineDash(folded ? [3, 3] : []);
      ctx.beginPath();
      if (skin.note_style === "neon") {
        // Neon tube: crisp bright outline around a dim fill; lit solid while
        // sounding. Inset by half the line width so the stroke stays sharp.
        const inset = NEON_LINE_WIDTH / 2;
        ctx.rect(x + inset, top + inset, barWidth - NEON_LINE_WIDTH, bottom - top - NEON_LINE_WIDTH);
        ctx.shadowBlur = glowing ? NEON_GLOW_BLUR : 0;
        ctx.shadowColor = glowing ? color : "transparent";
        ctx.fillStyle = sounding ? color : rgba(color, NEON_FILL_ALPHA);
        ctx.fill();
        ctx.shadowBlur = 0;
        ctx.strokeStyle = sounding ? lighter(color, 130) : color;
        ctx.lineWidth = NEON_LINE_WIDTH;
        ctx.stroke();
        continue;
      }
      const gradient = ctx.createLinearGradient(0, top, 0, bottom);
      gradient.addColorStop(0, darker(color, 125));
      gradient.addColorStop(1, lighter(color, 135));
      ctx.shadowBlur = glowing ? 14 : 0;
      ctx.shadowColor = glowing ? color : "transparent";
      ctx.fillStyle = gradient;
      ctx.strokeStyle = lighter(color, 160);
      ctx.lineWidth = 1;
      ctx.roundRect(x, top, barWidth, bottom - top, radius);
      ctx.fill();
      ctx.shadowBlur = 0;
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
    ctx.setLineDash([]);
  }

  /**
   * WWM playable range: dim the keys the game can't play, mark the playable
   * span above the keyboard, and outline the key each sounding out-of-range
   * note actually gets folded onto.
   */
  drawRange(visible, position, top, keyboardHeight) {
    const { ctx, width, palette } = this;
    const [low, high] = this.range;
    const left = this.byNote.get(low).x * width;
    const highKey = this.byNote.get(high);
    const right = (highKey.x + highKey.width) * width;
    ctx.fillStyle = OUT_OF_RANGE_KEY_SHADE;
    ctx.fillRect(0, top, left, keyboardHeight);
    ctx.fillRect(right, top, width - right, keyboardHeight);
    ctx.fillStyle = palette.HIGHLIGHT;
    ctx.fillRect(left, top - 1, right - left, 2);
    ctx.lineWidth = 2;
    for (const [start, end, note, track, isDrum] of visible) {
      if (start > position || position > end || (note >= low && note <= high)) continue;
      const key = this.byNote.get(foldNote(note, low, high));
      const height = key.white ? keyboardHeight : keyboardHeight * BLACK_KEY_HEIGHT_RATIO;
      ctx.strokeStyle = noteColor(this.skin.note_colors, track, isDrum);
      ctx.strokeRect(key.x * width + 2, top + 2, key.width * width - 4, height - 4);
    }
  }

  drawHitLine(fallHeight) {
    const { ctx, width, palette } = this;
    ctx.shadowBlur = this.skin.neon_glow ? 12 : 0;
    ctx.shadowColor = palette.ACCENT_1;
    ctx.fillStyle = rgba(palette.ACCENT_1, 160 / 255);
    ctx.fillRect(0, fallHeight - HIT_LINE_HEIGHT, width, HIT_LINE_HEIGHT);
    ctx.shadowBlur = 0;
  }

  /**
   * Draw the keyboard. The idle keyboard (88 gradient keys) is drawn once into
   * an offscreen canvas and copied each frame; only sounding keys are painted
   * on top - plus the black keys next to a sounding white key, which its
   * repaint would otherwise cover.
   */
  drawKeyboard(top, keyboardHeight, sounding) {
    const { ctx, canvas } = this;
    const cacheKey = `${canvas.width}x${canvas.height}:${top}:${keyboardHeight}`;
    if (this.keyboardKey !== cacheKey) {
      this.keyboardKey = cacheKey;
      this.keyboard ??= document.createElement("canvas");
      this.keyboard.width = canvas.width;
      this.keyboard.height = canvas.height;
      const cached = this.keyboard.getContext("2d");
      cached.setTransform(canvas.width / this.width, 0, 0, canvas.width / this.width, 0, 0);
      for (const white of [true, false]) {  // black keys sit on top of the white ones
        for (const key of this.layout) {
          if (key.white === white) this.drawKey(cached, key, top, keyboardHeight, null);
        }
      }
      this.drawKeyLabels(cached, top + keyboardHeight);
    }
    // Copy just the keyboard band, pixel for pixel.
    const y = Math.floor(top * (canvas.width / this.width));
    ctx.save();
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.drawImage(this.keyboard, 0, y, canvas.width, canvas.height - y,
      0, y, canvas.width, canvas.height - y);
    ctx.restore();
    if (!sounding.size) return;
    const blacks = new Set();
    for (const [note, glow] of sounding) {
      const key = this.byNote.get(note);
      if (!key.white) {
        blacks.add(note);
        continue;
      }
      this.drawKey(ctx, key, top, keyboardHeight, glow);
      blacks.add(note - 1).add(note + 1);
    }
    for (const note of blacks) {
      const key = this.byNote.get(note);
      if (key && !key.white) this.drawKey(ctx, key, top, keyboardHeight, sounding.get(note));
    }
  }

  /** "C1".."C8" at the foot of each C (on the idle keyboard; a lit key covers its label). */
  drawKeyLabels(ctx, bottom) {
    const { width, skin } = this;
    const keyWidth = this.byNote.get(60).width * width;
    if (keyWidth < KEY_LABEL_MIN_WIDTH) return;
    const [r, g, b] = skin.piano.white_bottom.match(/\w\w/g).map((hex) => parseInt(hex, 16));
    const light = 0.299 * r + 0.587 * g + 0.114 * b > 140;
    ctx.fillStyle = light ? "rgba(0, 0, 0, 0.45)" : "rgba(255, 255, 255, 0.55)";
    ctx.font = `${Math.min(10, Math.floor(keyWidth * 0.55))}px ${getComputedStyle(this.canvas).fontFamily}`;
    ctx.textAlign = "center";
    ctx.textBaseline = "bottom";
    for (const key of this.layout) {
      if (key.note % 12 === 0) {
        ctx.fillText(`C${key.note / 12 - 1}`, (key.x + key.width / 2) * width, bottom - 4);
      }
    }
  }

  /** One piano key, idle (glow null) or lit in the `glow` color. */
  drawKey(ctx, key, top, keyboardHeight, glow) {
    const { width, skin, palette } = this;
    const piano = skin.piano;
    const height = key.white ? keyboardHeight : keyboardHeight * BLACK_KEY_HEIGHT_RATIO;
    const colors = key.white
      ? (glow ? [lighter(glow, 150), glow] : [piano.white_top, piano.white_bottom])
      : (glow ? [lighter(glow, 140), darker(glow, 110)] : [piano.black_top, piano.black_bottom]);
    const stroke = key.white ? piano.border || palette.BACKGROUND : piano.border;
    const gradient = ctx.createLinearGradient(0, top, 0, top + height);
    gradient.addColorStop(0, colors[0]);
    gradient.addColorStop(1, colors[1]);
    ctx.fillStyle = gradient;
    ctx.beginPath();
    ctx.roundRect(key.x * width, top, key.width * width, height,
      Math.min(KEY_CORNER_RADIUS, skin.radius_sm));
    ctx.fill();
    if (stroke) {
      ctx.strokeStyle = stroke;
      ctx.lineWidth = 1;
      ctx.stroke();
    }
  }
}
