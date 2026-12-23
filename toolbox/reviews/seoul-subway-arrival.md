# Seoul subway: ask for the next trains at a station

**Status:** Disabled: `recipient_unverified`. LINA has no kit for it. It needs a recipient LINA has verified, or a direct connection to the city's API.
**Reviewed:** 2026-12-23, from the upstream files only. Nothing was sent to the service.

This record shows a lookup that is read-only and still sends what the person typed to someone else.

## Source and licence

| Question | Finding |
| --- | --- |
| Upstream and commit | [NomaDamas/k-skill](https://github.com/NomaDamas/k-skill/tree/4e3bb066c8bce18d88e414d8606b8b24077e172d) at `4e3bb066c8bce18d88e414d8606b8b24077e172d` |
| Files read | `docs/features/seoul-subway-arrival.md`, `seoul-subway-arrival/SKILL.md` and `instruction.md`, and the arrival route, cache and logger setup in `packages/k-skill-proxy/src/server.js` |
| Dependencies and versions | The client is `curl`. The proxy is `k-skill-proxy` 0.12.1 on `fastify` ^5.12.8. |
| Licence, and parts under another licence | The client instructions are MIT. The proxy is AGPL-3.0-only and needs its own review before anyone runs or changes it. |
| Change history | Not reviewed: the action stays off for the reasons below. |
| What LINA reuses | Nothing. |
| Official data source | Seoul's real-time arrival API, `swopenapi.seoul.go.kr` |
| Upstream's own limit on use | None on using the data: the skill's folder holds no disclaimer at the pinned commit. The hard rules in its `SKILL.md` forbid payments without approval, plaintext credentials, and getting around CAPTCHA or legal limits. |
| Terms of the data and permitted use | **Unconfirmed.** The city's terms and daily limit, and any terms of the hosted proxy, were not reviewed. |

## Data and control

| Question | Finding |
| --- | --- |
| Recipients and the fields each receives | `k-skill-proxy.nomadamas.org` by default: the station name, the result range and the network address. It passes the station name and range on to the city API over plain `http`. |
| Proxy | An outside host run by the upstream project, not by the city or LINA. An environment variable can point the client at any other host. |
| Personal data, retention and masking | A station name with an address and a time can show where a person is. The code turns request logging off and keeps answers in memory for five minutes by default. What the host in service or its provider keeps is **unconfirmed**. |
| Authentication | None for the caller. The proxy holds the city's API key. |
| Cost | None stated. The proxy limits calls. |
| Approval | **Unconfirmed**: whether sending a station name to this recipient needs the person's yes. |
| Behaviour on failure | A missing key, a used-up limit and an unknown station name are listed. The guide gives no separate result for each. |
| Behaviour when access is revoked | Not built. There is no kit, so nothing is sent. |

## Guide compared with the real procedure

The guide says to give the time of the lookup. The proxy can answer from a cache that is up to five minutes old by default, and `requested_at` then holds the older time. An estimate shown with the time of asking would present stale data as live.

## Tests and real data

NOT RUN. No reader was written and no request was sent.

## Open questions

1. Connect to the city's API directly with LINA's own key, or accept the hosted proxy? A direct connection removes the unknown recipient, and still needs the city's terms and an encrypted address.
