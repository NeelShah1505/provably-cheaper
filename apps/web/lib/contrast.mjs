/**
 * WCAG 2.x contrast for the Deskwork design tokens.
 *
 * # Why this exists
 *
 * A token can look fine and still fail: the old `--color-muted-light` read as a
 * perfectly reasonable tertiary brown and measured 3.2:1 on the desk, well under the
 * 4.5:1 that WCAG AA asks of body text. Contrast is arithmetic, so it is computed here
 * from the values in `app/globals.css` rather than judged by eye, and `npm test`
 * (lib/contrast.test.mjs) fails if any pair below drops under its threshold.
 *
 * Every pair is a text (or mark) token on the surface it is actually used on. A pair that
 * is not listed is not a sanctioned combination - add it here before using it.
 *
 * Light and dark: Aegis renders one light palette regardless of the operating system's
 * colour scheme (docs/design.md, "Light only"), so the pairs below are the whole light
 * *and* dark answer for the paper and desk surfaces. The dark surfaces that do exist -
 * the terminal panels - have their own pairs at the bottom.
 *
 * No dependencies: plain sRGB maths per WCAG 2.2 § 1.4.3 / 1.4.11.
 */

/** Parse `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()` or `rgba()` into 0-255 channels. */
export function parseColor(value) {
  const text = String(value).trim();
  const hex = /^#([0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i.exec(text);
  if (hex) {
    let digits = hex[1];
    if (digits.length <= 4) digits = [...digits].map((d) => d + d).join("");
    const channels = digits.match(/../g).map((pair) => Number.parseInt(pair, 16));
    return {
      r: channels[0],
      g: channels[1],
      b: channels[2],
      a: channels.length === 4 ? channels[3] / 255 : 1,
    };
  }
  const fn = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)(?:[\s,/]+([\d.]+%?))?\s*\)$/i.exec(text);
  if (fn) {
    const alpha = fn[4] === undefined ? 1 : fn[4].endsWith("%") ? Number(fn[4].slice(0, -1)) / 100 : Number(fn[4]);
    return { r: Number(fn[1]), g: Number(fn[2]), b: Number(fn[3]), a: alpha };
  }
  throw new Error(`unsupported colour value: ${value}`);
}

/**
 * Paint a possibly translucent colour over an opaque one, the way a browser composites
 * a `background-color` with alpha over what is behind it (in gamma-encoded sRGB).
 */
export function composite(top, bottom) {
  const a = top.a ?? 1;
  return {
    r: top.r * a + bottom.r * (1 - a),
    g: top.g * a + bottom.g * (1 - a),
    b: top.b * a + bottom.b * (1 - a),
    a: 1,
  };
}

function linear(channel) {
  const c = channel / 255;
  return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
}

/** WCAG relative luminance of an opaque colour. */
export function relativeLuminance({ r, g, b }) {
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
}

/** WCAG contrast ratio of two opaque colours, 1 to 21. */
export function contrastRatio(foreground, background) {
  const l1 = relativeLuminance(foreground);
  const l2 = relativeLuminance(background);
  const [hi, lo] = l1 >= l2 ? [l1, l2] : [l2, l1];
  return (hi + 0.05) / (lo + 0.05);
}

/**
 * Every `--color-*` declared in a stylesheet, with `var(--color-other)` references
 * resolved. Only the first declaration of a name counts - the `@theme` block, which is
 * where every token lives.
 */
export function readColorTokens(css) {
  const raw = new Map();
  for (const match of css.matchAll(/^\s*(--color-[a-z0-9-]+)\s*:\s*([^;]+);/gm)) {
    if (!raw.has(match[1])) raw.set(match[1], match[2].trim());
  }
  const resolved = new Map();
  const resolve = (name, seen = new Set()) => {
    if (resolved.has(name)) return resolved.get(name);
    if (seen.has(name)) throw new Error(`token cycle at ${name}`);
    seen.add(name);
    const value = raw.get(name);
    if (value === undefined) throw new Error(`undeclared token ${name}`);
    const reference = /^var\((--color-[a-z0-9-]+)\)$/.exec(value);
    const result = reference ? resolve(reference[1], seen) : value;
    resolved.set(name, result);
    return result;
  };
  for (const name of raw.keys()) resolve(name);
  return resolved;
}

/** AA thresholds: 4.5:1 normal text, 3:1 large text (≥ 24px, or ≥ 18.66px bold) and UI marks. */
export const AA = { text: 4.5, large: 3, mark: 3 };

/**
 * The sanctioned pairs. `on` is the surface; `over` is what a translucent surface sits on
 * (the `-bg` tints are painted over paper). `kind` picks the threshold.
 */
