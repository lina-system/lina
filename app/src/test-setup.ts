import { act, cleanup } from "@testing-library/preact";
import { afterAll, afterEach, beforeEach, vi } from "vitest";

afterEach(() => {
  cleanup();
});

const pinned = process.env.LINA_TEST_CLOCK?.match(/^(\d\d):(\d\d)$/);
if (pinned) {
  beforeEach(() => {
    const at = new Date();
    at.setHours(Number(pinned[1]), Number(pinned[2]), 0, 0);
    vi.setSystemTime(at);
  });
  afterEach(() => {
    vi.useRealTimers();
  });
}

export async function flushAfterPaint(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 50));
  });
}

afterAll(flushAfterPaint);
