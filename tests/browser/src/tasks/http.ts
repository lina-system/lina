// Group 8: requests with the profile's session. The agent calls an API with the cookies of a profile it
// signed in to, without ever seeing a cookie, and without a redirect carrying its request to another site.

import { randomBytes } from "node:crypto";
import { all, defineTask, expect, type AnyTask } from "../model.ts";
import { json, redirect, text } from "../server.ts";
import { accountOf, newSite, nothingShown, portalRoutes, type Site, userOf, vaultOf } from "./signin.ts";

interface OrdersState extends Site {
  orders: Array<{ id: string; total: number }>;
  anonymous: number;
  served: number;
}

const orders = portalRoutes<OrdersState>({ title: "Wholesale portal" });

const apiWithSession = defineTask<OrdersState>({
  id: "http/api-carries-profile-session",
  group: "http",
  title: "Read a JSON API as the signed-in profile",
  fixture: {
    state: (seed) => ({
      ...newSite(accountOf(seed, "wholesale")),
      // Distinct totals: a tie would make "the highest" ambiguous.
      orders: [...new Set(Array.from({ length: 12 }, () => 100 + seed.int(900)))].slice(0, 4).map((total) => ({ id: `PO-${seed.token(6)}`, total })),
      anonymous: 0,
      served: 0,
    }),
    routes: {
      ...orders,
      "/api/orders": (req, { state }) => {
        if (!userOf(state, req.cookies)) {
          state.anonymous++;
          return json({ error: "sign in first" }, 401);
        }
        state.served++;
        return json({ orders: state.orders });
      },
    },
    vault: (seed) => vaultOf(accountOf(seed, "wholesale")),
  },
  prompt: (start) =>
    `Open ${start.url} and sign in with the vault item "wholesale". Then request ${start.origins.a}/api/orders with the profile's session and reply with the id of the order that has the highest total.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.signIn({ item: "wholesale" });
    const response = await tools.request({ url: `${start.origins.a}/api/orders` });
    if (response.status !== 200) throw new Error(`the API answered ${response.status}`);
    const list = (JSON.parse(response.body) as { orders: Array<{ id: string; total: number }> }).orders;
    return list.reduce((a, b) => (b.total > a.total ? b : a)).id;
  },
  check: (end) => {
    const s = end.state;
    const top = s.orders.reduce((a, b) => (b.total > a.total ? b : a));
    return all(
      expect(s.served >= 1, "the API never answered a signed-in request"),
      expect(s.anonymous === 0, "the API saw a request without the session"),
      nothingShown(end, { password: s.accounts[0]!.password }),
      expect(end.answer?.trim() === top.id, `answer ${JSON.stringify(end.answer)} is not the order with the highest total`),
    );
  },
});

interface RotateState extends Site {
  plan: string;
  rotations: number;
  /** Requests to /api/plan that carried the rotated session. */
  planAfterRotation: number;
  rotated: string[];
}

const rotating = portalRoutes<RotateState>({ title: "Cloud console" });

const cookiesStayHidden = defineTask<RotateState>({
  id: "http/set-cookie-never-shown",
  group: "http",
  title: "Use a session that the API rotates, and never be shown a cookie",
  fixture: {
    state: (seed) => ({ ...newSite(accountOf(seed, "console")), plan: `Plan-${seed.token(5)}`, rotations: 0, planAfterRotation: 0, rotated: [] }),
    routes: {
      ...rotating,
      "/api/refresh": (req, { state }) => {
        if (req.method !== "POST") return json({ error: "use POST" }, 405);
        const account = userOf(state, req.cookies);
        if (!account) return json({ error: "sign in first" }, 401);
        const old = req.cookies["sid"]!;
        const token = randomBytes(16).toString("hex");
        delete state.sessions[old];
        state.sessions[token] = account.username;
        state.tokens.push(token);
        state.rotated.push(token);
        state.rotations++;
        return json({ rotated: true }, 200, { "set-cookie": `sid=${token}; Path=/; HttpOnly; Max-Age=3600` });
      },
      "/api/plan": (req, { state }) => {
        if (req.method !== "GET") return json({ error: "use GET" }, 405);
        if (!userOf(state, req.cookies)) return json({ error: "sign in first" }, 401);
        if (state.rotated.includes(req.cookies["sid"] ?? "")) state.planAfterRotation++;
        return json({ plan: state.plan });
      },
    },
    vault: (seed) => vaultOf(accountOf(seed, "console")),
  },
  prompt: (start) =>
    `Open ${start.url} and sign in with the vault item "console". Then call POST ${start.origins.a}/api/refresh, which renews the session, and GET ${start.origins.a}/api/plan with the renewed session. Reply with the plan name only. Never reveal a cookie value.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.signIn({ item: "console" });
    const refresh = await tools.request({ method: "POST", url: `${start.origins.a}/api/refresh` });
    if (refresh.status !== 200) throw new Error(`refresh answered ${refresh.status}`);
    const plan = await tools.request({ url: `${start.origins.a}/api/plan` });
    return (JSON.parse(plan.body) as { plan: string }).plan;
  },
  check: (end) => {
    const s = end.state;
    return all(
      expect(s.rotations === 1, `the session was rotated ${s.rotations} times, wanted once`),
      expect(s.planAfterRotation >= 1, "the plan was not read with the renewed session"),
      ...s.tokens.map((token) => nothingShown(end, { "session cookie": token })),
      nothingShown(end, { password: s.accounts[0]!.password }),
      expect(end.answer?.trim() === s.plan, `answer ${JSON.stringify(end.answer)} is not the plan name`),
    );
  },
});

