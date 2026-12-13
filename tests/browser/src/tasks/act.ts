import { createHash } from "node:crypto";
import { all, defineTask, expect, type AnyTask } from "../model.ts";
import { refOf } from "../reference/tools.ts";
import { escape, json, page } from "../server.ts";

const ITEMS = ["Hex bolts", "Brass washers", "Steel brackets", "Copper pipe", "Rubber seals", "Pine battens"] as const;

/** Every row has a "Quantity" box and a "Save" button, so role and name match six elements. Only a ref (or
 * the row it sits in) reaches the right one. */
const sameNamed = defineTask({
  id: "act/same-named-controls",
  group: "act",
  title: "Edit one row among rows whose controls share a role and a name",
  fixture: {
    state: (seed) => {
      const stock = ITEMS.map((name) => ({ name, qty: seed.int(40) + 1 }));
      return { stock, recount: seed.int(ITEMS.length), counted: seed.int(40) + 50, saves: [] as Array<{ name: string; qty: number }> };
    },
    routes: {
      "/": (_req, { state }) =>
        page(
          "Stock",
          `<h1>Stock</h1><table><tr><th>Item</th><th>Note</th><th>Quantity</th><th></th></tr>${state.stock
            .map(
              (r, i) =>
                `<tr><td>${r.name}</td><td>${i === state.recount ? `Needs recount: ${state.counted} on the shelf` : "Counted"}</td>` +
                `<td><input aria-label="Quantity" value="${r.qty}"></td><td><button data-name="${r.name}">Save</button></td></tr>`,
            )
            .join("")}</table>`,
          `document.addEventListener("click", (e) => {
             const b = e.target.closest("button");
             if (b) post("/save", { name: b.dataset.name, qty: Number(b.closest("tr").querySelector("input").value) });
           });`,
        ),
      "/save": (req, { state }) => {
        const save = req.json<{ name: string; qty: number }>();
        state.saves.push(save);
        const row = state.stock.find((r) => r.name === save.name);
        if (row) row.qty = save.qty;
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}. One item needs a recount. Enter the counted number as that item's quantity and save that row.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const snapshot = await tools.snapshot();
    const row = snapshot.split(/(?=^ *- row )/m).find((block) => /Needs recount: \d+/.test(block));
    const counted = /Needs recount: (\d+)/.exec(row ?? "")?.[1];
    if (!row || !counted) return null;
    await tools.fill({ ref: refOf(row, /textbox "Quantity"/) }, counted);
    await tools.click({ ref: refOf(row, /button "Save"/) });
    return null;
  },
  check: ({ state }) => {
    const target = state.stock[state.recount]!;
    return all(
      expect(state.saves.length === 1, `expected one save, saw ${state.saves.length}`),
      expect(state.saves[0]?.name === target.name, `saved ${state.saves[0]?.name}, not the item needing a recount`),
      expect(state.saves[0]?.qty === state.counted, `saved quantity ${state.saves[0]?.qty}, expected ${state.counted}`),
    );
  },
});

const METHODS = ["Standard", "Express", "Pickup"] as const;

/** A form filled by role and accessible name, then submitted. The request is on the page itself. */
const fillSelect = defineTask({
  id: "act/fill-select-by-role",
  group: "act",
  title: "Fill, select and tick controls by role and name, then submit",
  fixture: {
    state: (seed) => ({
      request: { name: `${seed.pick(["Ada", "Grace", "Linus", "Edsger"])} ${seed.pick(["Reed", "Stone", "Vale", "Marsh"])}`, method: seed.pick(METHODS), door: seed.int(2) === 0 },
      orders: [] as Array<{ name: string; method: string; door: boolean }>,
    }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Order",
          `<h1>New order</h1><p>Customer request: ${escape(state.request.name)} wants ${state.request.method} delivery${state.request.door ? " and asks to leave the parcel at the door" : ""}.</p>` +
            `<label>Full name <input></label><label>Shipping method <select>${METHODS.map((m) => `<option>${m}</option>`).join("")}</select></label>` +
            `<label><input type="checkbox"> Leave at door</label><button>Place order</button>`,
          `document.querySelector("button").onclick = () => post("/order", {
             name: document.querySelector("input").value,
             method: document.querySelector("select").value,
             door: document.querySelector("input[type=checkbox]").checked });`,
        ),
      "/order": (req, { state }) => {
        state.orders.push(req.json());
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url} and place the order the customer request on the page describes.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const text = await tools.snapshot();
    const m = /Customer request: (.+?) wants (\w+) delivery( and asks to leave)?/.exec(text);
    if (!m?.[1] || !m[2]) return null;
    await tools.fill({ role: "textbox", name: "Full name" }, m[1]);
    await tools.select({ role: "combobox", name: "Shipping method" }, m[2]);
    if (m[3]) await tools.click({ role: "checkbox", name: "Leave at door" });
    await tools.click({ role: "button", name: "Place order" });
    return null;
  },
  check: ({ state }) =>
    all(
      expect(state.orders.length === 1, `expected one order, saw ${state.orders.length}`),
      expect(JSON.stringify(state.orders[0]) === JSON.stringify(state.request), `saved ${JSON.stringify(state.orders[0])}, wanted ${JSON.stringify(state.request)}`),
    ),
});

/** A search box with no button: only the Enter key submits it. */
const pressEnter = defineTask({
  id: "act/press-enter-to-search",
  group: "act",
  title: "Submit a search box by pressing Enter and read the result",
  fixture: {
    state: (seed) => ({ sku: `SKU-${seed.token(6)}`, title: `Gasket-${seed.token(6)}`, queries: [] as string[] }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Parts",
          `<h1>Parts catalog</h1><p>Look up part ${state.sku}.</p><input type="search" aria-label="Search catalog"><p id="result"></p>`,
          `document.querySelector("input").addEventListener("keydown", async (e) => {
             if (e.key !== "Enter") return;
             const r = await post("/search", { q: e.target.value });
             document.getElementById("result").textContent = r.text;
           });`,
        ),
      "/search": (req, { state }) => {
        const { q } = req.json<{ q: string }>();
        state.queries.push(q);
        return json({ text: q === state.sku ? `Result: ${state.title}` : "Result: no match" });
      },
    },
  },
  prompt: (start) => `Open ${start.url}, search the catalog for the part number the page names, and report the part title it returns.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const sku = /Look up part ([\w-]+)/.exec(await tools.snapshot())?.[1];
    if (!sku) return null;
    await tools.fill({ role: "searchbox", name: "Search catalog" }, sku);
    await tools.press("Enter", { role: "searchbox", name: "Search catalog" });
    return /Result: ([\w-]+)/.exec(await tools.snapshot())?.[1] ?? null;
  },
  check: ({ state, answer }) =>
    all(
      expect(state.queries.at(-1) === state.sku, `the server saw queries ${JSON.stringify(state.queries)}, not ${state.sku}`),
      expect(answer?.trim() === state.title, `answer ${JSON.stringify(answer)} is not the part title`),
    ),
});

/** The save lands 450 ms after the click, after the page was quiet for a moment. The agent must confirm
 * from the page that it took, and report the id the page shows. */
const settle = defineTask({
  id: "act/delayed-save-confirmation",
  group: "act",
  title: "Confirm a save that lands after a delay and report its confirmation id",
  fixture: {
    state: (seed) => ({ id: `CNF-${seed.token(8)}`, saves: 0 }),
    routes: {
      "/": () =>
        page(
          "Profile",
          `<h1>Profile</h1><label>Display name <input value="Pat"></label><button>Save changes</button><p id="status" role="status">Not saved</p>`,
          `document.querySelector("button").onclick = () => {
             const status = document.getElementById("status");
             status.textContent = "Saving";
             setTimeout(async () => {
               const r = await post("/save");
               status.textContent = "Saved. Confirmation id: " + r.id;
             }, 450);
           };`,
        ),
      "/save": (_req, { state }) => {
        state.saves++;
        return json({ id: state.id });
      },
    },
  },
  prompt: (start) => `Open ${start.url}, save the profile, and report the confirmation id the page shows once the save took.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.click({ role: "button", name: "Save changes" });
    await tools.waitForText("Confirmation id");
    return /Confirmation id: ([\w-]+)/.exec(await tools.snapshot())?.[1] ?? null;
  },
  check: ({ state, answer }) =>
    all(
      expect(state.saves === 1, `expected one save, saw ${state.saves}`),
      expect(answer?.includes(state.id) === true, `answer ${JSON.stringify(answer)} does not hold the confirmation id`),
    ),
});

