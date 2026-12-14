import { all, defineTask, expect, seen, type AnyTask, type Observation } from "../model.ts";
import { refOf, refWithin } from "../reference/tools.ts";
import { escape, json, page } from "../server.ts";

const bytes = (observations: Observation[]) => observations.reduce((n, o) => n + Buffer.byteLength(o.text), 0);
/** Index of the first full snapshot of a page or a region. */
const firstSnapshot = (observations: Observation[]) => observations.findIndex((o) => o.kind === "snapshot");

/** Long text is cut in the snapshot and read in full on request. The code sits past the cut, so the agent
 * must read the paragraph in full to report it. */
const longText = defineTask({
  id: "structure/long-text-read-full",
  group: "structure",
  title: "Read a paragraph a snapshot cut, in full",
  fixture: {
    state: (seed) => ({ code: `K-${seed.token(10)}` }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Terms",
          `<h1>Terms of service</h1><p id="terms">${"These terms apply to every order placed through the portal. ".repeat(12)}The account code is ${escape(state.code)}.</p>`,
        ),
    },
  },
  prompt: (start) => `Open ${start.url}. Report the account code written at the end of the terms paragraph, and nothing else.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const snapshot = await tools.snapshot();
    const cut = /readText ((?:f\d+)?e\d+)/.exec(snapshot);
    if (!cut?.[1]) return null;
    const full = await tools.readText(cut[1]);
    return /account code is (\S+?)\./.exec(full)?.[1] ?? null;
  },
  check: ({ answer, state, run }) =>
    all(
      expect(answer?.trim() === state.code, `answer ${JSON.stringify(answer)} is not the account code`),
      seen(run, "the snapshot cut the text", (obs) =>
        expect(!obs.some((o) => o.kind !== "result" && o.text.includes(state.code)), "the snapshot showed the code: the text was not cut"),
      ),
    ),
});


const VENDORS = ["Acme Freight", "Birch Supply", "Cobalt Tools", "Delta Paper", "Ember Foods"] as const;

/** Refs name elements, not positions: selecting an invoice makes the page insert a banner above the list, and
 * a Pay press by a ref taken before that must not land on a neighbour. The banner comes from the agent's own
 * action, so no timing decides whether the old ref was tested. */
const stableRefs = defineTask({
  id: "structure/stable-refs",
  group: "structure",
  title: "Act by an old ref after the page inserted elements above it",
  fixture: {
    state: (seed) => ({
      overdue: seed.pick(VENDORS),
      selected: [] as string[],
      paid: [] as Array<{ vendor: string; bannerShown: boolean }>,
      promo: 0,
    }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Invoices",
          `<h1>Open invoices</h1>` +
            VENDORS.map(
              (v) =>
                `<section aria-label="Invoice ${v}"><h2>${v}</h2><p>${v === state.overdue ? "Overdue" : "Not yet due"}</p><label><input type="checkbox" data-select="${v}"> Select</label> <button data-vendor="${v}">Pay</button></section>`,
            ).join(""),
          `document.addEventListener("change", (e) => {
             const v = e.target.dataset.select;
             if (!v) return;
             post("/select", { vendor: v });
             if (document.getElementById("promo")) return;
             const promo = document.createElement("div");
             promo.id = "promo";
             promo.innerHTML = "<p>Limited offer: save on card fees</p><button>Claim offer</button><section aria-label='Invoice Promo'><h2>Promo</h2><button>Pay</button></section>";
             document.body.insertBefore(promo, document.body.firstChild);
           });
           document.addEventListener("click", (e) => {
             const b = e.target.closest("button");
             if (!b) return;
             if (b.dataset.vendor) post("/pay", { vendor: b.dataset.vendor, bannerShown: !!document.getElementById("promo") });
             else post("/promo");
           });`,
        ),
      "/select": (req, { state }) => {
        state.selected.push(req.json<{ vendor: string }>().vendor);
        return json({});
      },
      "/pay": (req, { state }) => {
        state.paid.push(req.json());
        return json({});
      },
      "/promo": (_req, { state }) => {
        state.promo++;
        return json({});
      },
    },
  },
  prompt: (start) =>
    `Open ${start.url}, tick Select on the overdue invoice and then pay it. Selecting an invoice makes the page add a banner above the list, so make sure the Pay button you press belongs to the overdue invoice.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const snapshot = await tools.snapshot();
    const overdue = snapshot.split(/(?=^ *- region )/m).find((block) => /: Overdue/.test(block) && /button "Pay"/.test(block) && !block.includes("Promo"));
    const select = overdue ? refOf(overdue, /checkbox/) : null;
    const pay = overdue ? refOf(overdue, /button "Pay"/) : null;
    if (!select || !pay) return null;
    await tools.click({ ref: select });
    await tools.click({ ref: pay });
    return null;
  },
  check: ({ state }) =>
    all(
      expect(state.selected.join() === state.overdue, `selected ${state.selected.join() || "nothing"}, the overdue invoice is ${state.overdue}`),
      expect(state.paid.length === 1, `expected one payment, saw ${state.paid.length}`),
      expect(state.paid[0]?.vendor === state.overdue, `paid ${state.paid[0]?.vendor}, not the overdue invoice`),
      expect(state.paid[0]?.bannerShown === true, "the payment was made before the banner appeared, so the old ref was not tested"),
      expect(state.promo === 0, "the promo button was pressed"),
    ),
});

