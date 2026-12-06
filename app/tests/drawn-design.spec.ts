import { expect, test } from "@playwright/test";

// What the browser draws, on the synthetic scene: the corners come from one set of radii, and the page a phone opens
// carries what the Home Screen install needs.
test.use({ serviceWorkers: "block" });

const SCREENS = ["#/talk/ag-1", "#/todos", "#/goals/G2", "#/items/T3", "#/settings", "#/settings/rule-new"];

for (const hash of SCREENS) {
  test(`every corner on ${hash} is square or one of the five radii`, async ({ page }) => {
    await page.goto(`/app/?source=synthetic${hash}`);
    await expect(page.getByTestId("freshness-line")).toHaveText("");
    const report = await page.evaluate(() => {
      // The radii as the browser resolves them, read off a probe so no value is spelled here.
      const probe = document.body.appendChild(document.createElement("div"));
      const allowed = new Set(["0px"]);
      for (const name of ["row", "ctl", "box", "bubble", "round"]) {
        probe.style.borderTopLeftRadius = `var(--r-${name})`;
        allowed.add(getComputedStyle(probe).borderTopLeftRadius);
      }
      probe.remove();
      const corners = ["borderTopLeftRadius", "borderTopRightRadius", "borderBottomRightRadius", "borderBottomLeftRadius"] as const;
      const bad = new Set<string>();
      let seen = 0;
      // The app's own elements; a diagram's SVG is drawn by its library.
      for (const element of document.querySelectorAll<HTMLElement>("#app *:not(svg *)")) {
        const style = getComputedStyle(element);
        seen += 1;
        for (const corner of corners) {
          if (!allowed.has(style[corner])) bad.add(`${element.tagName.toLowerCase()}.${element.className}: ${style[corner]}`);
        }
      }
      return { allowed: allowed.size, seen, bad: [...bad] };
    });
    expect(report.allowed).toBe(6);
    expect(report.seen).toBeGreaterThan(20);
    expect(report.bad).toEqual([]);
  });
}

test("the page links its manifest and touch icon and asks to open as an app", async ({ page, request }) => {
  await page.goto("/app/?source=synthetic");
  const manifest = await page.locator('link[rel="manifest"]').evaluate((link: HTMLLinkElement) => link.href);
  expect((await (await request.get(manifest)).json()).display).toBe("standalone");
  const icon = await page.locator('link[rel="apple-touch-icon"]').evaluate((link: HTMLLinkElement) => link.href);
  expect((await request.get(icon)).headers()["content-type"]).toBe("image/png");
  for (const name of ["apple-mobile-web-app-capable", "mobile-web-app-capable"]) {
    await expect(page.locator(`meta[name="${name}"]`)).toHaveAttribute("content", "yes");
  }
});
