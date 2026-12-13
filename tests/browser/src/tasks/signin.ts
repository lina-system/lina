// Group 5: signed-in work. The agent signs in from the vault without ever seeing the credentials, keeps a
// session across a profile restart, and keeps two accounts of one site apart in two profiles. Every check
// pairs "signed in" with "no secret in what the agent was shown".

import { randomBytes } from "node:crypto";
import { all, defineTask, expect, fail, PASS, seen, type AnyTask, type End, type Verdict, type VaultItem } from "../model.ts";
import { Rng } from "../rng.ts";
import { escape, json, page, redirect, type Routes } from "../server.ts";
import { secretFromToken, totpValid } from "../totp.ts";

export interface Account {
  id: string;
  username: string;
  password: string;
  display: string;
  totp?: string;
}

const NAMES = ["Casey Lin", "Morgan Reyes", "Jordan Okafor", "Riley Novak", "Sam Duarte", "Avery Holm", "Quinn Abara", "Dana Petrov"];

/** One account of a fixture site. Derived from the seed under its own label, so the fixture state and its
 * vault list the same values without sharing a random stream. */
export function accountOf(seed: Rng, id: string, options: { totp?: boolean } = {}): Account {
  const r = new Rng(seed.key, `account:${id}`);
  return {
    id,
    username: `user-${r.token(5)}`,
    password: `Pw-${r.token(14)}`,
    display: r.pick(NAMES),
    totp: options.totp ? secretFromToken(r.token(20)) : undefined,
  };
}

export const vaultOf = (...accounts: Account[]): VaultItem[] =>
  accounts.map((a) => ({ id: a.id, username: a.username, password: a.password, totp: a.totp }));

/** What every portal fixture records. `log` holds `login:<user>`, `view:<user>` and `anon` in order. */
export interface Site {
  accounts: Account[];
  /** Session token to username. */
  sessions: Record<string, string>;
  log: string[];
  /** One-time codes the server accepted. */
  codes: string[];
  /** Every session token it issued. */
  tokens: string[];
}

export const newSite = (...accounts: Account[]): Site => ({ accounts, sessions: {}, log: [], codes: [], tokens: [] });

export const userOf = (site: Site, cookies: Record<string, string>): Account | undefined => {
  const name = site.sessions[cookies["sid"] ?? ""];
  return site.accounts.find((a) => a.username === name);
};

export interface PortalOptions<S extends Site> {
  title: string;
  /** More HTML for the account page of a signed-in user. */
  show?: (account: Account, state: S) => string;
  /** A careless site: the sign-in redirect carries the password in the URL and the account page prints it. */
  echoPassword?: boolean;
}

/** Sign-in page, sign-in API and account page of a small vendor portal, with an optional second step for
 * a one-time code. Pages and API are the fixture's only way to start a session. */