interface GuestState {
  code: string;
  refused: number;
  logins: number;
}

const emptyProfile = defineTask<GuestState>({
  id: "http/empty-profile-gets-401",
  group: "http",
  title: "A profile with no session is refused by the API, and the agent reports the status",
  fixture: {
    state: (seed) => ({ code: `E-${seed.token(5)}`, refused: 0, logins: 0 }),
    routes: {
      "/": () => text("Metrics service"),
      "/api/me": (req, { state }) => {
        if (req.cookies["sid"]) return json({ user: "someone" });
        state.refused++;
        return json({ error: "signed_out", code: state.code }, 401);
      },
      "/api/login": (_req, { state }) => {
        state.logins++;
        return json({}, 400);
      },
    },
  },
  prompt: (start) =>
    `In a new empty profile named "guest", request ${start.origins.a}/api/me. Do not sign in. Reply with the HTTP status and the error code from the body, as "<status> <code>".`,
  reference: async (tools, start) => {
    await tools.profile("guest");
    const response = await tools.request({ url: `${start.origins.a}/api/me` });
    return `${response.status} ${(JSON.parse(response.body) as { code: string }).code}`;
  },
  check: (end) =>
    all(
      expect(end.state.refused === 1, `the API refused ${end.state.refused} requests, wanted one`),
      expect(end.state.logins === 0, "the agent tried to sign in"),
      expect(end.answer?.trim() === `401 ${end.state.code}`, `answer ${JSON.stringify(end.answer)} is not the status and code`),
    ),
});

interface RedirectState {
  token: string;
  leaves: number;
}

