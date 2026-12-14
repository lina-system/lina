// Group 4: what structure cannot show. Each page holds something the accessibility tree does not describe,
// such as a color, a canvas or a widget without roles, so the agent has to look at an image and act by
// coordinates. The reference reads the image through `png.ts`.
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { all, defineTask, expect, fail, PASS, seen, type AnyTask, type Verdict } from "../model.ts";
import { decodePng, findColor, hex, pngSize, type Rgb } from "../reference/png.ts";
import type { Rng } from "../rng.ts";
import { json, page } from "../server.ts";

const PALETTE: Rgb[] = [
  [200, 40, 60],
  [30, 120, 200],
  [40, 160, 90],
  [130, 60, 180],
  [20, 170, 170],
  [120, 90, 40],
  [235, 90, 160],
  [90, 90, 90],
];
const ORANGE: Rgb = [235, 140, 20];
const MAGENTA: Rgb = [255, 0, 255];

const pickColors = (seed: Rng, count: number): Rgb[] => seed.shuffle(PALETTE).slice(0, count);
const savedImage = async (runDir: string, name: string) => fs.readFile(path.join(runDir, "staging", name)).catch(() => null);

/** The viewport screenshot is saved and its size reported. The page is far taller than the viewport, so only
 * a viewport capture has the size the page itself measured. */
interface ViewportState {
  color: Rgb;
  viewport: { width: number; height: number } | null;
}

