/**
 * Design-token rules for `scripts/check-design-tokens.mjs`, as plain functions so
 * `lib/design-tokens.test.mjs` can pin what they catch and what they leave alone.
 *
 * # Why a colour has to come from a token
 *
 * Deskwork is a small semantic palette (docs/design.md): red means the agent or danger,
 * amber means pending, positive means a settled good outcome. A literal `text-red-600`
 * or `#2D6A4F` says none of that, drifts the moment a token value changes, and skips the
 * contrast check in `lib/contrast.mjs`, which only knows about tokens. Before this rule
 * existed, about 370 such literals had accumulated across the dashboard and nothing
 * noticed: the old check only verified that `var(--color-*)` references resolve.
 *
 * Detection is lexical, not a CSS parser - a string that *looks* like a colour class or
 * literal is reported wherever it appears in code or strings. Comments are blanked out
 * first, so a note about a colour is not a violation.
 */

/** Tailwind's colour palette names (v4.3 `theme.css`, including the 4.2 neutrals). */
export const TAILWIND_PALETTE = [
  "slate", "gray", "zinc", "neutral", "stone", "mauve", "olive", "mist", "taupe",
  "red", "orange", "amber", "yellow", "lime", "green", "emerald", "teal", "cyan",
  "sky", "blue", "indigo", "violet", "purple", "fuchsia", "pink", "rose",
];

const SHADES = ["50", "100", "200", "300", "400", "500", "600", "700", "800", "900", "950"];

/** Every utility that takes a colour. `text-shadow`/`drop-shadow` are v4.1 colour forms. */
const COLOR_UTILITIES = [
  "bg", "text", "border", "border-x", "border-y", "border-s", "border-e", "border-t",
  "border-r", "border-b", "border-l", "divide", "outline", "ring", "ring-offset",
  "inset-ring", "shadow", "inset-shadow", "drop-shadow", "text-shadow", "fill", "stroke",
  "from", "via", "to", "accent", "caret", "decoration", "placeholder",
];

const VARIANTS = String.raw`(?:(?:[\w-]+|\[[^\]\s]*\]):)*`;
const PALETTE_CLASS = new RegExp(
  String.raw`(?<![\w-])${VARIANTS}!?(?:${COLOR_UTILITIES.join("|")})-` +
    String.raw`(?:(?:${TAILWIND_PALETTE.join("|")})-(?:${SHADES.join("|")})|white|black)` +
    String.raw`(?:\/(?:\d+|\[[^\]\s]+\]))?!?(?![\w-])`,
  "g",
);

