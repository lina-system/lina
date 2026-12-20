import { cleanup, waitFor } from "@testing-library/preact";
import { afterEach, describe, expect, test } from "vitest";
import type { GoalItem } from "../../client/src/api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";
import { SEP } from "../../client/src/words";

afterEach(cleanup);

const spend = (results: { label: string; url: string }[]): NonNullable<GoalItem["goal"]["spend"]> => ({ budget: "20.00", used: "7.25", left: "10.50", reserved: "2.25", results });

async function cardOfGoal(id: string, withSpend: GoalItem["goal"]["spend"]) {
  const source = new SyntheticSource({ cards: true, now: Math.floor(Date.now() / 1000) });
  const row = source.scene.rows.find((each) => each.id === id);
  if (row?.kind !== "goal") throw new Error(`${id} is not a goal in the scene`);
  Object.assign(row.goal, { spend: withSpend });
  const view = await openApp("#/talk/ag-1", { wide: false, source });
  return waitFor(() => {
    const card = view.container.querySelector<HTMLElement>(`[data-testid=item-card][data-item=${id}]`);
    if (!card) throw new Error(`Missing goal card ${id}`);
    return card;
  });
}

describe("a goal card's spend line", () => {
  test("reads budget, used and left, then links each result that is a safe https address", async () => {
    const privateLink = new URL("https://example.org/quote");
    privateLink.username = "fixture";
    const passwordOnly = new URL("https://example.org/quote");
    passwordOnly.password = "fixture";
    const card = await cardOfGoal("G7", spend([
      { label: "견적서", url: "https://example.com/quote" },
      { label: "스크립트", url: "javascript:alert(1)" },
      { label: "평문", url: "http://example.com/plain" },
      { label: "계정 포함", url: privateLink.href },
      { label: "암호 포함", url: passwordOnly.href },
      { label: "보고서", url: "https://example.com/report" },
    ]));
    const line = card.querySelector<HTMLElement>("[data-testid=item-card-spend]")!;
    expect(line.textContent).toBe(["예산 20.00", "사용 7.25", "남음 10.50", "견적서", "보고서"].join(SEP));
    const links = [...line.querySelectorAll("a")];
    expect(links.map((link) => [link.textContent, link.getAttribute("href")])).toEqual([["견적서", "https://example.com/quote"], ["보고서", "https://example.com/report"]]);
    for (const link of links) expect(link.getAttribute("rel")).toBe("noopener noreferrer");
    expect(card.textContent).not.toContain("2.25");
  });

  test("a done goal keeps its spend line beside its result file", async () => {
    const card = await cardOfGoal("G9", spend([{ label: "견적서", url: "https://example.com/quote" }]));
    expect(card.querySelector("[data-testid=item-card-spend] a")?.textContent).toBe("견적서");
    expect(card.querySelector(".item-card-file")?.textContent).toBe("이사 체크리스트.pdf");
  });

  test.each([[null], [undefined]])("a goal with no budget (%s) shows no spend line", async (none) => {
    const card = await cardOfGoal("G7", none);
    expect(card.querySelector("[data-testid=item-card-spend]")).toBeNull();
  });
});
