/**
 * Tests for the raw-colour detector behind `npm run lint` (scripts/check-design-tokens.mjs).
 *
 * Plain `node:test`: `npm test`. Each case is a source string, because the detector reads
 * source text - what matters is which strings it flags and which it leaves alone.
 */

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  declaredTokens,
  fallbackTokenFor,
  findRawColors,
  findTokenReferences,
  stripComments,
} from "./design-tokens.mjs";

const matches = (source) => findRawColors(source).map((finding) => finding.match);
const kinds = (source) => findRawColors(source).map((finding) => finding.kind);

test("flags Tailwind palette colour classes, with variants, opacity and important", () => {
  for (const className of [
    "text-red-600",
    "bg-gray-100",
    "border-emerald-300",
    "hover:bg-amber-100/50",
    "md:hover:text-blue-600",
    "bg-black/50",
    "text-white",
    "from-white",
    "ring-black/5",
    "border-x-red-500",
    "decoration-sky-500",
    "fill-rose-500",
    "stroke-zinc-700",
    "divide-slate-200",
    "placeholder:text-stone-400",
    "!text-red-500",
    "bg-red-500!",
    "bg-red-500/[0.35]",
    "shadow-black/10",
    "bg-taupe-200",
  ]) {
    assert.deepEqual(kinds(`<div className="${className}" />`), ["palette-class"], className);
  }
});

test("reports each palette class in a className with its line and column", () => {
  const findings = findRawColors('const a = 1;\n<p className="px-2 text-red-600 bg-gray-100" />');
  assert.deepEqual(
    findings.map(({ match, line, column }) => [match, line, column]),
    [
      ["text-red-600", 2, 20],
      ["bg-gray-100", 2, 33],
    ],
  );
});

test("leaves token classes and non-colour utilities alone", () => {
  for (const className of [
    "text-primary",
    "bg-surface",
    "text-[var(--color-ink)]",
    "bg-[var(--color-accent)]/40",
    "border-[var(--color-positive)]/30",
    "border-collapse",
    "text-xs",
    "text-red",
    "from-transparent",
    "stroke-current",
    "bg-clip-text",
    "shadow-[3px_3px_0_var(--shadow-color)]",
    "red-600",
  ]) {
    assert.deepEqual(matches(`<div className="${className}" />`), [], className);
  }
});

test("model ids and prose that merely contain colour words are not classes", () => {
  assert.deepEqual(matches('"gemini-2.5-flash" "llama-3.1-8b" "a sky-high bill"'), []);
});

test("flags hex literals in arbitrary values, strings and style objects", () => {
  assert.deepEqual(matches('className="bg-[#201B14] text-[#F7F1E4]"'), ["#201B14", "#F7F1E4"]);
  assert.deepEqual(matches('style={{ color: "#fff", background: "#ffffff80" }}'), ["#fff", "#ffffff80"]);
  assert.deepEqual(kinds('stopColor="#A8341E"'), ["hex"]);
});

test("ids, fragments, entities and paths that look like hex are not colours", () => {
  for (const source of [
    'href="#main"',
    'id="main"',
    'href="#faq"',
    'href="#add"',
    "<Link href={`#bad`}>",
    'fill="url(#aegis-facet-left)"',
    'mask="url(#add-filter)"',
    "&#123;",
    '"https://example.test/page#abc123"',
    '"/#bad"',
    "step #1 of 2",
  ]) {
    assert.deepEqual(matches(source), [], source);
  }
});

test("flags colour functions with a numeric argument", () => {
  assert.deepEqual(
    matches(
      'a: "rgba(168, 52, 30, 0.14)", b: "rgb(0 0 0 / 50%)", c: "hsl(20 50% 40%)", d: "hsla(20, 50%, 40%, .5)", e: "oklch(0.5 0.1 250)"',
    ),
    ["rgba(168, 52, 30, 0.14)", "rgb(0 0 0 / 50%)", "hsl(20 50% 40%)", "hsla(20, 50%, 40%, .5)", "oklch(0.5 0.1 250)"],
  );
});