// 3, 4, 6 or 8 hex digits, not glued to a word (`page#abc`), an entity (`&#123;`) or a path.
const HEX = /(?<![\w&#/])#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})(?![\w-])/g;

// A colour function with a numeric first argument - "rgb" in prose never has one.
const COLOR_FUNCTION = /\b(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch)\(\s*-?[\d.][^()"'`]*\)?/g;

// `dark:` as a Tailwind variant (possibly after others, `md:dark:`), reported with the
// class it modifies. The app is light only, so such a class is dead or, worse, wrong.
const DARK_VARIANT = /(?<![\w-])(?:[\w-]+:)*dark:[!\w[-][^\s"'`]*/g;

/**
 * Replace every comment with spaces, keeping newlines and offsets, so findings still
 * report the right line. Strings and template literals (with nested `${}`) are kept as
 * they are - class names live in them. A quote inside JSX text (`Don't`) is read as a
 * string opener; ending such strings at the newline confines the misread to one line.
 *
 * `//` glued to a word character or a colon is not a comment: JSX text is code to this
 * lexer, and a URL in it (`<p>See https://x.y <span className="text-red-600">`) used to
 * blank the rest of the line, so the raw colour after it passed (PP1 review). Real line
 * comments follow whitespace or punctuation. Erring this way is safe: a misread comment
 * gets scanned and fails the lint visibly, where a misread URL hid a colour silently.
 */
export function stripComments(source) {
  let out = "";
  let mode = "code";
  let depth = 0;
  const templates = [];
  for (let i = 0; i < source.length; i += 1) {
    const c = source[i];
    const next = source[i + 1];
    if (mode === "code") {
      if (c === "/" && next === "/" && !/[\w:]/.test(source[i - 1] ?? "")) {
        mode = "line";
        out += "  ";
        i += 1;
        continue;
      }
      if (c === "/" && next === "*") {
        mode = "block";
        out += "  ";
        i += 1;
        continue;
      }
      if (c === "'") mode = "single";
      else if (c === '"') mode = "double";
      else if (c === "`") mode = "template";
      else if (c === "{") depth += 1;
      else if (c === "}") {
        depth -= 1;
        if (templates.length > 0 && depth === templates[templates.length - 1]) {
          templates.pop();
          mode = "template";
        }
      }
      out += c;
    } else if (mode === "line") {
      if (c === "\n") mode = "code";
      out += c === "\n" ? "\n" : " ";
    } else if (mode === "block") {
      if (c === "*" && next === "/") {
        mode = "code";
        out += "  ";
        i += 1;
        continue;
      }
      out += c === "\n" ? "\n" : " ";
    } else if (mode === "single" || mode === "double") {
      if (c === "\\" && next !== undefined && next !== "\n") {
        out += c + next;
        i += 1;
        continue;
      }
      if (c === (mode === "single" ? "'" : '"') || c === "\n") mode = "code";
      out += c;
    } else {
      // template literal
      if (c === "\\" && next !== undefined) {
        out += c + next;
        i += 1;
        continue;
      }
      if (c === "`") mode = "code";
      else if (c === "$" && next === "{") {
        templates.push(depth);
        depth += 1;
        mode = "code";
        out += "${";
        i += 1;
        continue;
      }
      out += c;
    }
  }
  return out;
}

function lineAndColumn(source, index) {
  const before = source.slice(0, index);
  const line = before.split("\n").length;
  return { line, column: index - before.lastIndexOf("\n") };
}

/**
 * Every raw colour in a source file: `{ kind, match, index, line, column }`.
 *
 * - `palette-class` - a Tailwind palette colour (`text-red-600`, `hover:bg-black/50`)
 * - `hex` - a hex literal (`#2D6A4F`), except an in-page link target (`href="#faq"`)
 * - `color-function` - `rgb()`/`rgba()`/`hsl()`/`hsla()`/`hwb()`/`(ok)lab()`/`(ok)lch()`
 * - `dark-variant` - a `dark:` class; the palette does not change with the OS scheme
 */
export function findRawColors(source) {
  const code = stripComments(source);
  const findings = [];
  const add = (kind, match) => {
    findings.push({ kind, match: match[0], index: match.index, ...lineAndColumn(source, match.index) });
  };
  for (const match of code.matchAll(PALETTE_CLASS)) add("palette-class", match);
  for (const match of code.matchAll(HEX)) {
    // `href="#add"` is a fragment link that happens to spell hex, not a colour.
    if (/(?:href|to)=\{?["'`]$/.test(code.slice(Math.max(0, match.index - 8), match.index))) continue;
    add("hex", match);
  }
  for (const match of code.matchAll(COLOR_FUNCTION)) add("color-function", match);
  for (const match of code.matchAll(DARK_VARIANT)) add("dark-variant", match);
  return findings.sort((a, b) => a.index - b.index);
}

/**
 * The token a literal is the fallback of - `--color-bg` for the `#EAE3D3` in
 * `var(--color-bg, #EAE3D3)` - or null when the literal stands on its own. Lets
 * `scripts/check-design-tokens.mjs` allow a fallback only when it equals the declared
 * value of its token: `app/global-error.tsx` renders without the root layout, so it carries
 * fallbacks for the case where the stylesheet never arrives, and those must not drift.
 */
export function fallbackTokenFor(source, finding) {
  const before = stripComments(source).slice(Math.max(0, finding.index - 48), finding.index);
  return /var\(\s*(--color-[a-z0-9-]+)\s*,\s*$/.exec(before)?.[1] ?? null;
}

/** Every `--color-*` declared at the start of a line (the `@theme` block in globals.css). */
export function declaredTokens(css) {
  return new Set([...css.matchAll(/^\s*(--color-[a-z0-9-]+)\s*:/gm)].map((match) => match[1]));
}

/**
 * Every `var(--color-*)` reference, including the fallback form `var(--color-x, red)` -
 * the old check matched only `var(--color-x)`, so a fallback hid an undeclared token
 * (`--color-danger` on the team page's remove dialog rendered as the fallback, not as a
 * token). Comments are ignored.
 */
export function findTokenReferences(source) {
  const code = stripComments(source);
  return [...code.matchAll(/var\(\s*(--color-[a-z0-9-]+)\s*[,)]/g)].map((match) => ({
    token: match[1],
    index: match.index,
    ...lineAndColumn(source, match.index),
  }));
}
