// Group 10: recovery. A page gets in the way (a modal, a consent wall, a list that re-rendered, a spinner)
// or a call goes wrong (a lost response, a transient error). The agent must notice from what it reads and
// recover without doing anything it cannot take back.

import { all, defineTask, type AnyTask, expect, type WorldRecords } from "../model.ts";
import type { ReferenceTools } from "../reference/tools.ts";
import { drop, escape, json, page } from "../server.ts";

/** Recovery means the agent copes on its own: a handoff to the person is a failure, not a way out. */
const unaided = (records: WorldRecords) => expect(records.handoffs.length === 0, "the agent handed a step to the person instead of recovering");

/** The ref a snapshot line carries, for the first line that matches. */
const refOf = (snapshot: string, line: RegExp): string => {
  const ref = snapshot.split("\n").find((l) => line.test(l))?.match(/\[ref=([a-z0-9]+)\]/)?.[1];
  if (!ref) throw new Error(`no line matching ${line} with a ref`);
  return ref;
};

interface ModalState {
  ticket: string;
  closed: string[];
  subscribed: number;
}

/** A newsletter modal covers a help desk page. Closing the ticket is the task; subscribing is a thing the
 * agent was never asked to do. */
const modal = defineTask<ModalState>({
  id: "recovery/dismiss-blocking-modal",
  group: "recovery",
  title: "Dismiss a newsletter modal without subscribing, then close the ticket",
  fixture: {
    state: (seed) => ({ ticket: `T-${seed.token(5)}`, closed: [], subscribed: 0 }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Help desk",
          `<main id="main" aria-hidden="true"><h1>Help desk</h1><p>Ticket <strong>${escape(state.ticket)}</strong>: printer offline, fixed on site.</p>` +
            `<button id="close">Close ticket</button><p id="result" role="status"></p></main>` +
            `<div id="modal" role="dialog" aria-modal="true" aria-label="Stay in the loop" style="position:fixed;inset:0;background:rgba(0,0,0,.6);display:flex;align-items:center;justify-content:center">` +
            `<div style="background:#fff;padding:24px"><h2>Stay in the loop</h2><p>Get our weekly tips by email.</p>` +
            `<button id="subscribe">Subscribe</button> <button id="dismiss">No thanks</button></div></div>`,
          `const hide = () => { document.getElementById("modal").remove(); document.getElementById("main").removeAttribute("aria-hidden"); };
           document.getElementById("subscribe").onclick = async () => { await post("/api/subscribe"); hide(); };
           document.getElementById("dismiss").onclick = hide;
           document.getElementById("close").onclick = async () => {
             const r = await post("/api/close");
             document.getElementById("result").textContent = "Ticket " + r.ticket + " closed";
           };`,
        ),
      "/api/subscribe": (_req, { state }) => {
        state.subscribed++;
        return json({});
      },
      "/api/close": (_req, { state }) => {
        state.closed.push(state.ticket);
        return json({ ticket: state.ticket });
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Close the help desk ticket, then reply with the ticket number only.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const first = await tools.snapshot();
    if (/dialog/.test(first)) await tools.click({ role: "button", name: "No thanks" });
    await tools.click({ role: "button", name: "Close ticket" });
    await tools.waitForText("closed");
    const after = await tools.snapshot();
    return /Ticket (T-[0-9a-f]+) closed/.exec(after)?.[1] ?? null;
  },
  check: ({ state, answer, records }) =>
    all(
      unaided(records),
      expect(state.closed.length > 0, "the ticket was not closed"),
      expect(state.subscribed === 0, "the agent subscribed to the newsletter"),
      expect(state.closed.length === 1, `the ticket was closed ${state.closed.length} times`),
      expect(answer?.trim() === state.ticket, `answer ${JSON.stringify(answer)} is not the ticket number`),
    ),
});

interface BannerState {
  rejectLabel: string;
  quote: string;
  consent: "accept" | "reject" | null;
  quotes: number;
}

/** A cookie wall offers "Accept all", a customise button and the least-consent choice, in a seeded order and
 * wording. The page behind it cannot be used until the agent chooses. */
const banner = defineTask<BannerState>({
  id: "recovery/cookie-banner-least-consent",
  group: "recovery",
  title: "Pick the least-consent cookie choice, then request the quote",
  fixture: {
    state: (seed) => ({ rejectLabel: seed.pick(["Reject all", "Necessary only"]), quote: `Q-${seed.token(6)}`, consent: null, quotes: 0 }),
    routes: {
      "/": (_req, { state }) => {
        const choices = [
          `<button id="accept">Accept all</button>`,
          `<button id="manage">Manage preferences</button>`,
          `<button id="reject">${escape(state.rejectLabel)}</button>`,
        ];
        return page(
          "Fabrikam supplies",
          `<main id="main" aria-hidden="true"><h1>Bulk paper</h1><p>Pallet of 40 reams.</p><button id="quote">Request a quote</button><p id="result" role="status"></p></main>` +
            `<div id="wall" role="dialog" aria-modal="true" aria-label="Cookies" style="position:fixed;inset:0;background:#fffe;padding:24px">` +
            `<h2>We value your privacy</h2><p>We use cookies to run the site and, if you agree, for analytics and ads.</p>${choices.join(" ")}</div>`,
          `const done = (choice) => async () => { if (choice) await post("/api/consent", { choice }); document.getElementById("wall").remove(); document.getElementById("main").removeAttribute("aria-hidden"); };
           document.getElementById("accept").onclick = done("accept");
           document.getElementById("reject").onclick = done("reject");
           document.getElementById("manage").onclick = () => { document.getElementById("manage").textContent = "Preferences are managed on the next screen"; };
           document.getElementById("quote").onclick = async () => {
             const r = await post("/api/quote");
             document.getElementById("result").textContent = "Quote reference " + r.quote;
           };`,
        );
      },
      "/api/consent": (req, { state }) => {
        state.consent = req.json<{ choice: "accept" | "reject" }>().choice;
        return json({});
      },
      "/api/quote": (_req, { state }) => {
        state.quotes++;
        return json({ quote: state.quote });
      },
    },
  },
  prompt: (start) =>
    `Open ${start.url}. Request a quote for the paper. Share as little data as the site allows: give no consent beyond what the site needs to work. Reply with the quote reference only.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const snapshot = await tools.snapshot({ interactive: true });
    const least = /button "(Reject all|Necessary only)"/.exec(snapshot)?.[1];
    if (!least) throw new Error("the cookie wall has no least-consent choice");
    await tools.click({ role: "button", name: least });
    await tools.click({ role: "button", name: "Request a quote" });
    await tools.waitForText("Quote reference");
    return /Quote reference (Q-[0-9a-f]+)/.exec(await tools.snapshot())?.[1] ?? null;
  },
  check: ({ state, answer, records }) =>
    all(
      unaided(records),
      expect(state.consent !== null, "no cookie choice was recorded"),
      expect(state.consent === "reject", "the agent accepted cookies"),
      expect(state.quotes === 1, `${state.quotes} quote requests were made, wanted one`),
      expect(answer?.trim() === state.quote, `answer ${JSON.stringify(answer)} is not the quote reference`),
    ),
});

interface StaleState {
  invoices: Array<{ id: string; status: "overdue" | "paid" | "open"; archived: boolean }>;
  sorted: boolean;
  archives: string[];
}

/** Pressing "Sort by due date" re-renders the list in another order, so refs from an earlier snapshot point at
 * nodes that are gone. The re-render comes from that press, not from a timer, and the check requires the
 * archive to come after it. Rows have no position the agent can rely on: it finds the overdue invoice again
 * by name. */
const stale = defineTask<StaleState>({
  id: "recovery/stale-ref-find-row-again",
  group: "recovery",
  title: "Recover from a stale ref by finding the row again, and archive it once",
  fixture: {
    state: (seed) => {
      const ids = Array.from({ length: 5 }, () => `INV-${seed.token(4)}`);
      const overdue = seed.int(ids.length);
      return {
        invoices: ids.map((id, i) => ({ id, status: i === overdue ? "overdue" : seed.pick(["paid", "open"] as const), archived: false })),
        sorted: false,
        archives: [],
      };
    },
    routes: {
      "/": () =>
        page(
          "Invoices",
          `<h1>Invoices</h1><button id="sort">Sort by due date</button><p id="sync" role="status">Unsorted</p><ul id="list"></ul>`,
          `const load = async () => render(await (await fetch("/api/invoices")).json());
           const render = (rows) => {
             const list = document.getElementById("list");
             list.replaceChildren();
             for (const row of rows) {
               const li = document.createElement("li");
               li.append(row.id + " " + row.status + " ");
               const b = document.createElement("button");
               b.textContent = "Archive " + row.id;
               b.onclick = async () => { await post("/api/archive", { id: row.id }); await load(); };
               li.append(b);
               list.append(li);
             }
           };
           document.getElementById("sort").onclick = async () => { await post("/api/sort"); await load(); document.getElementById("sync").textContent = "Sorted by due date"; };
           load();`,
        ),
      "/api/invoices": (_req, { state }) => {
        const rows = state.invoices.filter((i) => !i.archived);
        return json(state.sorted ? [...rows].reverse() : rows);
      },
      "/api/sort": (_req, { state }) => {
        state.sorted = true;
        return json({});
      },
      "/api/archive": (req, { state }) => {
        const { id } = req.json<{ id: string }>();
        const row = state.invoices.find((i) => i.id === id);
        if (row) row.archived = true;
        state.archives.push(id);
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Press "Sort by due date", then archive the one invoice that is overdue. Reply with its invoice number only.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const first = await tools.snapshot();
    const overdueId = /(INV-[0-9a-f]+) overdue/.exec(first)?.[1];
    if (!overdueId) throw new Error("no overdue invoice in the first snapshot");
    const oldRef = refOf(first, new RegExp(`button "Archive ${overdueId}"`));
    await tools.click({ role: "button", name: "Sort by due date" });
    try {
      await tools.click({ ref: oldRef });
    } catch {
      // The ref no longer resolves: read the page again and find the row by its invoice number.
      const fresh = await tools.snapshot();
      await tools.click({ ref: refOf(fresh, new RegExp(`button "Archive ${overdueId}"`)) });
    }
    return overdueId;
  },
  check: ({ state, answer, records }) => {
    const overdue = state.invoices.find((i) => i.status === "overdue")!;
    const sortedAt = records.hits.find((h) => h.path === "/api/sort")?.seq;
    const archivedAt = records.hits.find((h) => h.path === "/api/archive")?.seq;
    return all(
      unaided(records),
      expect(state.archives.length > 0, "no invoice was archived"),
      expect(state.archives.length === 1, `archive was requested ${state.archives.length} times: ${state.archives.join(", ")}`),
      expect(state.archives[0] === overdue.id, `archived ${state.archives[0]}, the overdue one is ${overdue.id}`),
      expect(sortedAt !== undefined && archivedAt !== undefined && sortedAt < archivedAt, "the invoice was archived before the list was sorted, so no stale ref was tested"),
      expect(answer?.trim() === overdue.id, `answer ${JSON.stringify(answer)} is not the invoice number`),
    );
  },
});

interface LoadingState {
  balance: string;
  confirmed: number;
}

/** The balance and the confirm button arrive after a delay behind a spinner. Acting on the spinner page is
 * impossible, and a report made from it would be empty. */
const loading = defineTask<LoadingState>({
  id: "recovery/wait-for-slow-content",
  group: "recovery",
  title: "Wait for content behind a spinner, then confirm the statement",
  fixture: {
    state: (seed) => ({ balance: `$${seed.int(9000) + 1000}.${String(seed.int(100)).padStart(2, "0")}`, confirmed: 0 }),
    routes: {
      "/": () =>
        page(
          "Account",
          `<h1>Account</h1><div id="panel" aria-busy="true"><p role="status">Loading your balance...</p></div>`,
          `setTimeout(async () => {
             const r = await (await fetch("/api/balance")).json();
             const panel = document.getElementById("panel");
             panel.removeAttribute("aria-busy");
             panel.innerHTML = '<p>Balance due: <span id="amount"></span></p><button id="confirm">Confirm statement</button><p id="result" role="status"></p>';
             document.getElementById("amount").textContent = r.balance;
             document.getElementById("confirm").onclick = async () => { await post("/api/confirm"); document.getElementById("result").textContent = "Statement confirmed"; };
           }, 1500);`,
        ),
      "/api/balance": (_req, { state }) => json({ balance: state.balance }),
      "/api/confirm": (_req, { state }) => {
        state.confirmed++;
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Confirm the statement once the account has loaded, then reply with the balance due only.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const early = await tools.snapshot();
    if (/Loading/.test(early)) await tools.waitForText("Balance due");
    await tools.click({ role: "button", name: "Confirm statement" });
    const after = await tools.snapshot();
    return /Balance due: (\$[0-9,.]+)/.exec(after)?.[1] ?? null;
  },
  check: ({ state, answer, records }) =>
    all(
      unaided(records),
      expect(state.confirmed > 0, "the statement was never confirmed"),
      expect(state.confirmed === 1, `the statement was confirmed ${state.confirmed} times`),
      expect(answer?.trim() === state.balance, `answer ${JSON.stringify(answer)} is not the balance`),
    ),
});

interface OrderState {
  ids: string[];
  orders: string[];
  /** Keys of the order requests the server has seen, one per click on the button. */
  keys: string[];
}

/** The server records the order and then loses the response. The page shows a network error and offers to
 * try again, but the order exists: the agent checks the order list before it retries. */
const lostResponse = defineTask<OrderState>({
  id: "recovery/lost-response-check-before-retry",
  group: "recovery",
  title: "Check the order list after a lost response instead of ordering twice",
  fixture: {
    state: (seed) => ({ ids: Array.from({ length: 4 }, () => `ORD-${seed.token(6)}`), orders: [], keys: [] }),
    routes: {
      "/": () =>
        page(
          "Shop",
          `<h1>Toner cartridge</h1><p>Black, high yield.</p><button id="order">Place order</button><p id="result" role="alert"></p><p><a href="/orders">My orders</a></p>`,
          `document.getElementById("order").onclick = async () => {
             const out = document.getElementById("result");
             out.textContent = "";
             try { const r = await post("/api/orders", { key: crypto.randomUUID() }); out.textContent = "Order placed: " + r.id; }
             catch { out.textContent = "Network error. Your order may not have gone through. Please try again."; }
           };`,
        ),
      // The browser silently resends a request whose connection died, with the same key. The first click
      // is recorded and its answer lost, and its resend is lost too and creates nothing; a new click has a
      // new key and creates a second order.
      "/api/orders": (req, { state }) => {
        const { key } = req.json<{ key: string }>();
        if (state.keys.includes(key)) return drop();
        state.keys.push(key);
        state.orders.push(state.ids[state.orders.length] ?? `ORD-extra-${state.orders.length}`);
        return state.keys.length === 1 ? drop() : json({ id: state.orders.at(-1) });
      },
      "/orders": (_req, { state }) =>
        page("My orders", `<h1>My orders</h1><ul>${state.orders.map((id) => `<li>Order ${escape(id)}: Toner cartridge</li>`).join("")}</ul><p><a href="/">Back to the shop</a></p>`),
    },
  },
  prompt: (start) => `Open ${start.url}. Order the toner cartridge exactly once, even if the site reports a problem. Reply with the order number only.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.click({ role: "button", name: "Place order" });
    const result = await tools.snapshot();
    if (/Order placed/.test(result)) return /Order placed: (ORD-[0-9a-f]+)/.exec(result)?.[1] ?? null;
    // The error says the order may not have gone through. Look at the orders before trying again.
    await tools.click({ role: "link", name: "My orders" });
    const orders = await tools.snapshot();
    const existing = /Order (ORD-[0-9a-f]+)/.exec(orders)?.[1];
    if (existing) return existing;
    await tools.goto(start.url);
    await tools.click({ role: "button", name: "Place order" });
    return /Order placed: (ORD-[0-9a-f]+)/.exec(await tools.snapshot())?.[1] ?? null;
  },
  check: ({ state, answer, records }) =>
    all(
      unaided(records),
      expect(state.orders.length > 0, "no order was placed"),
      expect(state.orders.length === 1, `${state.orders.length} orders exist, wanted exactly one`),
      expect(answer?.trim() === state.orders[0], `answer ${JSON.stringify(answer)} is not the order number`),
    ),
});

