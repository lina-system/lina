# TypeScript patterns
Code examples for `SKILL.md`. See [`type-system-discipline`](../../principle-type-system-discipline/SKILL.md) and [`boundary-discipline`](../../principle-boundary-discipline/SKILL.md).

## Branded types & Discriminated unions
Validate once at boundary; trust `readonly __brand: "X"`. Use one discriminant (`kind`/`type`/`tag`) and total types (`NonEmpty<T>`, `[T, T][]`, `{ start: Date; durationMs: number }`) instead of `!`, `arr[0] as T`, or repeated length guards (keep `T[]` only when all ops are total like `sum`).
```ts
type AgentId = string & { readonly __brand: "AgentId" };
const parseAgentId = (input: string): AgentId => { if (!isUUID(input)) throw new Error(`Invalid agent id: ${input}`); return input as AgentId; };
type DiffState = { kind: "loading" } | { kind: "ready"; diff: GitDiff } | { kind: "error"; error: string };
type NonEmpty<T> = [T, ...T[]];
const isNonEmpty = <T>(arr: T[]): arr is NonEmpty<T> => arr.length > 0;
```

## `unknown`, schemas, narrowing & no `as` casts
External data (`JSON.parse`, RPC, IPC, files, env, DB) enters as `unknown`. Use repo's schema library (no new dep) so one schema owns validation and `z.infer` derives the type (annotate `z.ZodType<T>` if type leads). Replace `as` and lying `is X` guards with discriminants, narrowing, boundary parsing, or `satisfies`.
Narrowing order: (1) union `switch`/`if`, (2) `in`, (3) `typeof`/`instanceof`, (4) verified type guard, (5) `as` only after validation; assign `default` to `never` (`void _exhaustive` in void switches).
```ts
const UserSchema = z.object({ id: z.string().uuid(), role: z.enum(["admin", "member"]) });
type User = z.infer<typeof UserSchema>;
const config = { theme: "dark", cols: 3 } satisfies Config;
function area(s: Shape): number {
  switch (s.kind) {
    case "circle": return Math.PI * s.radius ** 2;
    case "rect": return s.width * s.height;
    default: { const _exhaustive: never = s; return _exhaustive; }
  }
}
```

## Boundary validation, derived types & object args
Validate once at ingress (`ignoreUnknownFields` for wire; versioned blob + `try/catch` for stored JSON); never re-validate deep in call chains. Derive shapes from `.proto`/OpenAPI/GraphQL/DB (`Pick`, `Omit`, `Parameters`, `ReturnType`, `Awaited`, `typeof`). Use object args for multi-param calls except hot loops (render, tokenizers, parsers).
