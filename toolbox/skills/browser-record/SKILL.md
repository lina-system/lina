---
name: browser-record
disable-model-invocation: true
description: "The browser kit's mechanical check: from the record of a run's reads, choices and changes, a choice rests on a complete list, a fallback on a complete list with nothing that fits, and a change was sent once and has a receipt read afterwards."
---
Check the record of a browser or desktop run without opening a page: the same file gives the same result, so the core can rerun it.

## record.json

One JSON object in the result folder with these three keys. An empty list says there was none, but `reads` holds at least one entry.

- `reads`: what was read. Each is `{id, at, page, saw}`. `id` is a name used once: 1 to 64 ASCII letters, digits, `.`, `_` and `-`, starting with a letter or digit. `at` is the time as `YYYY-MM-DDTHH:MM:SS` with an offset (`Z` or `+09:00`) and optional fractional seconds. `page` is the `http` or `https` address, without its query when that holds anything private, or `app:<name>` for a desktop app. `saw` is the text or value read there.
- `choices`: each is `{want, total, items, chosen, fallback}`. `want` is what the task asked for. `total` is how many items the list says it has, or `null` when it does not say. `items` holds every item seen, each `{name, fits, read}` with `read` the id of the read that decided `fits`. Each `name` stands once: when two items share one, add what tells them apart, such as `Blue (row 2)`. `chosen` is the name of an item, or `null`. `fallback` is what was taken instead as the task allows, or `null`.
- `changes`: each is `{what, to, at, sent, receipt}`. `to` is the page or app it went to, in the form of `page`. `at` is when it was sent. `sent` is how many times. `receipt` is the id of the read that shows the outcome, or `null` when none was found.

No other key is allowed.

```json
{"reads": [{"id": "list", "at": "2026-12-15T10:00:00+09:00", "page": "https://shop.example/mugs", "saw": "2 mugs"},
           {"id": "blue", "at": "2026-12-15T10:00:20+09:00", "page": "https://shop.example/mugs/1", "saw": "Blue, 14.00, in stock"},
           {"id": "gray", "at": "2026-12-15T10:00:40+09:00", "page": "https://shop.example/mugs/2", "saw": "Sold out"},
           {"id": "order", "at": "2026-12-15T10:02:00+09:00", "page": "https://shop.example/orders", "saw": "A-17, Blue"}],
 "choices": [{"want": "a mug in stock", "total": 2, "chosen": "Blue", "fallback": null,
              "items": [{"name": "Blue", "fits": true, "read": "blue"}, {"name": "Gray", "fits": false, "read": "gray"}]}],
 "changes": [{"what": "order one Blue", "to": "https://shop.example/orders", "at": "2026-12-15T10:01:30+09:00", "sent": 1, "receipt": "order"}]}
```

## Workflow

1. Add each read, choice and change as it happens. Put no password, code or card number in the record: name what was read.
2. From the result folder, run `node <skills>/browser-record/scripts/check.mjs`. It takes no arguments, reads `record.json` there and prints one JSON result.
3. Exit `0` with `passed`: every choice is settled and every change has its receipt. Exit `1` with `failed`: `reasons` names each choice and change that does not hold. Report it, never edit the record to pass. Exit `2` with `invalid`: fix each listed problem and rerun.

## Rules

- A list is complete when `total` is the number of `items`. Without that, a choice stays `unresolved`, and an item or a fallback taken all the same fails.
- A fallback holds only when the complete list has no item that fits.
- A change sent more than once fails, also when the site shows one result. A receipt read before the change was sent is not one.
- The check holds the record to these rules. It opens no page, so it does not show that a page said what `saw` holds.
- The script reads only `record.json`. Name it under `artifacts`.