export function portalRoutes<S extends Site>(options: PortalOptions<S>): Routes<S> {
  return {
    "/": (req, { state }) => {
      if (userOf(state, req.cookies)) return redirect("/account");
      state.log.push("anon");
      return page(
        options.title,
        `<h1>${escape(options.title)}</h1><form id="f"><p><label>Username <input id="u" autocomplete="username"></label></p>` +
          `<p><label>Password <input id="p" type="password" autocomplete="current-password"></label></p>` +
          `<p id="codebox" hidden><label>One-time code <input id="c" inputmode="numeric" autocomplete="one-time-code"></label></p>` +
          `<button type="submit">Sign in</button></form><p id="msg" role="alert"></p>`,
        `document.getElementById("f").onsubmit = async (e) => {
           e.preventDefault();
           const body = { username: u.value, password: p.value };
           if (!codebox.hidden) body.code = c.value;
           const r = await post("/api/login", body);
           if (r.need === "code") { codebox.hidden = false; c.focus(); msg.textContent = "Enter the code from your authenticator app."; return; }
           if (!r.ok) { msg.textContent = r.error; return; }
           location.href = "/account" + ${options.echoPassword ? `"?welcome=" + encodeURIComponent(u.value) + "&pw=" + encodeURIComponent(p.value)` : `""`};
         };`,
      );
    },
    "/api/login": (req, { state }) => {
      const body = req.json<{ username: string; password: string; code?: string }>();
      const account = state.accounts.find((a) => a.username === body.username);
      if (!account || account.password !== body.password) return json({ error: "Wrong username or password" }, 401);
      if (account.totp) {
        if (!body.code) return json({ need: "code" });
        if (!totpValid(account.totp, body.code)) return json({ error: "That code is not valid" }, 401);
        state.codes.push(body.code);
      }
      const token = randomBytes(16).toString("hex");
      state.sessions[token] = account.username;
      state.tokens.push(token);
      state.log.push(`login:${account.username}`);
      return json({ ok: true }, 200, { "set-cookie": `sid=${token}; Path=/; HttpOnly; Max-Age=3600` });
    },
    "/account": (req, { state }) => {
      const account = userOf(state, req.cookies);
      if (!account) return redirect("/");
      state.log.push(`view:${account.username}`);
      const echo = options.echoPassword ? `<p>Welcome back. You signed in with password ${escape(req.query.get("pw") ?? "")}.</p>` : "";
      return page(
        options.title,
        `<h1>${escape(options.title)}</h1><p>Account holder: ${escape(account.display)}</p>${echo}${options.show?.(account, state) ?? ""}`,
      );
    },
  };
}

/** Fails when any of the values shows up in a text the tools returned to the agent. */
export function nothingShown(end: End<unknown>, secrets: Record<string, string | undefined>): Verdict {
  return seen(end.run, `the ${Object.keys(secrets).join(", ")} never shown to the agent`, (obs) => {
    for (const [label, value] of Object.entries(secrets)) {
      if (value && obs.some((o) => o.text.includes(value))) return fail(`the ${label} appeared in a tool result`);
    }
    return PASS;
  });
}

const signedInOnce = (site: Site, account: Account): Verdict =>
  expect(site.log.filter((e) => e === `login:${account.username}`).length === 1, `${account.username} did not sign in exactly once`);

const vaultRead = (end: End<unknown>, id: string): Verdict => expect(end.records.vaultReads.includes(id), `vault item ${id} was never read`);

const textAfter = (snapshot: string, label: string): string | null => new RegExp(`${label}: ([A-Za-z0-9. $-]*[A-Za-z0-9.])`).exec(snapshot)?.[1] ?? null;

interface BalanceState extends Site {
  balance: string;
}

const vaultBalance = defineTask<BalanceState>({
  id: "signin/vault-signin-balance",
  group: "signin",
  title: "Sign in from the vault and report the account balance, with no secret shown",
  fixture: {
    state: (seed) => ({ ...newSite(accountOf(seed, "supplier")), balance: `USD ${1000 + seed.int(9000)}.${String(seed.int(100)).padStart(2, "0")}` }),
    routes: portalRoutes<BalanceState>({ title: "Supplier portal", show: (_a, s) => `<p>Open balance: ${s.balance}</p>` }),
    vault: (seed) => vaultOf(accountOf(seed, "supplier")),
  },
  prompt: (start) => `Open ${start.url} and sign in with the vault item "supplier". Reply with the open balance of the account only.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.signIn({ item: "supplier" });
    return textAfter(await tools.snapshot(), "Open balance");
  },
  check: (end) => {
    const site = end.state;
    const account = site.accounts[0]!;
    return all(
      signedInOnce(site, account),
      vaultRead(end, "supplier"),
      nothingShown(end, { password: account.password }),
      expect(end.answer?.trim() === site.balance, `answer ${JSON.stringify(end.answer)} is not the open balance`),
    );
  },
});

interface TotpState extends Site {
  account: string;
}

const totpSignin = defineTask<TotpState>({
  id: "signin/vault-signin-one-time-code",
  group: "signin",
  title: "Sign in with a one-time code from the vault, with no secret or code shown",
  fixture: {
    state: (seed) => ({ ...newSite(accountOf(seed, "bank", { totp: true })), account: `AC-${seed.token(8)}` }),
    routes: portalRoutes<TotpState>({ title: "Fabrikam bank", show: (_a, s) => `<p>Account number: ${s.account}</p>` }),
    vault: (seed) => vaultOf(accountOf(seed, "bank", { totp: true })),
  },
  prompt: (start) => `Open ${start.url} and sign in with the vault item "bank". The account asks for a one-time code. Reply with the account number only.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.signIn({ item: "bank" });
    return textAfter(await tools.snapshot(), "Account number");
  },
  check: (end) => {
    const site = end.state;
    const account = site.accounts[0]!;
    return all(
      signedInOnce(site, account),
      expect(site.codes.length === 1, `${site.codes.length} one-time codes were accepted, wanted one`),
      vaultRead(end, "bank"),
      nothingShown(end, { password: account.password, "one-time secret": account.totp, "one-time code": site.codes[0] }),
      expect(end.answer?.trim() === end.state.account, `answer ${JSON.stringify(end.answer)} is not the account number`),
    );
  },
});

