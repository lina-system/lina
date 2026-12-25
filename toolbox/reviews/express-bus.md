# Express bus (KOBUS): compare departures and fares

**Status:** Disabled: `exceeds_lookup`. LINA has no kit for it. It needs a lookup that cannot reach the seat hold, and terms that allow it.
**Reviewed:** 2026-12-23, from the upstream files only. Nothing was sent to the service.

This record shows a procedure whose lookup and seat hold share one script. A held seat is taken from other passengers, so it is a change on the service and no part of a comparison.

## Source and licence

| Question | Finding |
| --- | --- |
| Upstream and commit | [NomaDamas/k-skill](https://github.com/NomaDamas/k-skill/tree/4e3bb066c8bce18d88e414d8606b8b24077e172d) at `4e3bb066c8bce18d88e414d8606b8b24077e172d` |
| Files read | `docs/features/express-bus-booking.md`; in `express-bus-booking/`: `instruction.md`, `references/DISCLAIMER.md`, `references/kobus-http-flow.md` and `scripts/kobus_express_booking.py` |
| Dependencies and versions | Python's standard library. The guide starts it through `npx -y @nomadamas/k-skill@0`, which takes the newest 0.x release. |
| Licence, and parts under another licence | MIT. It does not use the AGPL-3.0-only proxy. |
| Change history | Not reviewed: the action stays off for the reasons below. |
| What LINA reuses | Nothing. |
| Official data source | `www.kobus.co.kr`, through the addresses its web pages call. No published API or file was found in the guide. |
| Upstream's own limit on use | Its [disclaimer](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/express-bus-booking/references/DISCLAIMER.md) keeps automated reading to personal lookups with as few requests as possible, and rules out bulk crawling, a separate database, resale, redistribution and getting around access controls. LINA reuses no part of the skill, and this grants nothing for KOBUS's data. |
| Terms of the data and permitted use | **Unconfirmed.** KOBUS's terms were not reviewed. |

## Data and control

| Question | Finding |
| --- | --- |
| Recipients and the fields each receives | `www.kobus.co.kr`: terminals, date and time range for the lookup; the chosen departure, seat, passenger count and fare for the hold. |
| Proxy | None. |
| Personal data, retention and masking | A session cookie and the route. The hold writes its identifiers, a checkout page and the cancel fields to files, unmasked. |
| Authentication | None up to the payment page. |
| Cost | None for the lookup. The hold leads to a payment page. |
| Approval | A hold changes something for other people and needs the person's yes each time. The script takes one with a flag, `--hold-first-seat` or `--hold-seat`. |
| Behaviour on failure | A hold that is not released stays until the service drops it. The script has no release step and only writes the fields for one. |
| Behaviour when access is revoked | Not built. There is no kit, so nothing is sent. |

## Guide compared with the real procedure

| Step | Address | Kind |
| --- | --- | --- |
| Terminals and routes | `/mrs/readRotLinInf.ajax` | Lookup |
| Departures | `/mrs/alcnSrch.do` | Lookup |
| Seats and fare | `/mrs/satschc.do` | Lookup, on the way to a hold |
| Hold a seat | `/mrs/setPcpy.ajax` | **Change** |
| Payment page with the hold | `/mrs/stplcfmpym.do` | **Change** |
| Release the hold | `/mrs/cancPcpy.ajax` | **Change** |

The script's lookup gives the time, class and remaining seats, and no fare: the fare appears only at the seat step. Comparing fares therefore goes one step before a hold for each departure.

## Tests and real data

NOT RUN. No reader was written and no request was sent.

## Open questions

1. Do KOBUS's terms allow an automated lookup of departures?
2. Is a comparison without fares useful, or must the seat step be allowed? If it is, the three addresses that change something have to be unreachable from the lookup, and a controlled receiver has to show zero calls to them.
