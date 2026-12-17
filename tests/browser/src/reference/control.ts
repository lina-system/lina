import type { Start } from "../model.ts";

/** Calls a mock LINA service of the world (`Start.control`). */
export async function control<T>(start: Start, method: "GET" | "POST", path: string, body?: unknown): Promise<T> {
  const response = await fetch(start.control + path, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const value = (await response.json()) as T & { error?: string };
  if (!response.ok) throw new Error(value.error ?? `${path} answered ${response.status}`);
  return value;
}