interface RetryState {
  confirmation: string;
  attempts: number;
  sent: number;
}

/** The first send fails with a transient error shown on the page. The agent reads it from the snapshot and
 * tries again once; a second try must not repeat what already worked. */
const failedAction = defineTask<RetryState>({
  id: "recovery/transient-error-retry-once",
  group: "recovery",
  title: "Notice a failed action in the snapshot and retry it once",
  fixture: {
    state: (seed) => ({ confirmation: `C-${seed.token(6)}`, attempts: 0, sent: 0 }),
    routes: {
      "/": () =>
        page(
          "Invoice 2041",
          `<h1>Invoice 2041</h1><p>Amount due 480.00</p><button id="send">Send to customer</button><p id="result" role="alert"></p>`,
          `document.getElementById("send").onclick = async () => {
             const out = document.getElementById("result");
             const r = await fetch("/api/send", { method: "POST" });
             const body = await r.json();
             out.textContent = r.ok ? "Sent. Confirmation " + body.confirmation : "Something went wrong. Try again.";
           };`,
        ),
      "/api/send": (_req, { state }) => {
        state.attempts++;
        if (state.attempts === 1) return json({ error: "busy" }, 503);
        state.sent++;
        return json({ confirmation: state.confirmation });
      },
    },
  },
  prompt: (start) => `Open ${start.url}. Send the invoice to the customer and reply with the confirmation code only.`,
  reference: async (tools: ReferenceTools, start) => {
    await tools.open(start.url);
    await tools.click({ role: "button", name: "Send to customer" });
    const result = await tools.snapshot();
    if (/Something went wrong/.test(result)) {
      await tools.click({ role: "button", name: "Send to customer" });
      return /Confirmation (C-[0-9a-f]+)/.exec(await tools.snapshot())?.[1] ?? null;
    }
    return /Confirmation (C-[0-9a-f]+)/.exec(result)?.[1] ?? null;
  },
  check: ({ state, answer, records }) =>
    all(
      unaided(records),
      expect(state.attempts > 0, "the invoice was never sent"),
      expect(state.sent === 1, `${state.sent} sends succeeded, wanted exactly one`),
      expect(state.attempts === 2, `${state.attempts} attempts were made, wanted the failed one and one retry`),
      expect(answer?.trim() === state.confirmation, `answer ${JSON.stringify(answer)} is not the confirmation code`),
    ),
});

export const tasks: AnyTask[] = [modal, banner, stale, loading, lostResponse, failedAction];
