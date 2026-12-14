import type { ComponentChildren } from "preact";
import type { ActivityLine, Run } from "../api/client";
import { dateClock } from "../time";
import { STEP_DONE_WORD, STEP_WORD } from "../words";
import { A } from "./words";

const only = <K extends ActivityLine["kind"]>(lines: readonly ActivityLine[], kind: K) =>
  lines.filter((line): line is Extract<ActivityLine, { kind: K }> => line.kind === kind);
const latest = <T extends { seq: number }>(rows: readonly T[], key: (row: T) => string) =>
  [...new Map(rows.map((row) => [key(row), row] as const)).values()].sort((a, b) => a.seq - b.seq);
const named = (words: Readonly<Record<string, string>>, name: string) => Object.hasOwn(words, name) ? words[name] : name;

function Address({ address, label = address }: { address: string; label?: string }) {
  const url = URL.parse(address);
  return url && (url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password
    ? <a class="act-link" href={url.href} target="_blank" rel="noopener noreferrer">{label}</a> : <span>{label}</span>;
}

const Block = ({ title, children }: { title: string; children: ComponentChildren }) =>
  <section class="act-block"><h3 class="act-title">{title}</h3><ul class="act-list">{children}</ul></section>;

const Row = ({ main, sub, side, failed }: { main: ComponentChildren; sub?: ComponentChildren; side?: ComponentChildren; failed?: boolean }) =>
  <li class={`act-row${failed ? " is-failed" : ""}`}><span class="act-main">{main}</span>{side ? <span class="act-side">{side}</span> : null}{sub ? <span class="act-sub">{sub}</span> : null}</li>;

function Proof({ end, run }: { end?: Extract<ActivityLine, { kind: "end" }>["data"]; run: Run }) {
  const request = end?.pull_request ?? run.pull_request, branch = end?.branch ?? run.branch?.name;
  if (!request && !end?.branch && !end?.files.length && !end?.pictures.length && !end?.numbers.length) return null;
  return (
    <Block title={A.proof}>
      {/* The core names its pull request by an internal path; the person knows it by its branch. */}
      {(request || end?.branch) && <Row main={request ? A.pullRequest : A.branch} side={branch && <code>{branch}</code>} />}
      {end?.files.map((path) => <Row key={path} main={<code>{path}</code>} />)}
      {end?.pictures.map((name) => <Row key={name} main={A.pictures} side={<Address address={name} />} />)}
      {end?.numbers.map((number) => <Row key={`${number.value}:${number.source}`} main={number.value} side={<Address address={number.source} />} />)}
    </Block>
  );
}

export function ActivityDetails({ lines, run }: { lines: readonly ActivityLine[]; run: Run }) {
  const live = run.state === "running" || run.state === "checking";
  const words = only(lines, "text").at(-1);
  const steps = only(lines, "step");
  const active = live ? latest(steps, (l) => l.data.id).filter((l) => l.data.phase === "start") : [];
  const agents = latest(only(lines, "subagent"), (l) => l.data.id);
  const usage = latest(only(lines, "usage"), (l) => l.data.model);
  const files = latest(only(lines, "file"), (l) => l.data.path).reverse();
  const commands = only(lines, "command");
  const test = only(lines, "test").at(-1)?.data;
  const retries = only(lines, "retry");
  const sources = only(lines, "source").reverse();
  const exit = (code: number | null) => code === null && !live ? A.unknownExit : A.exit(code);
  return (
    <div class="act">
      {words && <p class="act-words">{words.data.text}</p>}
      {active.length > 0 && <ul class="act-list">{active.map(({ data }) => <Row key={data.id} main={named(STEP_WORD, data.name)} sub={data.intent} />)}</ul>}
      <Proof end={only(lines, "end").at(-1)?.data} run={run} />
      {(files.length > 0 || test) && <Block title={A.changes}>
        {files.map(({ data }) => <Row key={data.path} main={<code>{data.path}</code>} side={A.fileDelta(data.added, data.removed)} />)}
        {test && <Row main={A.tests(test.passed, test.failed)} failed={test.failed > 0} />}
      </Block>}
      {commands.length > 0 && <Block title={A.commands}>
        {commands.map(({ seq, data }) => <Row key={seq} main={<code>{data.command}</code>} side={exit(data.exit_code)} failed={data.exit_code !== null && data.exit_code !== 0} />)}
      </Block>}
      {sources.length > 0 && <Block title={A.sources}>
        {sources.map(({ seq, data }, at) => <Row key={seq} main={<Address address={data.address} label={data.title || data.address} />} side={dateClock(data.read_at)}
          sub={live && at === 0 ? A.currentPage(data.address) : data.title ? data.address : null} />)}
      </Block>}
      {agents.length > 0 && <Block title={A.agents}>
        {agents.map(({ data }) => <Row key={data.id} main={data.agent} failed={data.state === "failed"} sub={A.agentLine(data.state, data.model)} side={A.tokenCount(data.tokens)} />)}
      </Block>}
      {usage.length > 0 && <Block title={A.tokens}>
        {usage.map(({ data }) => <Row key={data.model} main={data.model} side={A.tokenCount(data.tokens)} />)}
      </Block>}
      {retries.map(({ seq, data }) => <p key={seq} class="act-retry"><span class="act-title">{A.retry}</span> {A.retried(data.from, data.to, data.reason, agents.find((a) => a.data.id === data.id)?.data.agent)}</p>)}
      {(steps.length > 0 || commands.length > 0) && <details class="act-raw">
        <summary>{A.raw}</summary>
        <ol class="act-list">
          {lines.map((line) => {
            if (line.kind === "step") return <Row key={line.seq} main={named(STEP_DONE_WORD, line.data.name)} sub={line.data.intent}
              side={line.data.failed ? A.failed : line.data.phase === "start" ? A.started : A.done} failed={line.data.failed === true} />;
            if (line.kind === "command") return <li key={line.seq} class="act-row"><code class="act-main">{line.data.command}</code>
              {line.data.tail.length > 0 && <pre class="act-tail">{line.data.tail.join("\n")}</pre>}</li>;
            return null;
          })}
        </ol>
      </details>}
    </div>
  );
}