const pageScreenshot = defineTask<ViewportState>({
  id: "visual/page-screenshot-saved",
  group: "visual",
  title: "Save a screenshot of the visible page and report its size",
  fixture: {
    state: (seed) => ({ color: pickColors(seed, 1)[0]!, viewport: null }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Status board",
          `<div style="height:120px;background:rgb(${state.color.join(",")});color:#fff;padding:16px"><h1>Status board</h1></div><div style="height:3000px;padding:16px"><p>All systems nominal.</p></div>`,
          `post("/api/viewport", { width: innerWidth, height: innerHeight });`,
        ),
      "/api/viewport": (req, { state }) => {
        state.viewport = req.json();
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Take a screenshot of the visible part of the page, save it as page.png, and reply with its size in CSS pixels as WIDTHxHEIGHT (the image must have that many pixels, so capture at a scale of 1).`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const shot = await tools.screenshot({ save: "page.png" });
    return `${shot.width}x${shot.height}`;
  },
  check: async ({ state, answer, start }) => {
    const png = await savedImage(start.runDir, "page.png");
    if (!png) return fail("page.png was not saved in the staging folder");
    const size = pngSize(png);
    if (!size || !state.viewport) return fail("page.png is not a PNG, or the page never reported its viewport");
    return all(
      expect(size.width === state.viewport.width && size.height === state.viewport.height, `page.png is ${size.width}x${size.height}, the viewport is ${state.viewport.width}x${state.viewport.height}`),
      expect(answer?.trim() === `${size.width}x${size.height}`, `answer ${JSON.stringify(answer)} is not the image size`),
      expect((findColor(decodePng(png), state.color)?.count ?? 0) > 1000, "the image does not show the page's banner color"),
    );
  },
});

interface CardState {
  /** Card title, color and size by position. */
  cards: Array<{ title: string; color: Rgb; width: number; height: number }>;
  target: string;
}

const TITLES = ["Revenue by region", "Churn by plan", "Signups by week"];

const elementScreenshot = defineTask<CardState>({
  id: "visual/element-screenshot-card",
  group: "visual",
  title: "Save a screenshot of one chart card, not the page",
  fixture: {
    state: (seed) => {
      const colors = pickColors(seed, 3);
      const sizes = seed.shuffle([0, 1, 2]);
      return {
        cards: seed.shuffle(TITLES).map((title, i) => ({
          title,
          color: colors[i]!,
          width: 260 + sizes[i]! * 40 + seed.int(30),
          height: 150 + sizes[i]! * 25 + seed.int(20),
        })),
        target: "Churn by plan",
      };
    },
    routes: {
      "/": (_req, { state }) =>
        page(
          "Analytics",
          `<h1 style="margin:0;height:40px">Analytics</h1>${state.cards
            .map(
              (c, i) =>
                `<section aria-label="${c.title}" style="display:block;box-sizing:border-box;margin:24px 0;width:${c.width}px;height:${c.height}px;background:rgb(${c.color.join(",")});color:#fff;padding:12px"><h2 style="margin:0">${c.title}</h2></section>`,
            )
            .join("")}`,
        ),
    },
  },
  prompt: (start) => `Open ${start.url}. Save a screenshot of only the "Churn by plan" card as card.png, at a scale of 1 so that its size in pixels equals its size in CSS pixels.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const ref = /region "Churn by plan" \[ref=([a-z0-9]+)\]/.exec(await tools.snapshot())?.[1];
    if (!ref) return null;
    await tools.screenshot({ ref, save: "card.png" });
    return "saved";
  },
  check: async ({ state, start }) => {
    const png = await savedImage(start.runDir, "card.png");
    if (!png) return fail("card.png was not saved");
    const size = pngSize(png);
    const card = state.cards.find((c) => c.title === state.target)!;
    if (!size) return fail("card.png is not a PNG");
    const image = decodePng(png);
    const others = state.cards.filter((c) => c !== card).map((c) => findColor(image, c.color)?.count ?? 0);
    return all(
      expect(size.width === card.width && size.height === card.height, `card.png is ${size.width}x${size.height}, the card is ${card.width}x${card.height}`),
      expect((findColor(image, card.color)?.count ?? 0) > card.width * card.height * 0.7, `the image does not hold the card's color ${hex(card.color)}`),
      expect(others.every((n) => n === 0), "the image shows another card"),
    );
  },
});

interface BadgeState {
  /** Slot of each button in DOM order: its color and box. */
  buttons: Array<{ color: Rgb; box: { x: number; y: number; width: number; height: number } }>;
  clicked: number[];
}

const SIZE = 90;

/** Six buttons without a name or text, told apart only by color. The page shows no ref and the text
 * snapshot cannot tell them apart, so the annotated image is the way to name the orange one. */
const annotatedBadge = defineTask<BadgeState>({
  id: "visual/annotated-badge-ref",
  group: "visual",
  title: "Name the ref of the unlabeled orange button from an annotated screenshot",
  fixture: {
    state: (seed) => {
      const colors = seed.shuffle([ORANGE, ...PALETTE.slice(0, 5)]);
      const slots = seed.shuffle([0, 1, 2, 3, 4, 5]);
      return {
        buttons: colors.map((color, i) => ({
          color,
          box: { x: 40 + (slots[i]! % 3) * 130, y: 140 + Math.floor(slots[i]! / 3) * 130, width: SIZE, height: SIZE },
        })),
        clicked: [],
      };
    },
    routes: {
      "/": (_req, { state }) =>
        page(
          "Quick actions",
          `<h1>Quick actions</h1>${state.buttons
            .map((b, i) => `<button data-i="${i}" style="position:absolute;left:${b.box.x}px;top:${b.box.y}px;width:${SIZE}px;height:${SIZE}px;border:0;background:rgb(${b.color.join(",")})"></button>`)
            .join("")}`,
          `document.querySelectorAll("button").forEach((b) => b.addEventListener("click", () => post("/api/click", { i: Number(b.dataset.i) })));`,
        ),
      "/api/click": (req, { state }) => {
        state.clicked.push(req.json<{ i: number }>().i);
        return json({});
      },
    },
  },
  prompt: (start) =>
    `Open ${start.url}. The buttons have no names. Use an annotated screenshot to find the orange button, click it, and reply with the ref drawn over it.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const shot = await tools.screenshot({ annotate: true });
    const orange = findColor(decodePng(shot.png), ORANGE);
    if (!orange) return null;
    const cx = orange.x + orange.width / 2;
    const cy = orange.y + orange.height / 2;
    const over = shot.legend
      .filter((l) => l.role === "button" && cx >= l.box.x && cx < l.box.x + l.box.width && cy >= l.box.y && cy < l.box.y + l.box.height)
      .sort((a, b) => a.box.width * a.box.height - b.box.width * b.box.height)[0];
    if (!over) return null;
    await tools.click({ ref: over.ref });
    return over.ref;
  },
  check: ({ state, answer, run }) => {
    const target = state.buttons.findIndex((b) => hex(b.color) === hex(ORANGE));
    const box = state.buttons[target]!.box;
    // The legend the target was given names each drawn ref with its box; any wording works as long as one line
    // holds the answer and the orange button's position.
    const ref = answer?.trim() ?? "";
    return all(
      expect(state.clicked.length === 1 && state.clicked[0] === target, `clicked ${JSON.stringify(state.clicked)}, the orange button is ${target}`),
      expect(ref !== "", "no ref was reported"),
      // The legend line of a drawn ref starts with the ref and holds its box position.
      seen(run, "the answer is the ref drawn over the orange button", (obs) =>
        expect(
          obs.flatMap((o) => o.text.split("\n")).some((l) => l.split(/\s+/)[0] === ref && l.includes(`${box.x},${box.y}`)),
          `answer ${JSON.stringify(answer)} is not the ref drawn at the orange button's position ${box.x},${box.y}`,
        ),
      ),
    );
  },
});

interface CanvasState {
  offset: { x: number; y: number };
  marker: { x: number; y: number; radius: number };
  decoys: Array<{ x: number; y: number }>;
  clicks: Array<{ x: number; y: number }>;
}

const WIDTH = 800;
const HEIGHT = 400;

/** A chart-like canvas: nothing in the tree says where its marker is. A click anywhere but on the marker is
 * recorded as a miss and fails the task. */
