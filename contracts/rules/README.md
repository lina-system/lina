# The rules of a core

> **Unstable.** Names and forms may change until a second real core has been tried with these rules.

The crate `psyche-rules` holds two things and names no product:

- **The five duties of a core** (`src/duties.rs`). An engine is given a `Core` and asks it for everything else.
- **The form of a product's contract** (`src/contract.rs`) and its reader, `Contract::read`.

The rules are the same for every product and every core. An engine cannot ask which one runs. A product chooses settings
and adds its own content. When a setting is missing, it is added here for all products.

It depends on no other module (`contracts/module-graph.json`), so every engine may use it.

## The five duties

| Duty | What the core does |
| --- | --- |
| Define | Says who the agents and the person are, and who handles what |
| Provide | Hands a run the material it may read, the answer of a model and embeddings |
| Permit | Decides before each act whether it may happen. A permission counts only for the same act, and the person is asked before something is lost |
| Commit | Checks a result and keeps it. An engine only proposes |
| Stop | Ends a run. Nothing of it is committed afterwards |

Each duty is a trait without default bodies, so a core that leaves one out does not compile.
`tests/small_core.rs` is a small core in memory.

## A product's contract

A folder. [`example/`](example/) is a complete one to copy.

| File | Holds |
| --- | --- |
| `product.yaml` | `format`, `name`, `former_names`, `made_for` and `features` (`feelings`, `world`). The only file that must exist |
| `agents/<id>.yaml` | One agent: `name`, `specialty`, `voice`, `model`, `effort`, `timezone`, `color`, `domains` |
| `world.yaml` | `setting` and `places` |
| `texts/every-agent.md` | Instructions for every agent of the product |
| `texts/app-words.md` | One line: the words the product's screen uses for its places |
| `methods/skills/`, `methods/kits/`, `methods/scenarios/` | The product's own methods |

- A field, a file or a feature the reader does not know is an error. A missing optional file means the default.
- The folder is taken or refused as a whole, and the error names every file that is wrong. The method engine
  checks what is inside the folders of methods.
- A field that is written needs a value. A color needs quotes, because `#` begins a comment in YAML.
- An `<id>` has small letters, digits, `-` and `_`. The reader follows links in the folder.
- No field stands for a duty, so a contract cannot switch one off. One that tries is refused.
- `made_for` fits a running version with the same major and minor that is not older.

## Verification

- `cargo test --locked -p psyche-rules`
- `python3 scripts/ci/check_module_graph.py`