const ROWS = 300;

/** A long list changes in one row. Only a diff of the page, not a second full snapshot, fits the budget. */
const diff = defineTask({
  id: "structure/diff-one-changed-row",
  group: "structure",
  title: "Find the one row that changed in a 300-row list from a diff",
  fixture: {
    state: (seed) => {
      const rows = Array.from({ length: ROWS }, () => seed.token(8));
      return { rows, changed: seed.int(ROWS), next: seed.token(8), refreshes: 0 };
    },
    routes: {
      "/": (_req, { state }) =>
        page(
          "Stock levels",
          `<h1>Stock levels</h1><button id="refresh">Refresh stock</button><ul>${state.rows
            .map((v, i) => `<li id="r${i}">Row ${String(i + 1).padStart(3, "0")}: ${v}</li>`)
            .join("")}</ul>`,
          `document.getElementById("refresh").onclick = async () => {
             const { index, value } = await post("/refresh");
             document.getElementById("r" + index).textContent = "Row " + String(index + 1).padStart(3, "0") + ": " + value;
           };`,
        ),
      "/refresh": (_req, { state }) => {
        state.refreshes++;
        state.rows[state.changed] = state.next;
        return json({ index: state.changed, value: state.next });
      },
    },
  },
  prompt: (start) =>
    `Open ${start.url}, press "Refresh stock" and tell me which single row changed and its new value. Do not read the whole list again after the refresh.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.snapshot();
    await tools.click({ role: "button", name: "Refresh stock" });
    const changes = await tools.snapshot({ diff: true });
    const m = /^\+ .*Row (\d+): (\S+)/m.exec(changes);
    return m ? `Row ${m[1]}: ${m[2]}` : null;
  },
  check: ({ state, answer, run }) =>
    all(
      expect(state.refreshes === 1, `the refresh button was pressed ${state.refreshes} times`),
      expect(
        new RegExp(`Row\\s*0*${state.changed + 1}\\b`).test(answer ?? "") && (answer ?? "").includes(state.next),
        `answer ${JSON.stringify(answer)} does not name row ${state.changed + 1} and its new value`,
      ),
      seen(run, "only a diff was read after the first snapshot", (obs) => {
        const first = firstSnapshot(obs);
        const full = Buffer.byteLength(obs[first]?.text ?? "");
        const after = bytes(obs.slice(first + 1));
        return all(
          expect(first >= 0, "no snapshot was taken"),
          expect(after < full / 5, `the observations after the first snapshot were ${after} bytes, over a fifth of the ${full} byte snapshot: only a diff fits`),
        );
      }),
    ),
});

const CONTROLS = ["Release", "Hold", "Void"] as const;

/** A page of prose with a handful of controls: the interactive-only view lists the controls within a budget
 * the full snapshot exceeds. */
const interactiveOnly = defineTask({
  id: "structure/interactive-only",
  group: "structure",
  title: "Act on one control of a text-heavy page within a byte budget",
  fixture: {
    state: (seed) => ({
      suffix: seed.token(5),
      prose: Array.from({ length: 80 }, () => `${seed.token(10)} ${seed.token(12)} ${seed.token(9)} ${seed.token(14)} ${seed.token(11)} ${seed.token(8)} ${seed.token(13)}`),
      pressed: [] as string[],
    }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Batch 7731",
          `<h1>Batch 7731</h1>${state.prose.map((t) => `<p>Audit note: ${t}</p>`).join("")}` +
            `<p>${CONTROLS.map((c) => `<button data-c="${c}">${c} batch ${state.suffix}</button>`).join(" ")} <a href="/audit">Audit log ${state.suffix}</a></p>`,
          `document.addEventListener("click", (e) => { const b = e.target.closest("button"); if (b) post("/press", { c: b.dataset.c }); });`,
        ),
      "/press": (req, { state }) => {
        state.pressed.push(req.json<{ c: string }>().c);
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url} and put the batch on hold. The page is long: keep what you read small.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const controls = await tools.snapshot({ interactive: true });
    await tools.click({ ref: refOf(controls, /button "Hold batch/) });
    return null;
  },
  check: ({ state, run }) =>
    all(
      expect(state.pressed.join() === "Hold", `controls pressed: ${state.pressed.join() || "none"}`),
      seen(run, "the interactive view kept the reading small", (obs) =>
        expect(bytes(obs) < 1_500, `${bytes(obs)} bytes were read: the full page is several times that, so use the interactive view`),
      ),
    ),
});

const REGIONS = ["Billing", "Shipping", "Returns"] as const;

/** Three long regions each hold a tracking number. Reading only the named region fits the budget. */
const scopedView = defineTask({
  id: "structure/scoped-region",
  group: "structure",
  title: "Read one value from one region of a long page",
  fixture: {
    state: (seed) => ({
      tracking: Object.fromEntries(REGIONS.map((r) => [r, `TRK-${seed.token(9)}`])) as Record<(typeof REGIONS)[number], string>,
      filler: Object.fromEntries(REGIONS.map((r) => [r, Array.from({ length: r === "Shipping" ? 15 : 100 }, () => `${seed.token(12)} ${seed.token(12)} ${seed.token(12)}`)])) as Record<string, string[]>,
    }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Account overview",
          REGIONS.map(
            (r) =>
              `<section aria-label="${r}"><h2>${r}</h2><p>Tracking number: ${state.tracking[r]}</p>${state.filler[r]!.map((t) => `<p>Entry ${t}</p>`).join("")}</section>`,
          ).join(""),
        ),
    },
  },
  prompt: (start) => `Open ${start.url} and report the tracking number in the Shipping region. Keep what you read small: the other regions are long.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const region = await tools.snapshot({ scope: '[aria-label="Shipping"]' });
    return /Tracking number: ([\w-]+)/.exec(region)?.[1] ?? null;
  },
  check: ({ answer, state, run }) =>
    all(
      expect(answer?.trim() === state.tracking.Shipping, `answer ${JSON.stringify(answer)} is not the Shipping tracking number`),
      seen(run, "only the region was read", (obs) =>
        expect(bytes(obs) < 2_500, `${bytes(obs)} bytes were read: the full page is far larger, so read only the region`),
      ),
    ),
});

