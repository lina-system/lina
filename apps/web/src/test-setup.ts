import { act, cleanup } from "@testing-library/preact";
import { afterAll, afterEach, beforeEach, vi } from "vitest";

afterEach(() => {
  cleanup();
});

// The word tables follow the browser's language, and the tests read the Korean ones on every machine.
Object.defineProperty(navigator, "language", { value: "ko-KR", configurable: true });

// jsdom lacks the native modal methods the share sheet and the profile menu open with.
if (typeof HTMLDialogElement !== "undefined") {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { this.open = false; };
}

// jsdom lays nothing out, so nothing scrolls into view; a test that needs that stubs its own observer.
globalThis.IntersectionObserver ??= class { observe() {} unobserve() {} disconnect() {} } as unknown as typeof IntersectionObserver;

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
