#!/usr/bin/env node
// Measure what a browser draws on one page: text styles, colour pairs, surfaces, borders, corners, shadows, spacing.
// Usage: node measure.mjs <http(s) url | page.html> --out <folder>
// Writes <folder>/measured.json and one picture per view. Exit codes: 0 measured; 1 the page shows nothing to
// measure (refused, sign-in, CAPTCHA, empty); 2 usage, or no browser; 3 the page or its styles did not load.
import { createHash, X509Certificate } from 'node:crypto';
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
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
  // Hit testing passes over an element that ignores the pointer. A page's content policy cannot refuse this kind of sheet.
  const reach = new CSSStyleSheet();
  reach.replaceSync('* { pointer-events: auto !important }');
  const roots = [document], frames = [];
  scrollTo({ top: 0, behavior: 'instant' });
  const elements = [];
  const walk = (root) => {
    for (const el of root.children) {
      if (el.matches('iframe')) frames.push(el);
      if (el.matches(skipped)) continue;
      elements.push(el);
      if (el.shadowRoot) {
        roots.push(el.shadowRoot);
        walk(el.shadowRoot);
      }
      walk(el);
    }
  };
  walk(document);
  for (const root of roots) root.adoptedStyleSheets = [...root.adoptedStyleSheets, reach];
  // Everything at one point, topmost first, with what a component paints before the component itself.
  const pierce = (root, x, y, seen = new Set()) => {
    for (const el of root.elementsFromPoint(x, y)) {
      if (seen.has(el)) continue;
      if (el.shadowRoot && el.shadowRoot !== root) pierce(el.shadowRoot, x, y, seen);
      seen.add(el);
    }
    return [...seen];
  };
  // What lies at a point of an element's box. The point is scrolled to the middle, clear of a sticky header, and
  // follows an element that stays put or sticks while the page scrolls.
  const at = (el, box, x, y) => {
    scrollTo({ top: y - innerHeight / 2, behavior: 'instant' });
    const now = place(el);
    return pierce(document, x + now.left - box.left, y + now.top - box.top).filter((hit) => !boxless(hit));
  };
  // The box of an element, or that of its text when it has none.
  const place = (el) => {
    if (!boxless(el)) return el.getBoundingClientRect();
    const texts = [...el.childNodes].filter((n) => n.nodeType === 3 && n.data.trim()), range = document.createRange();
    if (!texts.length) return new DOMRect();
    range.setStart(texts[0], 0);
    range.setEnd(texts.at(-1), texts.at(-1).length);
    return range.getBoundingClientRect();
  };
  // The x at this share of the part of a box that is on the screen.
  const across = (box, share) => {
    const left = Math.max(box.left, 0), right = Math.min(box.right, innerWidth);
    return left + (right - left) * share;
  };
  // An element with `display: contents` draws its text but no box, so the element around it stands for its place.
  const boxless = (el) => getComputedStyle(el).display === 'contents';
  const around = (el) => el.parentElement ?? el.getRootNode().host;
  const holder = (el) => (el && boxless(el) ? holder(around(el)) : el);
  const alphas = new Map();
  // How much of an element shows after its own opacity and that of everything around it.
  const alpha = (el) => {
    if (!alphas.has(el)) alphas.set(el, (boxless(el) ? 1 : Number(getComputedStyle(el).opacity)) * (around(el) ? alpha(around(el)) : 1));
    return alphas.get(el);
  };
  const fade = (color, by) => {
    if (!color || by >= 1) return color;
    const left = Math.round((color.length === 9 ? parseInt(color.slice(7), 16) : 255) * by);
    return left ? color.slice(0, 7) + left.toString(16).padStart(2, '0') : null;
  };
  // The boxes a style adds with ::before and ::after. No point of the page leads to them, so their style tells the place.
  // They come in the order they are painted, the topmost last.
  const level = (style) => (style.position === 'static' ? 0 : (parseInt(style.zIndex, 10) || 0) + (style.zIndex < 0 ? 0 : 0.5));
  const added = (el) => ['::before', '::after'].map((name) => ({ style: getComputedStyle(el, name) })).filter(({ style }) => !['none', 'normal'].includes(style.content) && style.display !== 'none' && style.visibility === 'visible' && style.opacity > 0)
    .map(({ style }) => {
      const width = parseFloat(style.width) || 0, height = parseFloat(style.height) || 0, own = getComputedStyle(el);
      // Its place is known only when it is laid out from this element and not moved afterwards.
      const placed = style.position === 'absolute' && own.position !== 'static' && style.transform === 'none' && style.translate === 'none';
      const left = parseFloat(style.left), top = parseFloat(style.top);
      const covers = placed && left <= 0 && top <= 0 && left + width >= el.clientWidth && top + height >= el.clientHeight;
      const away = placed && own.overflow !== 'visible' && (left >= el.clientWidth || top >= el.clientHeight || left + width <= 0 || top + height <= 0);
      return { style, size: away ? 0 : width * height, covers };
    }).sort((a, b) => level(a.style) - level(b.style));
  // The topmost added box laid over all of an element, which hides the element's own background and the boxes below it.
  const over = (el, boxes = added(el)) => boxes.findLast(({ style, covers }) => covers && !(style.zIndex < 0) && style.opacity === '1' && (hex(style.backgroundColor)?.length === 7 || style.backgroundImage !== 'none'));
  const shown = (el) => over(el)?.style ?? getComputedStyle(el);
  const opaque = (el) => hex(shown(el).backgroundColor)?.length === 7 && alpha(el) === 1;
  const picture = (el) => el.matches(images) || shown(el).backgroundImage !== 'none';
  // What the first painted element shows: its colour, or null for an image, a gradient or a see-through colour.
  const painted = (stack) => {
    for (const el of stack) {
      const color = hex(shown(el).backgroundColor);
      if (picture(el)) return { el, color: null };
      if (color) return { el, color: opaque(el) ? color : null };
    }
    return { el: null, color: hex('Canvas') };
  };
  // The part of a box that no other surface covers, from a grid of points.
  const uncovered = (el, box) => {
    const rows = Math.min(40, Math.max(3, Math.ceil(box.height / 300)));
    let seen = 0;
    for (let row = 0; row < rows; row++)
      for (const column of [0.1, 0.5, 0.9]) {
        const stack = at(el, box, across(box, column), box.top + (box.height * (row + 0.5)) / rows), top = stack.indexOf(el);
        if (top >= 0 && !stack.slice(0, top).some((above) => opaque(above) || picture(above))) seen++;
      }
    return seen / (rows * 3);
  };
  // Whether an edge of a box is on the screen: nothing opaque from outside the box lies over it.
  const edged = (el, box) => {
    const middle = box.top + box.height / 2, inset = Math.min(0.5, box.width / 2, box.height / 2);
    return [[across(box, 0.5), box.top + inset], [across(box, 0.5), box.bottom - inset], [box.left + inset, middle], [box.right - inset, middle]].some(([x, y]) => {
      const stack = at(el, box, x, y), top = stack.indexOf(el);
      return top >= 0 && !stack.slice(0, top).some((above) => !el.contains(above) && opaque(above));
    });
  };
  const label = (el) => {
    const name = [...el.classList].slice(0, 2).map((c) => '.' + c).join('');
    return el.tagName.toLowerCase() + (el.id ? '#' + el.id : name);
  };
  const drawn = [];
  for (const el of elements) {
    const box = place(el), seat = holder(el);
    const visible = seat?.checkVisibility({ opacityProperty: true }) && getComputedStyle(el).visibility === 'visible';
    if (visible && box.width >= 1 && box.height >= 1 && box.right > 0 && box.left < innerWidth) drawn.push([el, box]);
  }
  // What a control draws by itself while it has no value.
  const blank = { submit: 'Submit', reset: 'Reset', file: 'No file chosen', date: 'mm/dd/yyyy', time: '--:-- --', month: '--------- ----', week: 'Week --, ----', 'datetime-local': 'mm/dd/yyyy, --:-- --' };
  const textless = ['checkbox', 'radio', 'range', 'color', 'image', 'hidden'];
  // The text a form control draws, which is no child of it, and the style it is drawn in; null for any other element.
  const control = (el) => {
    if (el.matches('select')) return el.multiple || el.size > 1 ? null : { text: el.selectedOptions[0]?.label ?? '', style: getComputedStyle(el) };
    if (!el.matches('input, textarea') || textless.includes(el.type)) return null;
    const text = el.value || (el.placeholder ? '' : blank[el.type] ?? '');
    return text ? { text, style: getComputedStyle(el) } : { text: el.placeholder, style: getComputedStyle(el, '::placeholder'), hint: true };
  };
  const out = [];
  let chars = 0;
  for (const [el, box] of drawn) {
    scrollTo({ top: 0, behavior: 'instant' });
    const style = getComputedStyle(el), area = Math.round(box.width * box.height), example = label(el);
    const add = (kind, value, amount) => value && amount > 0 && out.push({ kind, value, amount, at: example });
    const own = control(el), type = own?.style ?? style;
    const node = !own && [...el.childNodes].find((n) => n.nodeType === 3 && n.data.trim());
    const text = own ? own.text.trim() : [...el.childNodes].filter((n) => n.nodeType === 3).map((n) => n.data.trim()).join('');
    const range = document.createRange();
    if (node) range.selectNodeContents(node);
    const top = box.top + parseFloat(style.borderTopWidth) + parseFloat(style.paddingTop);
    const first = el.matches('textarea') ? { left: box.left, right: box.right, top, height: parseFloat(type.fontSize) } : box;
    const line = own ? first : node && range.getClientRects()[0];
    const stack = line ? at(el, box, across(line, 0.5), line.top + line.height / 2) : [];
    // Text that is clipped away or lies under something else is not on the screen. A picture may be see-through, so it hides nothing.
    const seat = stack.indexOf(holder(el)), covered = seat < 0 || stack.slice(0, seat).some((above) => !above.matches(images) && opaque(above));
    if (text && !covered && type.opacity > 0) {
      const n = [...text].length, size = parseFloat(type.fontSize);
      const color = fade(hex(type.color), alpha(el) * (own?.hint ? type.opacity : 1));
      chars += n;
      add('family', type.fontFamily.split(',')[0].replaceAll(/["']/g, '').trim(), n);
      add('size', type.fontSize, n);
      add('weight', type.fontWeight, n);
      if (type.lineHeight !== 'normal') add('line', String(Math.round((parseFloat(type.lineHeight) / size) * 100) / 100), n);
      if (type.letterSpacing !== 'normal') add('tracking', `${Math.round((parseFloat(type.letterSpacing) / size) * 1000) / 1000}em`, n);
      add('color', color, n);
      out.push({ kind: 'pair', value: color, amount: n, at: example, on: painted(stack.slice(seat)).color, large: size >= 24 || (size >= 18.66 && type.fontWeight >= 700) });
    }
    if (boxless(el)) continue;
    // A picture or gradient on the same element hides its colour.
    const all = added(el), cover = over(el, all), surface = cover || style.backgroundImage !== 'none' ? null : hex(style.backgroundColor);
    const boxes = all.slice(cover ? all.indexOf(cover) : 0).map((box) => ({ colour: box.style.backgroundImage === 'none' ? hex(box.style.backgroundColor) : null, size: box.size })).filter((box) => box.colour && box.size > 0);
    const open = surface || boxes.length ? uncovered(el, box) : 0;
    if (surface) add('surface', surface, Math.round(area * open));
    for (const { colour, size } of boxes) add('surface', colour, Math.round(size * open));
    const sides = ['Top', 'Right', 'Bottom', 'Left'].filter((side) => parseFloat(style[`border${side}Width`]) > 0 && style[`border${side}Style`] !== 'none');
    const borders = new Set(sides.map((side) => hex(style[`border${side}Color`])).filter(Boolean));
    const shadow = style.boxShadow !== 'none';
    const boxed = surface || cover || style.backgroundImage !== 'none' || borders.size || shadow;
    const radii = new Set(boxed ? ['TopLeft', 'TopRight', 'BottomRight', 'BottomLeft'].map((corner) => style[`border${corner}Radius`]).filter((radius) => parseFloat(radius) > 0) : []);
    const spaces = ['paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft', 'rowGap', 'columnGap'].map((name) => style[name]).filter((space) => parseFloat(space) > 0);
    if ((borders.size || radii.size || shadow || spaces.length) && edged(el, box)) {
      for (const border of borders) add('border', border, area);
      for (const radius of radii) add('radius', radius, area);
      if (shadow) add('shadow', style.boxShadow, area);
      for (const space of spaces) add('space', space, 1);
    }
  }
  for (const root of roots) root.adoptedStyleSheets = root.adoptedStyleSheets.filter((sheet) => sheet !== reach);
  scrollTo({ top: 0, behavior: 'instant' });
  const onScreen = (el) => {
    const box = el.getBoundingClientRect();
    return el.checkVisibility({ opacityProperty: true, visibilityProperty: true }) && box.width > 1 && box.height > 1 && box.right > 0 && box.bottom > 0 && box.left < innerWidth;
  };
  const checks = frames.filter((frame) => /captcha|challenges\.cloudflare\.com/i.test(frame.src) && onScreen(frame));
  return {
    records: out, chars, title: document.title,
    signIn: elements.some((el) => el.matches('input[type=password]') && onScreen(el)),
    // A badge or a check inside an ordinary form is part of the page. An open puzzle, or a page of little else, is a wall.
    captcha: checks.some((frame) => /\/bframe/.test(frame.src)) || (checks.length > 0 && chars < 1000),
  };
}

/** Contrast of a text colour, laid over its background when see-through, or null when the background is unknown or see-through. */
export function contrast(a, b) {
  if (!a || b?.length !== 7) return null;
  if (a.length === 9) {
    const part = parseInt(a.slice(7), 16) / 255, at = (hex, i) => parseInt(hex.slice(i, i + 2), 16);
    a = '#' + [1, 3, 5].map((i) => Math.round(at(a, i) * part + at(b, i) * (1 - part)).toString(16).padStart(2, '0')).join('');
  }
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
  // The run's own copy comes first, then the one in the slot image (deploy/slot/Dockerfile).
  for (const folder of [process.cwd(), '/opt/playwright'])
    try {
      return createRequire(join(folder, 'package.json'))('playwright-core');
    } catch (error) {
      if (error.code !== 'MODULE_NOT_FOUND') throw error;
    }
  console.error('playwright-core is not installed here: npm install --no-save playwright-core@1.64.1');
  process.exit(2);
}

/**
 * How Chromium starts. In a run the proxy variables name the node's outbound gate. Chromium speaks SOCKS5 to it, which
 * marks its traffic as a page's, as the browser host does (services/browser/src/egress.ts).
 */
export function launchOptions(env) {
  if (!env.HTTPS_PROXY) return {};
  const { host, hostname } = new URL(env.HTTPS_PROXY);
  const args = [
    '--webrtc-ip-handling-policy=disable_non_proxied_udp', '--force-webrtc-ip-handling-policy=disable_non_proxied_udp',
    `--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE ${hostname}`,
  ];
  if (env.NODE_EXTRA_CA_CERTS) {
    const key = new X509Certificate(readFileSync(env.NODE_EXTRA_CA_CERTS)).publicKey.export({ type: 'spki', format: 'der' });
    args.push(`--ignore-certificate-errors-spki-list=${createHash('sha256').update(key).digest('base64')}`);
  }
  return { chromiumSandbox: true, args, proxy: { server: `socks5://${host}`, bypass: '<-loopback>' } };
}

/** The gate holds a request that carries data out, a referrer included. Asked to send none, a page can load its styles. */
async function sendNoReferrer(context, page) {
  const session = await context.newCDPSession(page);
  session.on('Fetch.requestPaused', ({ requestId, responseStatusCode, responseHeaders = [] }) => {
    if (!responseStatusCode) return session.send('Fetch.continueRequest', { requestId }).catch(() => {});
    const kept = responseHeaders.filter(({ name }) => name.toLowerCase() !== 'referrer-policy');
    // A page that closes meanwhile takes the request with it.
    session.send('Fetch.continueResponse', { requestId, responseCode: responseStatusCode, responseHeaders: [...kept, { name: 'Referrer-Policy', value: 'no-referrer' }] }).catch(() => {});
  });
  await session.send('Fetch.enable', { patterns: ['Document', 'Stylesheet'].map((resourceType) => ({ resourceType, requestStage: 'Response' })) });
}

async function main() {
  const { values, positionals } = parseArgs({ allowPositionals: true, options: { out: { type: 'string' } } });
  if (positionals.length !== 1 || !values.out) {
    console.error(USAGE);
    process.exit(2);
  }
  const url = /^https?:/.test(positionals[0]) ? positionals[0] : pathToFileURL(resolve(positionals[0])).href;
  const browser = await playwright().chromium.launch(launchOptions(process.env)).catch((error) => {
    console.error(`no browser starts here: ${error.message}`);
    process.exit(2);
  });
  mkdirSync(values.out, { recursive: true });
  try {
    const views = await Promise.all(VIEWS.map(async ({ width, scheme }) => {
      const context = await browser.newContext({ viewport: { width, height: 900 }, colorScheme: scheme, reducedMotion: 'reduce' });
      const page = await context.newPage();
      if (process.env.HTTPS_PROXY) await sendNoReferrer(context, page);
      const lost = { stylesheet: new Set(), font: new Set() };
      // Chromium reports a stylesheet or font answered with an HTTP error as failed too.
      page.on('requestfailed', (request) => lost[request.resourceType()]?.add(request.url()));
      const response = await page.goto(url, { waitUntil: 'load', timeout: 30_000 }).catch((error) => ({ error }));
      if (response?.error) return { unopened: response.error.message.split('\n')[0] };
      // Content that waits for the scroll is drawn first.
      await page.evaluate(async () => {
        // Some pages grow for as long as anyone scrolls, so growth is followed for 40 screens at most.
        const start = document.documentElement.scrollHeight, end = Math.max(start, innerHeight * 40);
        for (let y = 0; y < Math.min(end, document.documentElement.scrollHeight); y += innerHeight) {
          scrollTo({ top: y, behavior: 'instant' });
          await new Promise((next) => requestAnimationFrame(() => requestAnimationFrame(next)));
        }
      });
      // A page that never stops asking for data is measured as it stands.
      await page.waitForLoadState('networkidle', { timeout: 5_000 }).catch(() => {});
      await page.evaluate(() => document.fonts.ready.then(() => {}));
      // Without its own styles the page would be measured in the browser's defaults.
      const [style] = lost.stylesheet;
      if (style) return { unopened: `${lost.stylesheet.size} of its stylesheets did not load, first ${style}` };
      const drawn = await page.evaluate(gather);
      const why = refusal({ status: response?.status() ?? 0, ...drawn });
      if (why) return { why };
      const name = `${width}-${scheme}`, picture = `${name}.png`;
      await page.screenshot({ path: join(values.out, picture) });
      return { name, picture, title: drawn.title, chars: drawn.chars, records: drawn.records, lost_fonts: [...lost.font], final: page.url() };
    }));
    const failed = views.find((view) => view.unopened);
    if (failed) {
      console.log(JSON.stringify({ result: 'unopened', url, reason: failed.unopened }));
      process.exitCode = 3;
      return;
    }
    const refused = views.find((view) => view.why);
    if (refused) {
      console.log(JSON.stringify({ result: 'refused', url, reason: refused.why }));
      process.exitCode = 1;
      return;
    }
    const measured = {
      url, final: views[0].final, title: views[0].title, measured_at: new Date().toISOString(),
      views: views.map(({ name, picture, chars, lost_fonts }) => ({ name, picture, chars, lost_fonts })),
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
