type ActivityData = {
  step: { id: string; name: string; phase: "start" | "end"; intent: string | null; failed: boolean | null };
  file: { path: string; added: number; removed: number };
  command: { command: string; exit_code: number | null; tail: string[] };
  test: { passed: number; failed: number };
  source: { title: string; address: string; read_at: number };
  subagent: { id: string; agent: string; state: "start" | "end" | "failed"; model: string; tokens: number };
  retry: { id: string; from: string; to: string; reason: "unavailable" | "check_failed" | "low_confidence" };
  text: { message: string; text: string };
  usage: { model: string; tokens: number };
  end: { pull_request: string | null; branch: string | null; files: string[]; pictures: string[]; numbers: { value: string; source: string }[] };
};

export type ActivityLine = {
  [K in keyof ActivityData]: { seq: number; at: number; kind: K; data: ActivityData[K] }
}[keyof ActivityData];

const record = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const string = (v: unknown) => typeof v === "string";
const strings = (v: unknown) => Array.isArray(v) && v.every(string);
const nullable = (v: unknown) => v === null || string(v);
const count = (v: unknown) => typeof v === "number" && Number.isSafeInteger(v) && v >= 0;

function validLine(line: unknown): line is ActivityLine {
  if (!record(line) || !Number.isSafeInteger(line.seq) || !Number.isSafeInteger(line.at) || !record(line.data)) return false;
  const d = line.data;
  switch (line.kind) {
    case "step": return string(d.id) && string(d.name) && (d.phase === "start" || d.phase === "end") && nullable(d.intent) && (d.failed === null || typeof d.failed === "boolean");
    case "file": return string(d.path) && count(d.added) && count(d.removed);
    case "command": return string(d.command) && (d.exit_code === null || Number.isSafeInteger(d.exit_code)) && strings(d.tail);
    case "test": return count(d.passed) && count(d.failed);
    case "source": return string(d.title) && string(d.address) && Number.isSafeInteger(d.read_at);
    case "subagent": return string(d.id) && string(d.agent) && string(d.model) && count(d.tokens)
      && (d.state === "start" || d.state === "end" || d.state === "failed");
    case "retry": return string(d.id) && string(d.from) && string(d.to)
      && (d.reason === "unavailable" || d.reason === "check_failed" || d.reason === "low_confidence");
    case "text": return string(d.message) && string(d.text);
    case "usage": return string(d.model) && count(d.tokens);
    case "end": return nullable(d.pull_request) && nullable(d.branch) && strings(d.files) && strings(d.pictures) && Array.isArray(d.numbers)
      && d.numbers.every((n) => record(n) && string(n.value) && string(n.source));
    default: return false;
  }
}

export function activityBatch(value: unknown, after: number): value is ActivityLine[] {
  if (!Array.isArray(value)) return false;
  for (const line of value) {
    if (!validLine(line) || line.seq <= after) return false;
    after = line.seq;
  }
  return true;
}

export function appendActivity(previous: readonly ActivityLine[], batch: readonly ActivityLine[]): ActivityLine[] {
  const latest = new Map<string, number>();
  for (const line of batch) if (line.kind === "text") latest.set(line.data.message, line.seq);
  const lines = [...previous, ...batch];
  return latest.size ? lines.filter((l) => l.kind !== "text" || (latest.get(l.data.message) ?? l.seq) === l.seq) : lines;
}
