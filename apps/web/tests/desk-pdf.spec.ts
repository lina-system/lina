import { expect, test } from "@playwright/test";
import { gotoSynthetic, LIST_ROUTES, serveCore, withToken } from "./helpers";

test.use({ serviceWorkers: "block" });

test("PDF preview keeps a single file title and frames the page on a large display", async ({ page }) => {
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  const file = page.getByTestId("screen-file"), canvas = file.locator("canvas");
  await expect(canvas).toBeVisible();
  await expect(page.getByRole("heading", { name: "quote.pdf" })).toHaveCount(1);
  if (page.viewportSize()!.width >= 1024) {
    const preview = await file.locator(".desk-preview").boundingBox();
    expect((await canvas.boundingBox())!.width).toBeLessThan(preview!.width - 32);
    await expect(page.locator(".desk-files [aria-current=page]")).toHaveText("quote.pdf");
    await file.getByRole("button", { name: "닫기", exact: true }).click();
    const row = page.locator(".desk-file-row", { hasText: "quote.pdf" });
    const pin = await row.locator(".desk-pin").boundingBox();
    const kind = await row.locator(".desk-entry > :last-child").boundingBox();
    const name = await row.locator(".desk-name").boundingBox();
    expect(kind!.x).toBeGreaterThan(name!.x + name!.width);
    expect(pin!.x).toBeGreaterThanOrEqual(kind!.x + kind!.width);
  }
});

for (const [code, message] of [["address_expired", "파일 주소 만료"], ["address_refused", "파일 접근 거절"], ["unknown", "읽기 실패"]] as const) {
  test(`temporary PDF address returns ${code}`, async ({ page }) => {
    let reads = 0;
    const downloads: string[] = [];
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["desk"]],
      async onApi(route, url, source) {
        if (url.pathname === "/api/lina/desk/file") {
          await route.fulfill({ contentType: "application/vnd.lina.large-file+json", body: JSON.stringify({ size: 9000000, url: `/api/pdf/${++reads}` }) });
        } else if (url.pathname.startsWith("/api/pdf/")) {
          downloads.push(url.pathname);
          expect(route.request().headers()["x-lina-token"]).toBeUndefined();
          if (url.pathname === "/api/pdf/1") await route.fulfill({ status: 403, json: { error: { code } } });
          else {
            const file = await source.deskFile("inbox", "quote.pdf");
            if (!file.ok || file.kind !== "bytes") throw new Error("Missing PDF fixture");
            await route.fulfill({ contentType: "application/pdf", body: Buffer.from(await file.blob.arrayBuffer()) });
          }
        } else return false;
        return true;
      },
    });
    await withToken(page, "token-a", "/app/#/desk/inbox/quote.pdf");
    const file = page.getByTestId("screen-file"), retry = file.getByRole("button", { name: "다시 시도" });
    await expect.poll(() => downloads).toEqual(["/api/pdf/1"]);
    await expect(file.getByText(message)).toBeVisible();
    expect(reads).toBe(1);
    if (code !== "address_expired") {
      await expect(retry).toHaveCount(0);
      return;
    }
    await retry.click();
    await expect(file.locator("canvas")).toBeVisible();
    expect(reads).toBe(2);
    expect(downloads).toEqual(["/api/pdf/1", "/api/pdf/2"]);
  });
}
