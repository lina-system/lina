import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { back } from "../router";
import { W } from "../../../client/src/words";
import { BackIcon } from "./icons";
import { PageHeader } from "./page-header";
import { useDismiss } from "./parts";

// Portal out of the inert opener, but stay inside the stack's view transition.
export function PhonePage({ title, testid, step, children, tools, onBack = back, onScroll, closeId, bodyClass = "" }: {
  title: string; testid: string; step?: string; children: ComponentChildren; tools?: ComponentChildren; onBack?: () => void;
  onScroll?: (event: Event) => void; closeId?: string; bodyClass?: string;
}) {
  const [host, setHost] = useState<Element | null>(null), button = useRef<HTMLButtonElement>(null);
  useDismiss(true, onBack, { preventDefault: true });
  useLayoutEffect(() => {
    const opener = document.activeElement;
    setHost(document.querySelector(".stack") ?? document.body);
    return () => { if (opener instanceof HTMLElement) opener.focus({ preventScroll: true }); };
  }, []);
  useLayoutEffect(() => {
    if (host && !button.current?.closest(".phone-page")?.contains(document.activeElement)) button.current?.focus({ preventScroll: true });
  }, [host]);
  return host && createPortal(
    <section class="phone-page" aria-label={title} data-testid={testid} data-frame="page" data-step={step}>
      <PageHeader kind="navbar" tools={tools}>
        <button ref={button} type="button" class="tool chat-back" aria-label={W.back} onClick={onBack} data-testid={closeId ?? "page-back"}><BackIcon /></button>
        <h1 class="toolbar-name one-line">{title}</h1>
      </PageHeader>
      <div class={`phone-page-body ${bodyClass}`} onScroll={onScroll}>{children}</div>
    </section>, host,
  );
}
