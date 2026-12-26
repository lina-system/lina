# catalog

What the runtime knows about models: bundled data, provider discovery, and the KDL rules that decide how each model is called. The [README](README.md) lists the modules. The [rules README](src/compat/rules/README.md) is the grammar: read it before you edit a `.kdl` file. Shared rules are in [agent-runtime/AGENTS.md](../../AGENTS.md).

## Structure

| Folder | Holds |
| --- | --- |
| `src/compat/rules/` | KDL sources: identity, model lines, hosts, runtime behaviour, keys |
| `src/compat/` | The engine that reads the compiled rules |
| `src/identity/` | Model id helpers, references and dialect choice. Tokenizer choice is in `src/model-tokenizer.ts` |
| `src/provider-models/` | Provider descriptors and mapping of their model lists |
| `src/discovery/` | Reading model lists from running endpoints |
| `src/wire/` | Headers and wire details of single providers |
| `scripts/` | The KDL compiler and the generators |

## Where to look

| Task | Path |
| --- | --- |
| Which class, family or revision a model id is | `src/compat/rules/taxonomy/` |
| A trait of a model line, wherever it is hosted | `src/compat/rules/classes/` |
| A trait of one host, its default model, its env keys | `src/compat/rules/providers/` |
| Routes, limits, excluded models, price peers | `src/compat/rules/runtime/behavior.kdl` |
| Build a `Model` | `src/build.ts` (`buildModel`) |
| Classify an id, resolve its policy | `src/compat/taxonomy.ts`, `src/compat/resolve.ts` |
| Add a directive or axis to the grammar | `scripts/compat-compiler/`, `src/compat/axes.ts`, `src/compat/types.ts` |
| Corrections applied when models are generated | `scripts/generated-policies.ts` |
| Host detection from a base URL | `src/hosts.ts` |

## Conventions

- **Policy about a model or provider is KDL,** compiled into `src/compat/rules.json` and read through `resolveModelPolicy` or `buildModel`. TypeScript may branch on identity only through the facts `classifyModel()` returns.
- **`buildModel` is the only constructor of a `Model`.** It resolves policy once. Request code reads the fields and never parses ids or detects hosts again.
- **Put a rule where it is true.** A trait of the model line goes in `src/compat/rules/classes/`, a trait of the host in `src/compat/rules/providers/`. Keep the comments that say where a rule or exception comes from.
- **Order never breaks a tie.** Two rules of equal rank that set the same field are an error, whatever file or line they are in. Settle an intended overlap with `priority`.
- **Commit `src/compat/rules.json` with its `.kdl` change.** No test or CI step compares the two, so a forgotten `gen:compat` passes unnoticed.
- **Say in the pull request what changed.** `agent-runtime/.gitattributes` marks the three generated JSON files (`src/models.json`, `src/bundled-references.json`, `src/compat/rules.json`) as binary, so review shows no diff.
- **Unregistered providers.** Those in `src/compat/unregistered-providers.ts` need a subscription sign-in or posing as another vendor's client. Their data stays, but no key, login or discovery reaches them.

## Anti-patterns

- **Editing one of the three generated JSON files by hand.** `gen:models` writes `src/models.json` and `src/bundled-references.json`, `gen:compat` writes `src/compat/rules.json`. `test/compat-parity.test.ts` fails when a bundled row differs from what the rules give.
- **Name checks in TypeScript** (`id.includes("claude")`, patterns, per-model tables). They miss renamed and re-hosted models, which the taxonomy handles.
- **Bundling models of a local server.** It would ship one developer's endpoints. `agent-runtime/packages/ai/test/models-json-no-local-endpoints.test.ts` fails; `DISCOVERY_ONLY_PROVIDERS` in `scripts/generate-models.ts` lists such providers.
- **Running `gen:models` for a rule change.** It reads provider lists from the network and can change many rows. For a rule change run `gen:compat`, and regenerate only the provider whose rows `compat-parity` names.
- **Running `gen:proto`.** It fails: not all of its `.proto` inputs are in the repository. `src/discovery/cursor-models.proto` is.

## Commands

From this folder (`gen:compat` and `gen:models` also run from `agent-runtime/`):

```sh
bun run gen:compat                            # KDL to rules.json, no network
bun run gen:models --provider <id>            # one provider's rows, uses the network
bun test test/compat-parity.test.ts test/compat-conformance.test.ts \
         test/compat-taxonomy.test.ts test/compat-cascade.test.ts
```
