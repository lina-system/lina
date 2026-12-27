import { cleanup, render, within } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";
import { TokenEntry } from "./token-entry";

// What a person meets on the first day (lina#2954).
afterEach(() => { cleanup(); localStorage.clear(); });

test("the sign-in page names LINA and says where the app token is found", () => {
  const view = render(<TokenEntry store={new Store(new HttpSource("web"))} onKept={() => {}} />), entry = within(view.getByTestId("token-entry"));
  expect(entry.getByText("LINA")).toBeTruthy();
  const place = document.getElementById(entry.getByLabelText("앱 토큰").getAttribute("aria-describedby")!);
  expect(place?.textContent).toContain("~/lina-server/env");
  expect(place?.textContent).toContain("LINA_APP_TOKEN");
});

test("an agent keeps its colour when others are added before it in the list", async () => {
  const colours = async (source: SyntheticSource) => {
    const view = await openApp("#/", { source });
    const found = new Map([...view.getByTestId("goal-list").querySelectorAll<HTMLElement>(".goal-filters button[title]")].flatMap((face) => {
      const mark = face.querySelector<HTMLElement>(".mark");
      return mark ? [[face.title, mark.style.getPropertyValue("--dot")] as const] : [];
    }));
    cleanup();
    return found;
  };
  const source = new SyntheticSource(), { scene } = source, before = await colours(source);
  expect(before.size).toBe(3);
  const [first] = scene.agents.agents, added = ["new-a", "new-b"].map((id) => ({ ...first, id, name: id }));
  const after = await colours(new SyntheticSource({ scene: { ...scene, agents: { agents: [...added, ...scene.agents.agents] } } }));
  expect(after.size).toBe(5);
  for (const [name, colour] of before) expect(after.get(name), name).toBe(colour);
});

test("the settings overview gives the unit of the tokens used", async () => {
  const view = await openApp("#/settings", { wide: false });
  expect(view.getByTestId("index-usage").querySelector(".sub")?.textContent).toMatch(/^오늘 [\d,]+ 토큰 · 이번 달 [\d,]+ 토큰$/);
});
