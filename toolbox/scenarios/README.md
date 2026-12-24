# Official scenarios

One YAML file per scenario, named by its ID, and `retired.txt` with the IDs that were removed. `lina-core` compiles
them in and refuses a file that breaks a rule below ([`scenarios.rs`](../../core/src/platform/assets/scenarios.rs)).
See [Scenario review](../README.md#scenario-review) for what a pull request that adds or changes one shows.

A definition says what a person gets, what a run asks for and what it may do. The procedure stays in the
[playbook](../workflows/) and the [kit](../kits/) it names. It holds no script, account, secret, schedule, approval or
run result, and an unknown field is refused.

`lina-core` knows a mail address, a phone number and an account number only by its shape, and some shapes pass. The
reviewer reads every text for them, and for real names and street addresses.

| Field | Holds |
| --- | --- |
| `id` | Lowercase words joined by `-`, the same as the file name. It stays when the name changes. |
| `version` | A whole number from 1, raised with every change of the file. |
| `category` | `travel`, `daily_life`, `shopping` or `work`, for browsing only. |
| `name`, `summary` | One line each, in `ko` and `en`. |
| `search_words` | At least one in `ko` and in `en`. |
| `inputs` | What a run asks for: `key`, `type`, `label`, `required` and the constraints of the type below. |
| `playbook` | `how` and optionally `what`, keys of [`index.yaml`](../workflows/index.yaml). |
| `kits` | Kinds of work with a folder in [`kits/`](../kits/). Empty when the conversation finishes the work. |
| `connections` | Services the person must have connected: `calendar`, `discord`, `mail`, `slack`. |
| `effects` | `reads` (`given_documents`, `public_web`), `changes_source`, `writes`, `delivers`, `charges`. The last three say exactly what the named kits declare. `changes_source` is `false` when no kit writes; when one does, the reviewer judges whether it changes what the person handed over. |
| `modes` | One or more of `once`, `recurring`, `conditional`. |
| `availability` | `status: runnable`, or `status: example_only` with a `reason`. |
| `steps` | `by` (`lina` or `person`) and `text`, one line each. |
| `result` | An invented example: `synthetic: true` and `text`. |
| `handoff` | Where the person takes over: `text`, and an official https `url` when there is one. |

| Input type | Constraints |
| --- | --- |
| `text` | `max_length` in characters, from 1 |
| `number` | `unit` (`krw`, `pieces`), `min`, `max`, each below 100000000: nine digits in a row read as an account number |
| `date`, `time_window` | none |
| `document` | `accepts` (`pasted_text`, `text_file`): a conversation reads no other file's content. All text in one message shares [4,000 characters](../../docs/core/talk.md), so a runnable entry that takes `pasted_text` says so in a step |

Any input may name another of its type in `differs_from`. No list names one value twice.

To remove a scenario, delete its file and add its ID to `retired.txt`. To bring one back, give it a new ID.
`scripts/ci/check_scenarios.py` compares IDs and versions with the base commit, and refuses a file in this folder that
is not `<id>.yaml`, `retired.txt` or this page.
