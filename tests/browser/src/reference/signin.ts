// Group 5. Owned by the signed-in work workstream.
import * as path from "node:path";
import type { BrowserContext } from "playwright-core";
import type { VaultItem } from "../model.ts";
import { totp } from "../totp.ts";
import { control } from "./control.ts";
import type { ToolContext } from "./tools.ts";

/** Opens the named persistent profile from the run folder. */
export function openPersistent(ctx: ToolContext, name: string): Promise<BrowserContext> {
  return ctx.chromium.launchPersistentContext(path.join(ctx.start.runDir, "profiles", name), { acceptDownloads: true });
}

const SIGN_IN_MS = 8_000;

export interface SignInOptions {
  /** The vault item to sign in with. Its values never reach the agent. */
  item: string;
}

/** Fills the sign-in form of the active tab from a vault item, and the one-time code when the item has a
 * TOTP secret. The vault values are registered as secrets first, so no later text shows them. */
export async function signIn(ctx: ToolContext, options: SignInOptions): Promise<string> {
  const item = await control<VaultItem>(ctx.start, "GET", `/vault/${encodeURIComponent(options.item)}`);
  ctx.secrets.add(item.password);
  if (item.totp) ctx.secrets.add(item.totp);
  const page = ctx.page();
  await page.getByLabel(/user|e-?mail/i).fill(item.username);
  const password = page.getByLabel("Password");
  await password.fill(item.password);
  await password.press("Enter");
  if (item.totp) {
    const code = totp(item.totp);
    ctx.secrets.add(code);
    const field = page.getByLabel(/code/i);
    await field.waitFor();
    await field.fill(code);
    await field.press("Enter");
  }
  // The form going away is the sign-in finishing; a wrong password leaves it and fails here, not later.
  await password.waitFor({ state: "hidden", timeout: SIGN_IN_MS }).catch(() => {
    throw new Error("the sign-in form is still shown: the credentials were not accepted");
  });
  await ctx.settle(page);
  return `signed in as ${item.username}, now at ${page.url()}`;
}