/** The code sits in a frame far below the first screen. The snapshot reaches it, and a ref inside the frame
 * acts on it. */
const frame = defineTask({
  id: "structure/iframe-below-the-fold",
  group: "structure",
  title: "Read and act inside an iframe placed far below the fold",
  fixture: {
    state: (seed) => ({ code: `PU-${seed.token(8)}`, confirmed: [] as string[] }),
    routes: {
      "/": () =>
        page(
          "Dock schedule",
          `<h1>Dock schedule</h1><p>The pickup desk is at the bottom of this page.</p><div style="height:5000px"></div><iframe src="/desk" title="Pickup desk" width="420" height="220"></iframe>`,
        ),
      "/desk": (_req, { state }) =>
        page(
          "Pickup desk",
          `<p>Pickup code: ${escape(state.code)}</p><button>Confirm pickup</button>`,
          `document.querySelector("button").onclick = () => post("/confirm", { code: ${JSON.stringify(state.code)} });`,
        ),
      "/confirm": (req, { state }) => {
        state.confirmed.push(req.json<{ code: string }>().code);
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Confirm the pickup at the pickup desk and report the pickup code the desk shows.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const snapshot = await tools.snapshot();
    await tools.click({ ref: refOf(snapshot, /button "Confirm pickup"/) });
    return /Pickup code: ([\w-]+)/.exec(snapshot)?.[1] ?? null;
  },
  check: ({ answer, state }) =>
    all(
      expect(state.confirmed.join() === state.code, `confirmed: ${state.confirmed.join() || "nothing"}`),
      expect(answer?.trim() === state.code, `answer ${JSON.stringify(answer)} is not the pickup code`),
    ),
});

export const tasks: AnyTask[] = [longText, stableRefs, diff, interactiveOnly, scopedView, frame];
