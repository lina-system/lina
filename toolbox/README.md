# Larnax

> Architecture: [Library](../docs/ARCHITECTURE.md#library-larnax)

See the [Larnax guide](LIBRARY-GUIDE.md) ([한국어](LIBRARY-GUIDE.ko.md)) to decide what to add, combine, or test.

The `toolbox/` directory holds LINA's certified built-in playbooks, work kits, skills, and official scenarios ([ARCHITECTURE.md](../docs/ARCHITECTURE.md#library-larnax)); base rules live in [`../agents/prompts/base/`](../agents/prompts/base/). Nothing in `toolbox/` is created or modified at runtime; owner settings, personal scenarios, and custom skills live in core storage.

## Certified workflows

A conversation workflow and a work kit are one category, certified workflows. Anything the router may pick or a LINA Worker may load exists only as a file in this repository that was merged by the ordinary path: an issue, a pull request, the required checks and review. A new workflow or kit, or a change to one, is ordinary development. Nothing creates or edits one at runtime, and the chat has no builder. The owner's private config is data, not a workflow: it lives in core storage and needs no pull request. A kit from someone else (#545) stays uncertified until it is reviewed and installed with the owner's yes, and runs only on container-slot nodes.

| Path | Contents |
| --- | --- |
| [`../agents/prompts/base/`](../agents/prompts/base/) | Base rules prepended to conversation and goal sessions. Overrides any conflicting scenario, playbook, or work kit. |
| [`workflows/index.yaml`](workflows/index.yaml), [`workflows/how/`](workflows/how/), [`workflows/what/`](workflows/what/) | The methods and targets a request is sorted by (#522, #537): one table of each key, its wording, and its label pieces, and a file of text for each method and each target. `lina-core` compiles them in at build time; the `kind` tool of a conversation turn names a method (required) and a target (optional) and hands back the composed playbook. |
| [`skills/`](skills/) | Flat skill folders (`SKILL.md`, `scripts/`, `references/`) holding role-scoped skills, worker skills, and the thinking skills translated into `toolbox/workflows/`; sibling links use `../<name>/SKILL.md`. |
| [`kits/`](kits/) | One folder per kind of work, holding the kit's manifest and sample config ([format](kits/README.md)). A kit's skills and code stay in `skills/`. |
| [`reviews/`](reviews/) | One record for each action on an outside service: its source, licence, terms, recipients and why it is on or off ([format](reviews/README.md)). |
| [`scenarios/`](scenarios/) | One file per official scenario and the list of retired IDs ([format](scenarios/README.md)). `lina-core` compiles them in at build time. |
| [`../agents/prompts/workers/`](../agents/prompts/workers/) | The rules of a lead that gives parts to workers, the shape of a worker's result, and the `research` and `browser` worker definitions. |
| [`NOTICES.md`](NOTICES.md) | Pinned upstream commits and full MIT notices (mirrored in `LICENSES/`). |

## Scenario review

Official scenarios are the fourth layer of Larnax: certified static definitions resolved by stable ID that reference playbooks and work kits below them without holding procedures, scripts, or secrets of their own. Base rules and core permission checks always override them. [`scenarios/`](scenarios/README.md) holds what a release offers. The examples below are candidates for review. They do not indicate installed integrations.

A scenario names an outcome and refers to capabilities the core can resolve. Keep the definition separate from run inputs, credentials, schedules, approvals, and results. Personal combinations belong in owner storage. Natural language, the app, and the SDK use the same definition. Validate each step against the available actions and their input and output constraints. Reject unknown actions, incompatible inputs, and attempts to supply executable instructions. If access is revoked, stop the affected step even on a pinned run.

An official entry needs a stable ID, a name in the person's language, input constraints, required connections, supported effects, and a result example. Before a run, show which steps LINA can perform, which connections it needs, and where the person takes over; selecting a title opens details only, and the person enters only the values for this run. The [routing design](../docs/core/talk.md#two-axis-request-routing-and-kind-labels) pairs a target with a method. The target supplies completion criteria and the method supplies the procedure. A method can stand alone when no target applies. Only a goal can dispatch a worker with a kit. Reuse the same parts across scenarios.

| Example | Inputs for this run | Supported steps and evidence in this example |
|---|---|---|
| Book a train on Korail | Stations, date, departure window | Show scheduled KTX trains and the timetable's effective dates. After the person picks a train, offer to open Korail's official booking page. Opening it confirms only the handoff. Check live service, seats, fare, and booking on Korail. |
| Check pickup stock | Store and product | Show the pickup quantity and when it was checked. The lookup places no order and reserves no stock. |
| Compare contract revisions | Two documents and the clauses to review | Return differences with references to both originals. Leave both intact and send nothing. |

### Evidence for each service

Review one action at a time. Include the following evidence in the pull request that adds or changes it, and keep it as a [service review](reviews/README.md).

1. Pin the source, revision, skill path, and dependency versions. Check the license, required notices, service terms, and permitted access. Record which steps LINA will maintain. Never install or update upstream skills at runtime.
2. List each recipient, including any proxy, and the fields it receives. Check retention, redaction, agent access, allowed destinations, charges, and the approval floor. Treat service responses as external data. Keep credentials outside the definition. Refuse undeclared transfers.
3. Test with synthetic inputs and controlled responses. Cover success, empty results, expired data, revoked access, timeouts, and changed response formats. Show what was sent and prove that no extra action ran. Keep the action disabled until the permitted service path and its results are verified.
4. Compare the previous release with the proposed one. Reject broken references or effects beyond the reviewed capability. Check that an active run keeps its definition and versions across an upgrade. Recheck a pending submission if its definition changed.

### Everyday examples from K-Skill

The following links pin each candidate to [one source revision](https://github.com/NomaDamas/k-skill/tree/4e3bb066c8bce18d88e414d8606b8b24077e172d). The repository defaults to [MIT](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/LICENSE). The [proxy](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/packages/k-skill-proxy/LICENSE) and [dashboard](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/infra/k-skill-proxy-dashboard/LICENSE) use the GNU Affero General Public License v3.0 only. Review those components separately from the client procedures. A service can use a different approved connection.

| Intent and source | Candidate step | Limit to test |
|---|---|---|
| [Book a train on Korail](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/railway-timetable.md) | Filter Korail's published KTX workbook by stations, date, and time. | Scheduled service only. The app owns the separate [handoff to Korail](https://github.com/lina-system/lina/issues/853). |
| [Check subway arrivals](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/seoul-subway-arrival.md) | Show direction, estimated arrival, and observation time. | The default hosted proxy receives the station name. Verify the recipient before sending it. Never show a stale estimate as live. |
| [Compare express buses](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/express-bus-booking.md) | Compare departures and quoted fares between terminals. | Exclude the upstream seat hold and payment flow. |
| [Check Daiso pickup stock](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/daiso-product-search.md) | Check one product at one store. | Keep online stock separate. Do not place an order or reserve pickup. |
| [Track a parcel](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/delivery-tracking.md) | Send a valid tracking number only to the selected carrier and return its latest event. | Keep the number out of examples and logs. Distinguish an unknown parcel from a carrier outage. |
| [Compare flights](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/docs/features/flight-ticket-search.md) | Compare observed fares by date and link to search results. | A search link guarantees neither a fare nor a ticket. |

### Korail acceptance example

The [timetable lookup](https://github.com/lina-system/lina/issues/873) and [booking integration](https://github.com/lina-system/lina/issues/874) have separate acceptance criteria. The [timetable kit](kits/timetable/manifest.yaml) holds the lookup. It is unavailable until KORAIL's permission is confirmed ([review](reviews/korail-timetable.md)). Booking stays disabled until the [KORAIL integration conditions](../docs/research/874-korail-booking-integration.md) are met.

Use a synthetic workbook with two Seoul to Busan trains departing at 08:10 and 10:20 on a covered date. A request for departures between 08:00 and 09:00 returns only the first train, with the source and effective dates. A valid empty window, an uncovered date, and an unreadable workbook produce three distinct results. None establishes a cancellation, delay, fare, or seat count.

After the person chooses the train, open the verified official booking page only on request. If it cannot accept the selection, show what to re-enter. A blocked launch keeps the inputs. Returning from the page leaves the booking status unknown. Assert zero logins, holds, waitlist requests, reservations, payments, cancellations, and automatic repeat searches by LINA.

Before requesting approval to book, verify that the integration permits reservations and confirm the train, passengers, seats, fare, and payment deadline. If the fare or train changes, present the new terms for a fresh decision. If a response is lost, check the original transaction before any retry. Keep an unknown result unresolved. Require distinct service evidence for reservation, payment, issuance, cancellation, and refund.

## How assets load today

- **Base rules.** Prepended by `lina-core` to the fixed leading prompt of conversation and goal sessions. The core supplies a separate short prompt and brief for a LINA Worker.
- **Playbooks.** For a conversation turn, `talk` combines the work target with the execution method: when the `kind` tool names a method and an optional target, the matching parts of `toolbox/workflows/` (the same for all agents, compiled into `lina-core`) come back as that tool call's result and stay on the turn, and the fixed prompt stays unchanged ([docs/core/kinds.md](../docs/core/kinds.md), [docs/core/talk.md](../docs/core/talk.md#two-axis-request-routing-and-kind-labels)). A goal opened for the pair reads only the planning and verification criteria those parts mark in `goal:`, in its digest. The core also lists skills by agent role for conversations, loadable on demand with `skill_view`, and supplies the library index to goal sessions.
- **Report documents.** `report_guide`, a tool of conversations and goal sessions, answers [`skills/report-document/`](skills/report-document/): the rules for a report in Korean and the pinned Korean Protocol below them. The skill is in no list and in no worker's kit, so a chat message or a card never follows it.
- **Task handoff.** The [contract](../docs/core/goals.md#task-handoff-and-proof) gives the worker the kind of work, purpose, completion condition, numbered proof, outward limits and, for code, repository and base. The core selects the kit by kind (`code`, `research`, `operations`, `other`). The worker picks a procedure. Only `arena`, `swarm` and `interrogate` can be requested explicitly. The session plans independent work together, orders dependencies with `after`, and asks for fresh proof with `replaces` when a result changes. It checks the final version and reports the evidence to the person.
- **Work kits (worker runs).** A work kit is assigned to a worker run from `toolbox/skills/` by task kind (#538). No agent role rule applies to it, and `disable-model-invocation` is ignored on work-kit skills. A kit declares what it needs and may do in `kits/<kind>/manifest.yaml`, which the core parses from the text its build holds ([kits/README.md](kits/README.md)).
- **[Worker package](../docs/core/nodes.md#worker-package).** The node writes the kit outside the checkout. The lead and its subagents can read the listed paths and use the two record tools under the same run claim. The package also carries a table that picks the file edit tool for each model.
- **Workers by kind of work.** `lina-core` compiles `agents/prompts/workers/` in (`core/src/goals/assign.rs`, lina#166). `lead.md` is for the lead's prompt. `research.md` and `browser.md` are agent definitions in the form of a kit's agent page: `name` and `description` in the front matter, the prompt as the body. `result.md` is added once to the prompt of each kind's agent. One prompt serves every model. No model has an addition today: one is written only for a named failure of that model, and its first line says the failure and the run that showed it. No text in `agents/prompts/workers/` comes from a public source.
- **Scenarios.** `lina-core` compiles in the definitions of [`scenarios/`](scenarios/README.md) and serves them read only at `GET /api/lina/scenarios` and `GET /api/lina/scenarios/{id}`, each answer with the release and a digest of the catalog. A definition names playbook parts and work kits by key, and a build whose definition names a missing one fails its tests. Rolling the server back brings back the definitions of that release. No conversation starts one yet ([#853](https://github.com/lina-system/lina/issues/853)). Personal scenarios will live in owner storage alongside custom skills.
- **Tools.** Ask the owner with `clarify` in conversation; in a worker run, blocking questions or unapproved approval-floor actions stop with `result: blocked`. A conversation agent opens a sibling skill with `skill_view`, and a worker run reads it at its path with `read`. Track steps with `todo`, and search records with `search`/`open` (`lina_recall`/`lina_open` in a worker run).
- **Subagents.** Subagent findings are data only; `lina-core` enforces limits and judges completion.
- **The code kit.** [`kits/code/`](kits/code/) holds its manifest, adapter page and agent. A code run gets every folder in `skills/` except the manifest's lists: `on_request` skills come only when the task names them, and `never` skills, meant for a machine's human user, never reach a run. The worker prompt carries `follow-playbook` and then the adapter page, which wins where they differ.
- **The browser and computer kit.** [`kits/browser/`](kits/browser/) holds its manifest, adapter page and empty sample config. A run whose task names `browser-work` or `computer-work` gets both methods and then the adapter page in its prompt, and nothing of the code kit. The kit holds the general method only: accounts, sites and limits are owner data in core storage, and a browser profile is named only by the core. Site-specific skills and checks are added with the first real task (#168, #171).
- **Format and links.** A skill that a conversation can see also needs `session-note`: its line in the conversation's skills list, at most 100 characters, saying when to use it, with a short Korean cue. Quote YAML `description` and `session-note`, match `name` to the folder name, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