export const PAIRS = [
  // Paper: the default text roles on both content surfaces.
  ...["ink", "muted", "muted-light", "accent", "accent-dark", "amber", "positive", "ochre-dark"].flatMap(
    (text) => [
      { text, on: "surface", kind: "text" },
      { text, on: "surface2", kind: "text" },
    ],
  ),
  // Desk: the on-desk trio on the bare canvas and on the raised sidebar/footer panel.
  ...["paper-on-desk", "muted-on-desk", "faint-on-desk"].flatMap((text) => [
    { text, on: "bg", kind: "text" },
    { text, on: "desk-raised", kind: "text" },
  ]),
  // Event and status text that sits directly on the desk (an eyebrow, an error page).
  { text: "accent", on: "bg", kind: "text" },
  { text: "amber", on: "bg", kind: "text" },
  // Semantic tints: each colour on its own tint (badges, notices, callouts), and ink on all.
  { text: "accent", on: "accent-bg", over: "surface", kind: "text" },
  { text: "accent-dark", on: "accent-bg", over: "surface", kind: "text" },
  { text: "amber", on: "amber-bg", kind: "text" },
  { text: "positive", on: "positive-bg", kind: "text" },
  { text: "ochre-dark", on: "ochre-bg", kind: "text" },
  { text: "ink", on: "accent-bg", over: "surface", kind: "text" },
  { text: "ink", on: "amber-bg", kind: "text" },
  { text: "ink", on: "positive-bg", kind: "text" },
  { text: "ink", on: "ochre-bg", kind: "text" },
  { text: "muted", on: "accent-bg", over: "surface", kind: "text" },
  { text: "muted-light", on: "amber-bg", kind: "text" },
  { text: "muted-light", on: "accent-bg", over: "surface", kind: "text" },
  // Inverse: paper-coloured text on solid fills (buttons, active tabs, chips, pills).
  { text: "surface", on: "ink", kind: "text" },
  { text: "surface", on: "accent", kind: "text" },
  { text: "surface", on: "accent-dark", kind: "text" },
  { text: "surface", on: "positive", kind: "text" },
  { text: "surface", on: "amber", kind: "text" },
  { text: "surface", on: "ochre-dark", kind: "text" },
  { text: "surface", on: "muted", kind: "text" },
  { text: "surface", on: "muted-light", kind: "text" },
  // Categorical series (model modality): ink label on the tint, coloured icon as the mark.
  ...[1, 2, 3].flatMap((n) => [
    { text: "ink", on: `series-${n}-bg`, kind: "text" },
    { text: `series-${n}`, on: `series-${n}-bg`, kind: "mark" },
    { text: `series-${n}`, on: "surface", kind: "mark" },
  ]),
  // Marks: the focus ring, rails, chart strokes and fills against what they sit on.
  { text: "accent", on: "surface", kind: "mark" },
  { text: "accent", on: "bg", kind: "mark" },
  { text: "muted-light", on: "surface", kind: "mark" },
  { text: "ochre", on: "surface", kind: "mark" },
  { text: "amber", on: "surface", kind: "mark" },
  { text: "positive", on: "surface", kind: "mark" },
  // Terminal: the one dark surface (code blocks, the audit-header receipt, key display).
  ...[
    "ink-on-terminal",
    "muted-on-terminal",
    "accent-on-terminal",
    "amber-on-terminal",
    "positive-on-terminal",
  ].flatMap((text) => [
    { text, on: "terminal", kind: "text" },
    { text, on: "terminal-bar", kind: "text" },
    { text, on: "terminal-raised", kind: "text" },
  ]),
  { text: "ink-on-terminal", on: "accent", kind: "text" },
  // The copy button's hover fill.
  { text: "ink-on-terminal", on: "terminal-line-strong", kind: "text" },
];

/** Measure every pair against the tokens; `pass` is false below the AA threshold. */
export function checkContrast(tokens, pairs = PAIRS) {
  const color = (name) => {
    const value = tokens.get(`--color-${name}`);
    if (value === undefined) throw new Error(`contrast pair names undeclared token --color-${name}`);
    return parseColor(value);
  };
  return pairs.map((pair) => {
    const base = pair.over ? color(pair.over) : null;
    const surface = base ? composite(color(pair.on), base) : composite(color(pair.on), { r: 255, g: 255, b: 255 });
    const foreground = composite(color(pair.text), surface);
    const ratio = contrastRatio(foreground, surface);
    const required = AA[pair.kind];
    return { ...pair, ratio, required, pass: ratio >= required };
  });
}