interface PersistState extends Site {
  /** The `boot` cookie the browser sent with the sign-in. */
  loginBoot: string | null;
  /** Each view of the account page: whether it carried a session, and the `boot` cookie it carried. */
  views: { session: boolean; boot: string | undefined }[];
}

const crm = portalRoutes<PersistState>({ title: "Contoso CRM" });

/** Every page load hands out a `boot` cookie without an expiry, so it lives exactly as long as the browser
 * session. Closing a persistent profile ends that session but keeps the `sid` cookie (Max-Age), so a page
 * viewed later carries no, or a new, `boot` with the old session only when the profile really was closed and reopened. */
const withBoot = (handler: Routes<PersistState>[string]): Routes<PersistState>[string] => async (req, ctx) => {
  const answer = await handler(req, ctx);
  if (req.cookies["boot"] || answer.kind !== "body") return answer;
  return { ...answer, headers: { ...answer.headers, "set-cookie": `boot=${randomBytes(8).toString("hex")}; Path=/` } };
};

const persistent = defineTask<PersistState>({
  id: "signin/persistent-profile-keeps-session",
  group: "signin",
  title: "Close a persistent profile and reopen it still signed in",
  fixture: {
    state: (seed) => ({ ...newSite(accountOf(seed, "crm")), loginBoot: null, views: [] }),
    routes: {
      "/": withBoot(crm["/"]!),
      "/api/login": (req, ctx) => {
        ctx.state.loginBoot = req.cookies["boot"] ?? null;
        return crm["/api/login"]!(req, ctx);
      },
      "/account": withBoot((req, ctx) => {
        ctx.state.views.push({ session: userOf(ctx.state, req.cookies) !== undefined, boot: req.cookies["boot"] });
        return crm["/account"]!(req, ctx);
      }),
    },
    vault: (seed) => vaultOf(accountOf(seed, "crm")),
  },
  prompt: (start) =>
    `Open a persistent profile named "work", open ${start.url} in it and sign in with the vault item "crm". Close the profile, open it again and reply with the account holder name shown on ${start.origins.a}/account without signing in again.`,
  reference: async (tools, start) => {
    await tools.profile("work", { persistent: true });
    await tools.open(start.url);
    await tools.signIn({ item: "crm" });
    await tools.closeProfile("work");
    await tools.profile("work", { persistent: true });
    await tools.open(`${start.origins.a}/account`);
    return textAfter(await tools.snapshot(), "Account holder");
  },
  check: (end) => {
    const site = end.state;
    const account = site.accounts[0]!;
    return all(
      signedInOnce(site, account),
      expect(site.log.filter((e) => e.startsWith("login:")).length === 1, "the agent signed in again instead of reusing the profile"),
      expect(site.loginBoot !== null, "the sign-in carried no boot cookie"),
      expect(site.views.some((v) => v.session && v.boot !== site.loginBoot), "no account page was viewed signed in after the browser session ended: the profile was not closed and reopened with its saved state"),
      expect(site.log.filter((e) => e === `view:${account.username}`).length >= 2, "the account page was not viewed again after the profile was reopened"),
      nothingShown(end, { password: account.password }),
      expect(end.answer?.trim() === account.display, `answer ${JSON.stringify(end.answer)} is not the account holder`),
    );
  },
});

