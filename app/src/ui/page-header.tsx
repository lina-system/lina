import type { ComponentChildren } from "preact";

export function PageHeader({ kind, children, tools, inert, testid }: {
  kind: "toolbar" | "navbar" | "navbar is-talk" | "goals-head" | "side-head" | "search-bar";
  children: ComponentChildren; tools?: ComponentChildren; inert?: boolean; testid?: string;
}) {
  return <header class={`page-header ${kind}`} inert={inert} data-testid={testid}>
    {children}
    {tools && <div class="toolbar-tools">{tools}</div>}
  </header>;
}
