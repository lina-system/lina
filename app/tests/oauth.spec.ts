import { execFile } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { promisify } from "node:util";
import { test, expect, type Page } from "@playwright/test";
import { withToken } from "./helpers";

test.use({ serviceWorkers: "block", storageState: { cookies: [], origins: [] } });

type Fixture = { origin: string; owner: string; token: string };

async function signIn(page: Page, { origin, owner, token }: Fixture) {
  expect(new URL(origin).hostname).toBe("127.0.0.1");
  const context = page.context();
  context.setDefaultTimeout(15_000);
  const callback = "http://127.0.0.1:43123/callback";
  await context.route("**/*", async route => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.origin === origin) {
      return route.continue({ headers: { ...request.headers(), "x-forwarded-for": owner } });
    }
    if (url.origin === "https://example.org" && url.pathname === "/login") {
      expect(url.searchParams.get("redirect_uri")).toBe(callback);
      expect(url.searchParams.get("state")).toBeTruthy();
      return route.fulfill({ contentType: "text/html", body: `<button>Allow</button><script>
        document.querySelector("button").onclick = () => {
          const params = new URLSearchParams(location.search);
          const target = new URL(params.get("redirect_uri"));
          target.searchParams.set("state", params.get("state"));
          target.searchParams.set("code", "browser-sample");
          location.href = target.href;
        };
      </script>` });
    }
    if (url.origin + url.pathname === callback) return route.fulfill({ body: "Copy this address" });
    return route.abort();
  });
  await withToken(page, token, origin + "/app/#/settings/oauth");
  const form = page.locator(".oauth-form");
  await form.getByLabel("서버 이름").fill("mail");
  await form.getByRole("button", { name: "로그인", exact: true }).click();
  const opened = context.waitForEvent("page");
  await form.getByRole("link", { name: "브라우저에서 로그인" }).click();
  const provider = await opened;
  await provider.getByRole("button", { name: "Allow" }).click();
  await provider.waitForURL(callback + "?*");
  const address = provider.url();
  await provider.close();
  await form.getByLabel("콜백 URL").fill(address);
  const completed = page.waitForResponse(r => r.url().endsWith("/complete"));
  await form.getByRole("button", { name: "로그인 완료" }).click();
  const response = await completed;
  expect(response.status()).toBe(200);
  expect(response.request().postDataJSON()).toEqual({ query: new URL(address).search.slice(1) });
  await form.getByText("로그인됨", { exact: true }).waitFor();
  await expect(form.getByLabel("콜백 URL")).toHaveCount(0);
  await form.getByRole("button", { name: "로그아웃" }).waitFor();
}

test("the owner finishes MCP sign-in in the built app on a real core", async ({ page }) => {
  // The first project builds the core. Other projects can wait on Cargo's build lock.
  test.setTimeout(15 * 60_000);
  let completed = false;
  let browserError: unknown;
  const server = createServer(async (request, response) => {
    try {
      let body = "";
      for await (const chunk of request) body += chunk;
      await signIn(page, JSON.parse(body));
      completed = true;
      response.writeHead(204).end();
    } catch (error) {
      browserError = error;
      response.writeHead(500).end();
    }
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("missing test port");
    await promisify(execFile)("cargo", ["test", "--locked", "-q", "-p", "lina-core", "--test", "goals_suite", "--", "mcp_oauth::owner_completes_a_remote_sign_in_once", "--exact"], {
      env: { ...process.env, LINA_TEST_OAUTH_PORT: String(address.port) },
      timeout: 14 * 60_000,
    });
    expect(completed).toBe(true);
  } catch (error) {
    // The core test reports its panic on standard output, which execFile leaves out of the message.
    const output = (error as { stdout?: string }).stdout;
    if (!browserError && output) throw new Error(`${(error as Error).message}\n${output.slice(-4000)}`);
    throw browserError ?? error;
  } finally {
    server.close();
    server.closeAllConnections();
  }
});