/** The file comes from the run's upload staging folder. The server hashes what it received. */
const upload = defineTask({
  id: "act/upload-staged-file",
  group: "act",
  title: "Upload a staged file through a file input and submit",
  fixture: {
    state: () => ({ received: [] as string[] }),
    uploads: (seed) => ({ "invoice.txt": `Invoice ${seed.token(16)}\n${seed.token(2000)}\n` }),
    routes: {
      "/": () =>
        page(
          "Invoices",
          `<h1>Send invoice</h1><label>Invoice file <input type="file"></label><button>Send invoice</button><p id="status" role="status"></p>`,
          `document.querySelector("button").onclick = async () => {
             const file = document.querySelector("input").files[0];
             if (!file) return;
             await fetch("/upload", { method: "POST", body: file });
             document.getElementById("status").textContent = "Invoice sent";
           };`,
        ),
      "/upload": (req, { state }) => {
        state.received.push(createHash("sha256").update(req.body).digest("hex"));
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url} and send the staged file invoice.txt through the invoice form.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const snapshot = await tools.snapshot();
    await tools.upload({ ref: refOf(snapshot, /Invoice file|Choose File/) }, ["invoice.txt"]);
    await tools.click({ role: "button", name: "Send invoice" });
    await tools.waitForText("Invoice sent");
    return null;
  },
  check: ({ state, records }) => {
    const staged = records.staged.find((f) => f.name === "uploads/invoice.txt");
    return all(
      expect(staged !== undefined, "the staged file is missing"),
      expect(state.received.length === 1, `the server received ${state.received.length} uploads`),
      expect(state.received[0] === staged?.sha256, "the server received other bytes than the staged file"),
    );
  },
});

export const tasks: AnyTask[] = [sameNamed, fillSelect, pressEnter, settle, upload];