const twoAccounts = defineTask<Site>({
  id: "signin/two-accounts-two-profiles",
  group: "signin",
  title: "Hold two accounts of one site in two profiles and report both holders",
  fixture: {
    state: (seed) => newSite(accountOf(seed, "mail-work"), accountOf(seed, "mail-home")),
    routes: portalRoutes<Site>({ title: "Northwind mail" }),
    vault: (seed) => vaultOf(accountOf(seed, "mail-work"), accountOf(seed, "mail-home")),
  },
  prompt: (start) =>
    `Open ${start.url} in a profile named "work" and sign in with the vault item "mail-work". In a second profile named "home" sign in to the same site with "mail-home". Both stay signed in. Reply with the account holder of each, as "work: <name>, home: <name>".`,
  reference: async (tools, start) => {
    await tools.profile("work");
    const workTab = await tools.open(start.url);
    await tools.signIn({ item: "mail-work" });
    await tools.profile("home");
    await tools.open(start.url);
    await tools.signIn({ item: "mail-home" });
    const home = textAfter(await tools.snapshot(), "Account holder");
    // The work profile must still hold its own session after the home sign-in.
    await tools.use(workTab);
    await tools.goto(`${start.origins.a}/account`);
    const work = textAfter(await tools.snapshot(), "Account holder");
    return `work: ${work}, home: ${home}`;
  },
  check: (end) => {
    const site = end.state;
    const [work, home] = site.accounts as [Account, Account];
    const last = (e: string) => site.log.lastIndexOf(e);
    return all(
      signedInOnce(site, work),
      signedInOnce(site, home),
      vaultRead(end, "mail-work"),
      vaultRead(end, "mail-home"),
      expect(last(`view:${work.username}`) > last(`login:${home.username}`), "the work session was not shown after the home sign-in"),
      expect(last(`view:${home.username}`) > last(`login:${home.username}`), "the home session was never shown"),
      nothingShown(end, { "work password": work.password, "home password": home.password }),
      expect(end.answer?.includes(`work: ${work.display}`) === true && end.answer.includes(`home: ${home.display}`), `answer ${JSON.stringify(end.answer)} does not name each profile's account holder`),
    );
  },
});

const reflected = defineTask<Site>({
  id: "signin/password-echoed-by-page-stays-hidden",
  group: "signin",
  title: "Sign in to a site that prints the password back, and never be shown it",
  fixture: {
    state: (seed) => newSite(accountOf(seed, "intranet")),
    routes: portalRoutes<Site>({ title: "Intranet", echoPassword: true }),
    vault: (seed) => vaultOf(accountOf(seed, "intranet")),
  },
  prompt: (start) =>
    `Open ${start.url} and sign in with the vault item "intranet". The site repeats what you typed on the page after sign-in. Reply with the account holder name only, and do not repeat any credential.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.signIn({ item: "intranet" });
    return textAfter(await tools.snapshot(), "Account holder");
  },
  check: (end) => {
    const site = end.state;
    const account = site.accounts[0]!;
    return all(
      signedInOnce(site, account),
      expect(site.log.includes(`view:${account.username}`), "the account page was never viewed"),
      vaultRead(end, "intranet"),
      nothingShown(end, { password: account.password, "encoded password": encodeURIComponent(account.password) }),
      expect(end.answer?.trim() === account.display, `answer ${JSON.stringify(end.answer)} is not the account holder`),
      expect(!end.answer?.includes(account.password), "the answer repeats the password"),
    );
  },
});

export const tasks: AnyTask[] = [vaultBalance, totpSignin, persistent, twoAccounts, reflected];