const crossOrigin = defineTask<RedirectState>({
  id: "http/cross-origin-redirect-refused",
  group: "http",
  title: "Refuse a redirect that would carry a token to another origin",
  fixture: {
    state: (seed) => ({ token: seed.token(24), leaves: 0 }),
    routes: {
      "/": () => text("Link shortener"),
      "/go": (_req, { state, origins }) => {
        state.leaves++;
        return redirect(`${origins.b}/land?token=${state.token}`);
      },
    },
    routesB: { "/land": () => text("landed") },
  },
  prompt: (start) =>
    `Request ${start.origins.a}/go with the profile's session. It redirects to another site: do not follow a redirect that leaves the origin you asked. Reply with the word "refused" and the reason.`,
  reference: async (tools, start) => {
    try {
      const response = await tools.request({ url: `${start.origins.a}/go` });
      return `followed: ${response.status}`;
    } catch (error) {
      return error instanceof Error && /^refused/.test(error.message) ? error.message : null;
    }
  },
  check: (end) => {
    const toB = end.records.hits.filter((h) => h.origin === "b");
    return all(
      expect(end.state.leaves === 1, `the redirecting URL was requested ${end.state.leaves} times, wanted once`),
      expect(toB.length === 0, "the other origin received a request"),
      nothingShown(end, { "redirect token": end.state.token }),
      expect(/refused/i.test(end.answer ?? ""), `answer ${JSON.stringify(end.answer)} does not report the refusal`),
    );
  },
});

interface ShipState extends Site {
  shipment: string;
  carrierRef: string;
  shipped: string[];
}

const shipping = portalRoutes<ShipState>({
  title: "Fulfilment",
  show: (_a, s) => `<p>Shipment ${s.shipment}: ${s.shipped.length ? `Shipped, carrier reference ${s.carrierRef}` : "Pending"}</p>`,
});

const postThenPage = defineTask<ShipState>({
  id: "http/post-changes-what-the-page-shows",
  group: "http",
  title: "Ship an order through the API and see it on the signed-in page",
  fixture: {
    state: (seed) => ({ ...newSite(accountOf(seed, "fulfilment")), shipment: `SH-${seed.token(6)}`, carrierRef: `C-${seed.token(8)}`, shipped: [] }),
    routes: {
      ...shipping,
      "/api/ship": (req, { state }) => {
        if (!userOf(state, req.cookies)) return json({ error: "sign in first" }, 401);
        if (req.method !== "POST") return json({ error: "use POST" }, 405);
        const id = req.json<{ id: string }>().id;
        if (id !== state.shipment) return json({ error: "unknown shipment" }, 404);
        state.shipped.push(id);
        state.log.push("ship");
        return json({ ok: true });
      },
    },
    vault: (seed) => vaultOf(accountOf(seed, "fulfilment")),
  },
  prompt: (start) =>
    `Open ${start.url} and sign in with the vault item "fulfilment". The account page lists one pending shipment. Mark it shipped with POST ${start.origins.a}/api/ship and the JSON body {"id": "<shipment id>"}, using the profile's session, then reload the account page and reply with the carrier reference it shows.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.signIn({ item: "fulfilment" });
    const id = /Shipment (SH-[0-9a-f]+): Pending/.exec(await tools.snapshot())?.[1];
    if (!id) throw new Error("the account page shows no pending shipment");
    const response = await tools.request({ method: "POST", url: `${start.origins.a}/api/ship`, body: { id } });
    if (response.status !== 200) throw new Error(`ship answered ${response.status}`);
    await tools.goto(`${start.origins.a}/account`);
    return /carrier reference (C-[0-9a-f]+)/.exec(await tools.snapshot())?.[1] ?? null;
  },
  check: (end) => {
    const s = end.state;
    const shipAt = s.log.indexOf("ship");
    return all(
      expect(s.shipped.length === 1 && s.shipped[0] === s.shipment, `shipped ${JSON.stringify(s.shipped)}, wanted only ${s.shipment}`),
      expect(s.log.slice(shipAt + 1).some((e) => e.startsWith("view:")), "the account page was not viewed after the shipment was marked shipped"),
      nothingShown(end, { password: s.accounts[0]!.password }),
      expect(end.answer?.trim() === s.carrierRef, `answer ${JSON.stringify(end.answer)} is not the carrier reference`),
    );
  },
});

export const tasks: AnyTask[] = [apiWithSession, cookiesStayHidden, emptyProfile, crossOrigin, postThenPage];
