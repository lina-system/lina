# 0017. PostgreSQL holds facts and Neo4j finds what a correction touches

**Accepted** · [Decision index](README.md) · [Trace the impact of a correction](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/ontology.md#trace-the-impact-of-a-correction-with-neo4j)

## The choice

A museum moves an opening from the 12th to the 19th. The printing task was planned back from that date, and a reminder was planned back from the printing. Both must move. A lecture in the same project was also on the 12th, and it must stay. A search for the date finds all three.

LINA follows recorded links instead. Neo4j walks from the changed date to the task and then to the reminder. PostgreSQL alone holds what is true, who said it and who approved it. Neo4j holds only opaque identifiers, links and the versions and dates needed to follow them. It holds no text and no names, so it can be deleted and rebuilt at any time.

If Neo4j is down, late or different from the record, PostgreSQL gives the answer.

## Alternatives

**Use PostgreSQL alone.** It can follow the same links, and there is one database less to run. This is the strongest alternative, and LINA keeps it as the fallback. The choice expects Neo4j to suit long chains of links better. No measurement supports that yet.

**Keep facts in Neo4j too.** One query could return a link and its meaning. Two stores could then disagree about a date or an approval, and losing the graph would lose facts.

**Search for related text.** This needs no recorded links. It would find the lecture and could miss a reminder that never mentions the opening.

## Consequences

LINA maintains two ways to find the same links, and they must agree. Work has to record which date it used. A result from Neo4j is a list of things to check. Before anything changes, the core reads the current record and permissions in PostgreSQL.

After a fault the graph is rebuilt in the background. It returns to use only after [a full comparison](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/ontology.md#return-to-the-graph-after-a-fault) with PostgreSQL. A connection that works again is not enough.

Neo4j is planned for 0.1.0, installed with the server. The connection to it is not built. PostgreSQL can already record these links and find the affected tasks and reminders, but nothing in the running product submits a corrected date yet. [Issue 1536](https://github.com/lina-system/lina/issues/1536) covers the graph lookup, and [issue 2713](https://github.com/lina-system/lina/issues/2713) covers installation. The ontology document still lists the default installation as undecided. Rebuild time is unknown.

A later change may drop or replace Neo4j without losing a fact. Evidence decides: whichever way finds the affected work better in a measurement is the one to use. It must never let the graph approve an action or become the only place where something is recorded.