test('"rgb" and "hsl" in prose are not colour literals', () => {
  assert.deepEqual(matches("Accepts rgb values, the rgb(a) channel, or any hsl colour space."), []);
  assert.deepEqual(matches("const toRgb = (hex) => rgbFrom(hex);"), []);
});

test("flags dark: variants with the class they modify", () => {
  const findings = findRawColors('<span className="text-amber-600 dark:text-amber-400 md:dark:bg-[var(--color-ink)]" />');
  assert.deepEqual(
    findings.map(({ kind, match }) => [kind, match]),
    [
      ["palette-class", "text-amber-600"],
      ["palette-class", "dark:text-amber-400"],
      ["dark-variant", "dark:text-amber-400"],
      ["dark-variant", "md:dark:bg-[var(--color-ink)]"],
    ],
  );
  assert.deepEqual(matches("const theme = { dark: true }; // dark: mode"), []);
});

test("comments are not violations, but strings that contain // still are", () => {
  assert.deepEqual(
    matches(`
      // text-red-600 used to be here
      /* #FFFFFF was the old paper */
      {/* bg-gray-100 */}
      const url = "https://x.test"; const c = "text-red-600";
    `),
    ["text-red-600"],
  );
});

test("a URL in JSX text is not a comment, so a colour after it is still caught", () => {
  // The review's case: `https://` used to start a line comment and blank the span.
  assert.deepEqual(
    matches('<p>See https://x.y <span className="text-red-600">a</span></p>'),
    ["text-red-600"],
  );
  assert.deepEqual(matches("<a>file://share then bg-gray-100</a>"), ["bg-gray-100"]);
  // Real comments, including ones that contain a URL, are still ignored.
  assert.deepEqual(
    matches(`
      const a = 1; // see https://x.y text-red-600
      foo(b, c);// bg-gray-100
      // text-white
    `),
    [],
  );
});

test("template literals, including nested substitutions, are scanned", () => {
  const source = "className={`p-2 ${active ? `bg-black ${size}` : \"text-red-600\"} border-[#3C3324]`}";
  assert.deepEqual(matches(source), ["bg-black", "text-red-600", "#3C3324"]);
});

test("stripComments keeps offsets and newlines", () => {
  const source = 'a // b\n/* c\nd */ "// e" `${"/*"}`';
  const stripped = stripComments(source);
  assert.equal(stripped.length, source.length);
  assert.equal(stripped.split("\n").length, source.split("\n").length);
  assert.ok(stripped.includes('"// e"'));
  assert.ok(!stripped.includes(" b"));
});

test("token references include the fallback form, and ignore comments", () => {
  const refs = findTokenReferences(
    'border-[var(--color-danger,red)] text-[var(--color-ink)] stopColor="var(--color-accent, #A8341E)" // var(--color-gone)',
  );
  assert.deepEqual(
    refs.map((ref) => ref.token),
    ["--color-danger", "--color-ink", "--color-accent"],
  );
});

test("a literal is tied to the token it is the var() fallback of, and only then", () => {
  const source =
    'style={{ background: "var(--color-bg, #EAE3D3)", color: "var( --color-ink ,#211C14)", border: "1px solid #211C14" }}';
  const [bg, ink, bare] = findRawColors(source);
  assert.equal(bg.match, "#EAE3D3");
  assert.equal(fallbackTokenFor(source, bg), "--color-bg");
  assert.equal(fallbackTokenFor(source, ink), "--color-ink");
  assert.equal(bare.match, "#211C14");
  assert.equal(fallbackTokenFor(source, bare), null);
  // The fallback is still reported as a raw colour: the lint script decides whether the
  // file may carry it, and whether it matches the token's declared value.
  assert.equal(findRawColors(source).length, 3);
});

test("declared tokens are read from the start of a line", () => {
  const tokens = declaredTokens("@theme {\n  --color-ink: #211C14;\n  --color-bg:#EAE3D3;\n}\n.x { color: var(--color-ink); }");
  assert.deepEqual([...tokens], ["--color-ink", "--color-bg"]);
});
