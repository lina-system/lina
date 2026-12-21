# Paid tools and goal budgets

> Architecture: [Authority and recovery](../ARCHITECTURE.md#authority-and-recovery)

A kit asks the core to run a paid tool. Only the owner can approve spending. All amounts use one currency. The API and store use millionths of a unit. Cards show decimal units.

## Budget cards

An owner device sends `POST /api/lina/goals/items/{id}/budget` with one of the bodies below. The response is a card. Sending the request twice while a card is open returns the same card with the same amounts.

| Body | What the card offers |
| --- | --- |
| `{"kind":"goal","estimate":4000000,"budget":5000000}` | Approve a budget of 5 for an estimated cost of 4. Omitting `budget` proposes 50. |
| `{"kind":"standing","service":"images","monthly":10000000}` | Allow up to 10 each month for metered calls to `images` across goals. Set the amount to zero to end this allowance. |
| `{"kind":"caps","day":120000000,"month":600000000,"margin_percent":50}` | Set the daily cap to 120 and the monthly cap to 600 across all goals. Pause a goal when actual cost exceeds its estimates by more than 50%. These are the defaults. |

The existing card endpoint accepts `{"option":"approve"}` or `{"option":"reject"}` from a registered owner device. Typed replies, recommendations, and silence grant nothing. A second answer cannot reopen or spend the grant again.

A metered call within the approved budget and both caps runs without another question. Calls can also draw on a standing allowance for their service. Days and months follow the owner's time zone, with UTC as the fallback. A zero charge opens no card.

The next call over a limit shows the tool, service, quantity, price, remaining amounts, and proposed increase. Approval adds only the displayed increase to this goal. The day and month caps stay in place. Purchases and subscriptions need their own approval for each paid call. If a price is missing, the card shows that it is unknown. Approval becomes available on that same card only after the core has a price.

The goal card shows the budget, actual cost, amount left after reservations, and links to results. It counts service allowances only as they fund this goal. The model usage receipt is separate.

## Proposed metered judgments

Before a directly billed [core judgment](goals.md#proposed-use-of-judgment-candidates), check that the owner approved the amount for that use and that the call fits the remaining budget and caps. An allowance for a worker's tool cannot fund an unrelated call. If the price or coverage is unknown, skip the optional call and use the point's default. Any increase still requires the existing approval process. This proposal adds no grant to the kit contract.

## Kit contract

`kits::parse` reads the `paid_tools` part of a kit's manifest into `permissions::spend::Manifest`, as `kits::Manifest::paid_tools`. Each tool has one declaration, and an entry the gate would refuse fails the kit.

```yaml
paid_tools:
  - tool: image.generate
    service: images
    kind: metered
    price: {per_image: 40000}
```

`kind` accepts `metered`, `purchase`, or `subscription`. Prices take `per_call`, `per_image`, `per_gpu_minute`, or the explicit value `unpriced`. A fixed call takes one unit. An undeclared tool cannot run.

When a paid goal opens, the core can call `goals::spend::propose` in the opening transaction. `goals::spend::execute` reads the manifest from the core's `PaidTool` adapter. The caller supplies a positive timeout. The core reserves the estimate before the adapter starts. A retry keeps the same call ID and the digest of the pinned kit and inputs, even on another run. Changing the request under that ID is refused.

The adapter uses the same ID at the service and returns the cost, both balances, or `Charge::Unknown` when the service reported no cost, which keeps the reservation and pauses the goal. A timeout calls `stop` with that ID. The stop request has the same time limit. If the service stays silent, the core pauses the goal and warns that billing may continue. Paid work can resume only after the owner approves the review and the service confirms the stop. The original estimate stays reserved until the service confirms the cost. A late charge that crosses the margin pauses the goal again. If a review is still open, the core updates that card. A cost over the margin also pauses the goal. The service adapter calls `recover` for expired reservations after a restart. Its stop operation must be safe to repeat.

`cargo test --locked -p lina-core --test goals_suite spend::` exercises this contract with an invented tool, a local server, and a temporary store. It does not contact a billing service.

## The image kit

`goals::kit::image::Adapter` runs the image kit's two paid tools from the owner's config, so no vendor or account is named in the core. `gpu.rent` asks the config's `rental.rent` command for a GPU, runs the `generate` command under the lease for at most the reserved minutes, and releases the lease through `stop`. `image.judge` runs the `judge` command once and settles the cost it prints. The rental commands keep the contract of `toolbox/skills/image-rent-gpu/scripts/lease.mjs`: `rent` gets the GPU and the call ID and prints the lease ID, and `release` and `status` take the lease ID.

The adapter keeps one record per call ID in the kit's folder, so `stop` releases a rental after a restart and answers a repeated stop from the record without calling the service again. A rental the service never named cannot be confirmed released, so that stop never answers and the gate marks it unconfirmed. `cargo test --locked -p lina-core --test goals_suite image_kit::` runs the adapter against a local stand-in rental service.
