import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import { coreEnv, coreShot, runSql, sendChat, withToken } from "./helpers";

const { token, store } = coreEnv();
test.use({ serviceWorkers: "block" });

test("a report keeps its own picture when the file goes away and a new version appears", async ({ page }, info) => {
  test.skip(!token || !store, "needs an isolated core running report.mock.json and its test store");
  test.setTimeout(90_000);
  const folder = mkdtempSync(join(tmpdir(), "report-"));
  const chart = async (width: number) => page.evaluate((size) => {
    const canvas = document.createElement("canvas");
    canvas.width = size;
    canvas.height = 160;
    const ctx = canvas.getContext("2d")!;
    ctx.fillStyle = "#ecf4f5";
    ctx.fillRect(0, 0, size, 160);
    ctx.fillStyle = "#18706b";
    for (let i = 1; i <= 5; i++) ctx.fillRect(i * size / 6 - 15, 140 - i * 22, 30, i * 22);
    return canvas.toDataURL().split(",")[1];
  }, width);
  try {
    writeFileSync(join(folder, "chart.png"), Buffer.from(await chart(360), "base64"));
    runSql(store!, `UPDATE world.agents SET workdir = '${folder.replaceAll("'", "''")}' WHERE agent_id = 'mock'`);
    await withToken(page, token, "/app/#/talk/mock");
    const talk = page.getByTestId("agent-talk");
    await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
    const cards = talk.getByTestId("report-card"), before = await cards.count();
    await sendChat(talk, `Show the trend (${info.project.name}).`);
    await expect(cards).toHaveCount(before + 1, { timeout: 45_000 });
    const id = await cards.last().getAttribute("data-report");
    if (!id || !/^rep_[0-9a-f]{12}$/.test(id)) throw new Error("Missing report id");
    rmSync(join(folder, "chart.png"));
    await cards.last().click();
    const image = page.getByTestId("report").getByRole("img", { name: "Sales" });
    await expect(image).toHaveJSProperty("naturalWidth", 360);
    await coreShot(page, info, `report-${info.project.name}.png`);
    await image.click();
    await expect(page.getByTestId("report-lightbox")).toBeVisible();
    const next = await chart(480);
    runSql(store!, `BEGIN;
      INSERT INTO goals.report_versions (report_id, version, agent_id, title, summary, body)
        SELECT report_id, 2, agent_id, title, 'Updated figures', body FROM goals.report_versions WHERE report_id = '${id}' AND version = 1;
      INSERT INTO goals.report_images (report_id, version, position, agent_id, media, bytes)
        VALUES ('${id}', 2, 0, 'mock', 'image/png', decode('${next}', 'base64'));
      UPDATE goals.reports SET version = 2 WHERE report_id = '${id}';
      COMMIT;`);
    await page.goto(`/app/#/reports/${id}`);
    await page.reload();
    await expect(image).toHaveJSProperty("naturalWidth", 480);
    await page.getByTestId("report-history").click();
    await page.getByTestId("report-versions").getByRole("button").last().click();
    await expect(image).toHaveJSProperty("naturalWidth", 360);
    await coreShot(page, info, `report-older-${info.project.name}.png`);
  } finally {
    runSql(store!, "UPDATE world.agents SET workdir = NULL WHERE agent_id = 'mock'");
    rmSync(folder, { recursive: true, force: true });
  }
});
