import type { ComponentChildren } from "preact";

export function PageHeader({ kind, children, inert, testid }: {
  kind: "toolbar" | "navbar" | "navbar is-talk" | "goals-head" | "side-head" | "search-bar";
  children: ComponentChildren; inert?: boolean; testid?: string;
}) {
  return <header class={`page-header ${kind}`} inert={inert} data-testid={testid}>{children}</header>;
}
