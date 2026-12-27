# KORAIL Booking Integration Gate (Issue #874)

This note records whether KORAIL permits an integration that LINA could use to book tickets, and what must be true before booking is enabled. It changes no product code. Sources were checked on 2026-12-24 without an account, an application or a booking. Code references are to `c6a85b0fb`.

**Booking stays disabled.** KORAIL opens a booking API to companies it has agreed terms with. LINA has no such agreement, and the documents needed to review the API are not public. LINA ships no KORAIL booking path. The [timetable lookup](https://github.com/lina-system/lina/issues/873) and the [handoff to KORAIL](https://github.com/lina-system/lina/issues/853) do not depend on this gate.

## What the official sources say

- **Third-party booking exists.** KORAIL [announced on 2026-12-02](https://info.korail.com/info/selectBbsNttView.do?bbsNo=199&key=911&nttNo=27642) that it opens a booking API to three companies, which build train lookup, reservation, payment and issuance on it.
- **It needs KORAIL's agreement.** The Ministry of Science and ICT [stated on 2026-12-07](https://www.msit.go.kr/bbs/view.do?bbsSeqNo=86&nttSeqNo=3186388&sCode=user) (attached PDF) that KORAIL allows integrations by consultation when they use the official API, keep to limits on connection speed and call volume, and do not repeat lookups automatically. It counts six domestic and four overseas companies.
- **There is also a hosted page.** KORAIL [announced a standard purchase screen](https://info.korail.com/info/selectBbsNttView.do?bbsNo=199&key=911&nttNo=24285) on 2025-03-05 for the sites and apps of public bodies and companies. The announcement gives no public sign-up or specification.
- **The government portal lists KORAIL booking, but not for on-demand applications.** The [service page](https://openservice.go.kr/travelKtxBook) describes it without technical documents. It is not among the 27 services on the [on-demand application page](https://www.openservice.go.kr/onDemandApp). That page takes applications from companies and other organizations, asks for a business registration certificate, and says 2026 applications are closed and later ones go to the review in the first quarter of 2027.

| Item to verify | Finding |
|---|---|
| Documentation | Not public. No specification for reservations, live seats, fares or original transaction lookup was found on the KORAIL, portal or ministry pages above. |
| Terms of use | Not public. The portal's [general procedure](https://openservice.go.kr/serviceProc) has the parties agree terms of use after selection. The ministry statement gives the operating limits only in outline. |
| Version | Could not be verified. No version or change policy was found. |
| Authentication | Partly verified. Under the general procedure the support center issues a production API key at launch. The on-demand page requires linking users by CI, Korea's identity-verification value. Whether KORAIL's API works this way could not be verified. |
| Controlled test environment | Partly verified. The general procedure includes a verification service and integration tests for selected companies. Access to one for KORAIL booking could not be verified. |

Two public KORAIL data APIs do not fill the gap. [Train operation data](https://www.data.go.kr/data/15125762/openapi.do) describes plans and past runs, with no seats, fares or reservations. [Ticket verification](https://www.data.go.kr/data/15099981/openapi.do) reports whether a trip on a purchased ticket was completed, from two days after travel. It cannot settle a lost booking response.

## What must not be used

KORAIL's [passenger terms](https://info.korail.com/info/contents.do?key=922) (full text amended 2026-06-30, in force since 2026-08-01, membership terms, Article 11) let it act against a membership when booking with macros or other automation programs, or by improper means, disrupts ticket distribution. Someone who loses membership on this ground cannot rejoin for three years, and never after losing it twice. KORAIL also [blocks suspected macros](https://info.korail.com/info/selectBbsNttView.do?bbsNo=199&key=911&nttNo=25534) at sign-in and ticket lookup.

Unofficial clients, reverse-engineered app APIs, and signing in to or operating KORAIL's booking screens for the person are therefore not substitutes. This includes wrapping one in an MCP server.

## Conditions that lift the block

All of these are needed. Record the evidence as [service review](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/toolbox/README.md#evidence-for-each-service) asks.

1. KORAIL agrees in writing that LINA may use the integration, including requests made by an AI agent for a person and installations the owner hosts.
2. LINA holds the versioned specification and the terms. They cover reservation, live seats and fares, payment deadline, cancellation terms, and lookup of the original transaction by a reference that survives a lost response.
3. The authentication method, the holder of the credential, expiry and revocation are known, as are recipients, minimum fields, retention, costs and call limits.
4. A test environment can produce success, changed terms, a lost response and a duplicate request with no real account or charge.
5. The gaps below are closed and tested against that environment.

## What LINA already has and what is missing

This table comes from reading the code at `c6a85b0fb`. One point has changed since then: a goal turn now gets its agent's MCP servers, but may only read through them ([MCP servers](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/docs/core/mcp.md), lina#856). Only two points were also run, against a fake service on the same machine: the engine sent one call twice after HTTP 404, 502 and 503, and it takes the read-only mark from the server.

| Requirement | Existing mechanism | Missing |
|---|---|---|
| Connection for one agent | An agent receives only the servers on its list (`core/src/adapters/wire/servers.rs:75`). OAuth grants are held per agent, server and account, and the engine gets a session bearer instead of the token (`servers.rs:174-210`). A call to a server the turn was not given is blocked (`core/src/permissions/policy.rs:153`). | An authorized KORAIL server. Only OAuth credentials stay out of the engine: a static API key set as a header or environment value is passed to it unchanged, and is masked in cards, tool results and logs but not kept from the engine (`servers.rs:166-170`, `servers.rs:212-219`). Goal turns and worker runs receive no MCP servers (`core/src/talk/run.rs:1332`, `services/node/src/engine.rs:200`). |
| Approval right before booking | `order_place` is on the approval floor (`core/src/permissions/floor.rs:23`). A worker's order card is tied to its exact content and spending limit, and to `valid_until` when the order has one (`core/src/goals/outward.rs:153-228`). | An MCP call gets a generic card with no floor code (`policy.rs:114-121`, `policy.rs:165-175`). An earlier yes to a question naming only the tool can stand in for that card once, whatever the arguments of the call (`core/src/application/sessions/host.rs:1043-1049`). A tool its server marks read-only runs with no card (`policy.rs:160`). Booking needs a floor card with the train, seats, price, deadline and cancellation terms, and a display of what changed. An order without a deadline is accepted today (`outward.rs:197`), and a booking must be refused without one. |
| No duplicate booking | `goals.acts` answers a repeated act from its record and turns an unreported one into `outcome_unknown` (`core/src/goals/acts.rs:622`, `acts.rs:873`). | This covers worker runs only. The engine sends an MCP call again after HTTP 404, 502 or 503 (`agent-runtime/packages/coding-agent/src/mcp/tool-bridge.ts:89`, `tool-bridge.ts:1101-1110`). A gateway can return 502 or 503 after the service has acted, so booking must opt out. |
| Check the original transaction | The act record accepts matching evidence from a read-only lookup (`acts.rs:362-403`). | No lookup is connected: the core always passes `Unavailable` (`core/src/goals/drive.rs:852`). |
| Separate evidence for each step | `order_place` and `payment` are separate kinds (`core/src/permissions/outward.rs:22`). | Kinds and evidence for reservation, issuance, cancellation and refund, defined from the real responses. |

Do not build these against a guessed API. The specification decides the fields on the card, the lookup key and what counts as proof.
