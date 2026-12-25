import type { SettingsView } from "../api/client";

export type SpendingLimits = NonNullable<SettingsView["spending"]>;
export type SpendingField = keyof SpendingLimits;

/** How many decimals a limit is written with, and the most the core takes: an amount is stored in millionths, the overrun in whole percent. */
export const SPENDING: Readonly<Record<SpendingField, { readonly decimals: number; readonly most: number }>> = {
  day: { decimals: 6, most: Number.MAX_SAFE_INTEGER },
  month: { decimals: 6, most: Number.MAX_SAFE_INTEGER },
  margin_percent: { decimals: 0, most: 2 ** 31 - 1 },
};
export const SPENDING_FIELDS = ["day", "month", "margin_percent"] as const satisfies readonly SpendingField[];

// Both ways move the point in the digits. Dividing or multiplying would drift on a large amount.
export function spendingText(field: SpendingField, value: number): string {
  const { decimals } = SPENDING[field];
  if (!decimals) return String(value);
  const digits = String(value).padStart(decimals + 1, "0");
  return `${digits.slice(0, -decimals)}.${digits.slice(-decimals)}`.replace(/\.?0+$/, "");
}

/** The limit a person typed, or null when the core would refuse it. */
export function parseSpending(field: SpendingField, text: string): number | null {
  const { decimals, most } = SPENDING[field], [, whole, fraction = ""] = /^(\d+|\d{1,3}(?:,\d{3})+)(?:\.(\d+))?$/.exec(text.trim()) ?? [];
  if (whole === undefined || fraction.length > decimals) return null;
  const value = Number(whole.replaceAll(",", "") + fraction.padEnd(decimals, "0"));
  return value <= most ? value : null;
}