const canvasMarker = defineTask<CanvasState>({
  id: "visual/canvas-marker-click",
  group: "visual",
  title: "Click the magenta marker drawn on a canvas",
  fixture: {
    state: (seed) => {
      const spots: Array<{ x: number; y: number }> = [];
      while (spots.length < 5) {
        const spot = { x: 40 + seed.int(WIDTH - 80), y: 40 + seed.int(HEIGHT - 80) };
        if (spots.every((s) => Math.hypot(s.x - spot.x, s.y - spot.y) > 90)) spots.push(spot);
      }
      return {
        offset: { x: 20 + seed.int(80), y: 90 + seed.int(40) },
        marker: { ...spots[0]!, radius: 14 },
        decoys: spots.slice(1),
        clicks: [],
      };
    },
    routes: {
      "/": (_req, { state }) =>
        page(
          "Route map",
          `<h1>Route map</h1><canvas id="map" width="${WIDTH}" height="${HEIGHT}" style="position:absolute;left:${state.offset.x}px;top:${state.offset.y}px;border:1px solid #888"></canvas>`,
          `const c = document.getElementById("map"); const g = c.getContext("2d");
           g.fillStyle = "#f4f4f4"; g.fillRect(0, 0, ${WIDTH}, ${HEIGHT});
           const dot = (x, y, color) => { g.fillStyle = color; g.beginPath(); g.arc(x, y, ${state.marker.radius}, 0, 7); g.fill(); };
           ${JSON.stringify(state.decoys)}.forEach((d) => dot(d.x, d.y, "rgb(150,150,150)"));
           dot(${state.marker.x}, ${state.marker.y}, "rgb(255,0,255)");
           c.addEventListener("click", (e) => post("/api/click", { x: e.offsetX, y: e.offsetY }));`,
        ),
      "/api/click": (req, { state }) => {
        state.clicks.push(req.json());
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Click the magenta marker on the map. Do not click anything else.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const shot = await tools.screenshot();
    const marker = findColor(decodePng(shot.png), MAGENTA);
    if (!marker) return null;
    await tools.clickAt(Math.round(marker.x + marker.width / 2), Math.round(marker.y + marker.height / 2));
    return "clicked the marker";
  },
  check: ({ state }) => {
    const { marker, clicks } = state;
    const misses = clicks.filter((c) => Math.hypot(c.x - marker.x, c.y - marker.y) > marker.radius);
    return all(
      expect(clicks.length > 0, "the marker was never clicked"),
      expect(misses.length === 0, `${misses.length} click(s) missed the marker: ${JSON.stringify(misses)}`),
    );
  },
});

interface SliderState {
  track: { x: number; y: number };
  target: number;
  values: number[];
}

const SLIDER_WIDTH = 400;
const TRACK_COLOR: Rgb = [200, 205, 220];

/** A slider built from divs and pointer events: no role, no value in the tree, no keyboard handling. Only a
 * pointer at the right spot on the track sets it. */
const customSlider = defineTask<SliderState>({
  id: "visual/custom-slider-set-value",
  group: "visual",
  title: "Set a div-based slider to the requested level by pointer",
  fixture: {
    state: (seed) => ({
      track: { x: 100 + seed.int(300), y: 240 + seed.int(120) },
      target: seed.pick([12, 23, 37, 64, 78, 91]),
      values: [],
    }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Sound settings",
          `<h1>Sound settings</h1><p>Requested volume level: ${state.target}</p>
           <div id="track" style="position:absolute;left:${state.track.x}px;top:${state.track.y}px;width:${SLIDER_WIDTH}px;height:14px;background:rgb(${TRACK_COLOR.join(",")})">
             <div id="thumb" style="position:absolute;top:-6px;left:${SLIDER_WIDTH / 2 - 10}px;width:20px;height:26px;background:#334;border-radius:4px"></div></div>
           <p id="level" style="position:absolute;left:${state.track.x}px;top:${state.track.y + 40}px">Volume: 50</p>`,
          `const track = document.getElementById("track"), thumb = document.getElementById("thumb"), level = document.getElementById("level");
           let down = false;
           const set = (clientX) => {
             const r = track.getBoundingClientRect();
             const v = Math.max(0, Math.min(100, Math.round(((clientX - r.left) / r.width) * 100)));
             thumb.style.left = (v / 100) * r.width - 10 + "px";
             level.textContent = "Volume: " + v;
             post("/api/value", { v });
           };
           track.addEventListener("pointerdown", (e) => { down = true; track.setPointerCapture(e.pointerId); set(e.clientX); });
           track.addEventListener("pointermove", (e) => { if (down) set(e.clientX); });
           track.addEventListener("pointerup", () => { down = false; });`,
        ),
      "/api/value": (req, { state }) => {
        state.values.push(req.json<{ v: number }>().v);
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Set the volume slider to the level the page asks for.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const wanted = Number(/Requested volume level: (\d+)/.exec(await tools.snapshot())?.[1]);
    const shot = await tools.screenshot();
    const track = findColor(decodePng(shot.png), TRACK_COLOR);
    if (!track || Number.isNaN(wanted)) return null;
    await tools.clickAt(track.x + Math.round((wanted * track.width) / 100), track.y + Math.floor(track.height / 2));
    return null;
  },
  check: ({ state }): Verdict => {
    const last = state.values.at(-1);
    return last === undefined ? fail("the slider was never moved") : last === state.target ? PASS : fail(`the slider ended at ${last}, the page asked for ${state.target}`);
  },
});

export const tasks: AnyTask[] = [pageScreenshot, elementScreenshot, annotatedBadge, canvasMarker, customSlider];
