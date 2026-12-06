import { act, cleanup, render, screen } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { generateScene, SYNTHETIC_SEED } from "./fixtures/synthetic";
import { W } from "./words";

afterEach(async () => {
  await act(async () => cleanup());
});

// lina-app#342: a reload starts the app again on the address and the history entry it had.
for (const wide of [false, true]) {
  test(`a reload of #/talk/<agent> stays on that agent's chat (${wide ? "1280" : "390"})`, async () => {
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
    const scene = generateScene(SYNTHETIC_SEED, { now: 1_800_000_000 });
    const agent = scene.agents.agents[1];
    const chat = `#/talk/${agent.id}`;
    window.history.replaceState({ stack: [chat], scroll: {} }, "", `/app/${chat}`);
    render(<App store={new Store(new SyntheticSource({ scene }))} />);
    await screen.findByRole("region", { name: `${agent.name} ${W.talk}` });
    await act(async () => new Promise((resolve) => setTimeout(resolve, 100)));
    expect(window.location.hash).toBe(chat);
    expect(screen.getByRole("region", { name: `${agent.name} ${W.talk}` })).toBeTruthy();
  });
}
