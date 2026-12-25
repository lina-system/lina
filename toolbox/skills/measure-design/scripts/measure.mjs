#!/usr/bin/env node
// Measure what a browser draws on one page: text styles, colour pairs, surfaces, borders, corners, shadows, spacing.
// Usage: node measure.mjs <http(s) url | page.html> --out <folder>
// Writes <folder>/measured.json and one picture per view. Exit codes: 0 measured; 1 the page shows nothing to
// measure (refused, sign-in, CAPTCHA, empty); 2 usage, or no browser.
import { mkdirSync, realpathSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node measure.mjs <http(s) url | page.html> --out <folder>';
const VIEWS = [390, 1440].flatMap((width) => ['light', 'dark'].map((scheme) => ({ width, scheme })));
// Fewer visible characters than this is a shell or an error, not a design.
const MIN_CHARS = 40;

/** Runs in the page: one record per value an element draws. Images, icons and embedded frames are left out. */
export function gather() {
  const canvas = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
  const known = new Map();
  // Any CSS colour as #rrggbb, or #rrggbbaa when see-through; null when nothing is painted.
  const hex = (css) => {
    if (!known.has(css)) {
      canvas.clearRect(0, 0, 1, 1);
      canvas.fillStyle = css;
      canvas.fillRect(0, 0, 1, 1);
      const [r, g, b, a] = canvas.getImageData(0, 0, 1, 1).data;
      const text = '#' + [r, g, b, a].map((n) => n.toString(16).padStart(2, '0')).join('');
      known.set(css, a === 0 ? null : a === 255 ? text.slice(0, 7) : text);
    }
    return known.get(css);
  };
  const images = 'svg, img, picture, video, canvas, iframe, object, embed';
  const skipped = images + ', script, style, noscript, template, head';
  // Hit testing passes over an element that ignores the pointer.
  const reach = document.head.appendChild(document.createElement('style'));
  reach.textContent = '* { pointer-events: auto !important }';
  scrollTo({ top: 0, behavior: 'instant' });
  const elements = [];
  const walk = (root) => {
    for (const el of root.children) {
      if (el.matches(skipped)) continue;
      elements.push(el);
      if (el.shadowRoot) walk(el.shadowRoot);
      walk(el);
    }
  };
  walk(document);
  // Everything at one point of the page, topmost first. The point is scrolled to the middle, clear of a sticky header.
  const at = (root, x, y) => {
    scrollTo({ top: y - innerHeight / 2, behavior: 'instant' });
    return root.elementsFromPoint(x, y - scrollY);
  };
  // What the first painted element shows: its colour, or null for an image, a gradient or a see-through colour.
  const painted = (stack) => {
    for (const el of stack) {
      const style = getComputedStyle(el), color = hex(style.backgroundColor);
      if (el.matches(images) || style.backgroundImage !== 'none') return { el, color: null };
      if (color) return { el, color: color.length === 7 ? color : null };
    }
    return { el: null, color: hex('Canvas') };
  };
  // The part of a box that no other surface covers, from a grid of points.
  const uncovered = (el, box) => {
    const rows = Math.min(40, Math.max(3, Math.ceil(box.height / 300)));
    let seen = 0;
    for (let row = 0; row < rows; row++)
      for (const column of [0.1, 0.5, 0.9]) {
        const stack = at(el.getRootNode(), box.left + box.width * column, box.top + (box.height * (row + 0.5)) / rows);
        if (painted(stack).el === el) seen++;
      }
    return seen / (rows * 3);
  };
  const label = (el) => {
    const name = [...el.classList].slice(0, 2).map((c) => '.' + c).join('');
    return el.tagName.toLowerCase() + (el.id ? '#' + el.id : name);
  };
  const drawn = [];
  for (const el of elements) {
    const box = el.getBoundingClientRect();
    const shown = el.checkVisibility({ opacityProperty: true, visibilityProperty: true });
    if (shown && box.width >= 1 && box.height >= 1 && box.right > 0 && box.left < innerWidth) drawn.push([el, box]);
  }
  const out = [];
  let chars = 0;
  for (const [el, box] of drawn) {
    scrollTo({ top: 0, behavior: 'instant' });
    const style = getComputedStyle(el), area = Math.round(box.width * box.height), example = label(el);
    const add = (kind, value, amount) => value && amount > 0 && out.push({ kind, value, amount, at: example });
    const node = [...el.childNodes].find((n) => n.nodeType === 3 && n.data.trim());
    const text = [...el.childNodes].filter((n) => n.nodeType === 3).map((n) => n.data.trim()).join('');
    const range = document.createRange();
    if (node) range.selectNodeContents(node);
    const line = node && range.getClientRects()[0];
    const stack = line ? at(el.getRootNode(), line.left + line.width / 2, line.top + line.height / 2) : [];
    // Text that is clipped away or lies under something else is not on the screen.
    const solid = (above) => !el.contains(above) && !above.matches(images) && hex(getComputedStyle(above).backgroundColor)?.length === 7;
    const covered = !stack.includes(el) || stack.slice(0, stack.indexOf(el)).some(solid);
    if (text && !covered) {
      const n = [...text].length, color = hex(style.color), size = parseFloat(style.fontSize);
      chars += n;
      add('family', style.fontFamily.split(',')[0].replaceAll(/["']/g, '').trim(), n);
      add('size', style.fontSize, n);
      add('weight', style.fontWeight, n);
      if (style.lineHeight !== 'normal') add('line', String(Math.round((parseFloat(style.lineHeight) / size) * 100) / 100), n);
      if (style.letterSpacing !== 'normal') add('tracking', `${Math.round((parseFloat(style.letterSpacing) / size) * 1000) / 1000}em`, n);
      add('color', color, n);
      out.push({ kind: 'pair', value: color, amount: n, at: example, on: painted(stack.slice(stack.indexOf(el))).color, large: size >= 24 || (size >= 18.66 && style.fontWeight >= 700) });
    }
    // A picture or gradient on the same element hides its colour.
    const surface = style.backgroundImage === 'none' ? hex(style.backgroundColor) : null;
    if (surface) add('surface', surface, Math.round(area * uncovered(el, box)));
    const sides = ['Top', 'Right', 'Bottom', 'Left'].filter((side) => parseFloat(style[`border${side}Width`]) > 0 && style[`border${side}Style`] !== 'none');
    const borders = new Set(sides.map((side) => hex(style[`border${side}Color`])).filter(Boolean));
    for (const border of borders) add('border', border, area);
    const shadow = style.boxShadow !== 'none';
    if ((surface || style.backgroundImage !== 'none' || borders.size || shadow) && parseFloat(style.borderTopLeftRadius) > 0) add('radius', style.borderTopLeftRadius, area);
    if (shadow) add('shadow', style.boxShadow, area);
    for (const name of ['paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft', 'rowGap', 'columnGap'])
      if (parseFloat(style[name]) > 0) add('space', style[name], 1);
  }
  reach.remove();
  scrollTo({ top: 0, behavior: 'instant' });
  const visible = (query) => [...document.querySelectorAll(query)].some((el) => el.checkVisibility() && el.getBoundingClientRect().height > 1);
  return {
    records: out, chars, title: document.title,
    signIn: visible('input[type=password]'),
    captcha: visible('iframe[src*="captcha" i], iframe[src*="challenges.cloudflare.com"]'),
  };
}

/** Relative luminance contrast of two opaque colours, or null when either is unknown or see-through. */
export function contrast(a, b) {
  if (a?.length !== 7 || b?.length !== 7) return null;
  const light = (hex) => {
    const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const [x, y] = [light(a), light(b)].sort((m, n) => n - m);
  return Math.round(((x + 0.05) / (y + 0.05)) * 100) / 100;
}

/** Equal values joined, the most used first. `amount` is characters for text, square pixels for boxes, uses for space. */
export function summarize(views) {
  const kinds = {};
  for (const { name, records } of views)
    for (const { kind, value, amount, at, on, large } of records) {
      const rows = (kinds[kind] ??= new Map()), key = JSON.stringify([value, on, large]);
      if (!rows.has(key)) {
        const pair = kind === 'pair' ? { on, large, contrast: contrast(value, on) } : {};
        rows.set(key, { value, ...pair, amount: 0, views: [], example: at });
      }
      const row = rows.get(key);
      row.amount += amount;
      if (!row.views.includes(name)) row.views.push(name);
    }
  return Object.fromEntries(Object.entries(kinds).map(([kind, rows]) => [kind, [...rows.values()].sort((a, b) => b.amount - a.amount)]));
}

/** Why the page is not a design to measure, or null. */
export function refusal({ status, signIn, captcha, chars }) {
  if (status >= 400) return `the page answered ${status}`;
  if (captcha) return 'the page asks for a CAPTCHA; the person has to open it';
  if (signIn) return 'the page asks for a sign-in; the person has to open it';
  return chars < MIN_CHARS ? 'the page draws almost no text' : null;
}

function playwright() {
  // The run installs the library beside its work, so the skill folder stays as shipped.
  try {
    return createRequire(join(process.cwd(), 'package.json'))('playwright-core');
  } catch (error) {
    if (error.code !== 'MODULE_NOT_FOUND') throw error;
    console.error('playwright-core is not installed here: npm install --no-save playwright-core@1.64.1');
    process.exit(2);
  }
}

async function main() {
  const { values, positionals } = parseArgs({ allowPositionals: true, options: { out: { type: 'string' } } });
  if (positionals.length !== 1 || !values.out) {
    console.error(USAGE);
    process.exit(2);
  }
  const url = /^https?:/.test(positionals[0]) ? positionals[0] : pathToFileURL(resolve(positionals[0])).href;
  const browser = await playwright().chromium.launch();
  mkdirSync(values.out, { recursive: true });
  try {
    const views = await Promise.all(VIEWS.map(async ({ width, scheme }) => {
      const context = await browser.newContext({ viewport: { width, height: 900 }, colorScheme: scheme, reducedMotion: 'reduce' });
      const page = await context.newPage();
      const response = await page.goto(url, { waitUntil: 'load', timeout: 30_000 });
      // Content that waits for the scroll is drawn first.
      await page.evaluate(async () => {
        // The height at the start is the limit: some pages grow for as long as anyone scrolls.
        const end = document.documentElement.scrollHeight;
        for (let y = 0; y < end; y += innerHeight) {
          scrollTo({ top: y, behavior: 'instant' });
          await new Promise((next) => requestAnimationFrame(() => requestAnimationFrame(next)));
        }
      });
      // A page that never stops asking for data is measured as it stands.
      await page.waitForLoadState('networkidle', { timeout: 5_000 }).catch(() => {});
      await page.evaluate(() => document.fonts.ready.then(() => {}));
      const drawn = await page.evaluate(gather);
      const why = refusal({ status: response?.status() ?? 0, ...drawn });
      if (why) return { why };
      const name = `${width}-${scheme}`, picture = `${name}.png`;
      await page.screenshot({ path: join(values.out, picture) });
      return { name, picture, title: drawn.title, chars: drawn.chars, records: drawn.records, final: page.url() };
    }));
    const refused = views.find((view) => view.why);
    if (refused) {
      console.log(JSON.stringify({ result: 'refused', url, reason: refused.why }));
      process.exitCode = 1;
      return;
    }
    const measured = {
      url, final: views[0].final, title: views[0].title, measured_at: new Date().toISOString(),
      views: views.map(({ name, picture, chars }) => ({ name, picture, chars })),
      kinds: summarize(views),
    };
    writeFileSync(join(values.out, 'measured.json'), JSON.stringify(measured, null, 1) + '\n');
    const counts = Object.fromEntries(Object.entries(measured.kinds).map(([kind, rows]) => [kind, rows.length]));
    console.log(JSON.stringify({ result: 'measured', url: measured.final, counts }));
  } finally {
    await browser.close();
  }
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
