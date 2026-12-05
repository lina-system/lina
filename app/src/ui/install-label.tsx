import { useApp } from "./parts";

/** Which install the app is open on, in the operator's words; `test` has its own tint. No label, no element. */
export function InstallLabel() {
  const { label } = useApp();
  if (!label) return null;
  return (
    <span class={label.kind === "test" ? "install-label is-test" : "install-label"} data-kind={label.kind ?? undefined} data-testid="install-label">
      {label.text}
    </span>
  );
}
