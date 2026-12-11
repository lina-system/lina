# LINA Architecture

The manifesto says what LINA promises. This document sets up the frame that keeps those promises.

All code, comments, docs, issues and the roadmap follow this frame. When the code differs from this document, the code is fixed. Like the manifesto, this document changes only with the approval of the owner, the person LINA belongs to.

## Eight rules

1. **Thinking in the engine, data and computation in the core.** The core (`lina-core`) is the central program that holds memory and rules and is always running. The engine (`lina-engine`) is the executing program that calls models to think and uses its hands. Only the core decides what goes where in storage, which holds records and files. Only the actual data of large files travels directly, at an address the core issued. Every call that asks a model to judge or to write is made by the engine. However, embedding, which turns text into numbers to build the storage index, is a computation of the memory domain, so the core does it itself. A domain is a unit the core is divided into by role. Whichever side makes it, every model call lands in the same ledger.
2. **There is one engine.** A conversation with a person, a goal that plans work, a subagent that takes on a small part of the work, and a LINA worker, a separate run that takes on long work, are all the same `lina-engine`. A different session, the unit in which the engine is opened once to work, does not mean a new engine. Only the bundle differs: the prompt, tools and permissions the core hands over when it opens the engine.
3. **Rules make the protective judgments.** What to ask about and what to do right away is decided in one place, the core's permission rules. It is not left to the prompt or to a model's judgment. The owner's approval is needed for three things only, called the floor. The floor is anything that costs money; anything that reaches people or services outside the owner's devices, such as email and messages, public posts and orders; and anything a backup cannot undo. At the floor the core asks again right before acting, even when an earlier instruction allowed it in advance, and nothing learned takes an item off the floor. No answer is not permission. A card that asks for approval accepts only an answer the person clearly left on that card. An unrelated remark is not an answer.
4. **The core judges the end.** The core itself checks whether work is finished against the completion condition written in the goal. A model saying "done" is not evidence.
5. **Every module is LINA's.** Code brought in from outside becomes LINA's code the moment it comes in, and is changed to fit LINA. Following the original is not a goal. The only outside service LINA needs in order to run is the model gateway, which connects many models. The models sit behind the gateway and can be swapped at any time. Memory stays as it is in the core's storage.
6. **One thing in one place.** The same thing is not kept in two places. Skills, the procedure documents LINA follows when it works, live only in `library/skills/`. The tools of the agents that develop this repository are not LINA skills, so they are kept apart.
7. **The core holds the text that goes to the model.** Each time, the core sends the same text in the same order at the front as the time before, and puts changing information at the very end. That keeps the model side's cache matching, so even a long conversation continues cheaply and quickly. A model cannot write its own prompt. Text that goes back into the next call, such as a persona that holds an agent's character and way of speaking, or rules, keeps only what a person said, word for word.
8. **Only words a person wrote are instructions.** Text the owner did not write directly, such as forwarded text, pasted text, web pages and tool output, is marked line by line by the core and passed on as data only. Keeping any sentence in that data from acting as an instruction is the job of code, not of the prompt.

## Two layers

LINA is seen in two layers. The **runtime layer** shows which program runs on which device. The **domain layer** shows what each of the five domains, split by role inside the core, takes care of.

### Runtime layer

```mermaid
flowchart TB
  owner(["Owner"])
  subgraph devices["The owner's devices"]
    direction LR
    clients["Clients<br/>web · desktop · mobile<br/>glasses · Telegram"]
    helper["Helper · LINA Helper<br/>holds screen permissions on the Mac"]
  end
  owner --> clients

  subgraph server["LINA server · lina-server"]
    core["Core · lina-core<br/>data · rules · permissions<br/>versions · placement"]
    library[("Library<br/>certified workflows")]
    engine["Engine · lina-engine<br/>one process per session"]
    subgraph storage["Storage · lina-core decides what goes where"]
      direction TB
      db[("Database<br/>tables · vector index")]
      forge[("Forge · Desk<br/>Git version history")]
      large[("Large-file store<br/>optional")]
    end
  end

  nodes["Node · lina-node<br/>runs on each work device<br/>and runs workers there"]
  gateway["Model gateway<br/>the only outside dependency"]

  clients -- "one core API" --> core
  helper -- "screen control through<br/>the permissions domain" --- core
  library -.-> core
  core --> storage
  core <-- "bundle · results" --> engine
  core <-- "work runs" --> nodes
  engine --> gateway
  nodes --> gateway
  core -. "embeddings" .-> gateway
```

| Name | What it does |
|---|---|
| Clients | The LINA web app, the LINA desktop app, the LINA mobile app, glasses and Telegram. They are the windows a person looks and talks through |
| LINA server (`lina-server`) | The package that installs the core, the engine, the library, storage and the web app in one go. The server device can run a node as well |
| Core (`lina-core`) | Remembers and guards. It never stops and is always running |
| Engine (`lina-engine`) | Thinks and uses its hands. It starts as one process per session and keeps no state of its own. It exchanges data only with the core |
| Library | Keeps certified workflows, the working procedures settled after review and checks, in one place. The engine does not read them from disk; when the core opens a session, it hands over only as much as is needed |
| Storage | Split into three: the database, which holds conversations, memory and goals; the forge (the Desk), which keeps decisions and results as Git versions; and the large-file store, attached by choice. Large files sit in the large-file store at hash addresses, and the forge and the database keep only those addresses. Only the core decides what goes where. When workers and apps upload and download large files, they use only short-lived addresses the core issues |
| Node (`lina-node`) | The work device and the program that runs on it go by the same name. One runs on each device, tells the core its open spots and fetches work |
| LINA worker | A run in one spot of a node that runs the engine loaded with a worker bundle. It is neither a device nor a program, and it opens and closes with each piece of work |
| Helper (`LINA Helper`) | A separately signed app that holds the permissions to see and click the screen of the Mac it is installed on. It connects to the core directly |
| Model gateway | The path every model call of the engine and every embedding call of the core goes out through. It is the only outside dependency LINA relies on |

"Engine" means `lina-engine` and nothing else.

**Clients are windows.** Every client talks only through the one core API. Data and rules live only in the core, and a client only shows them and takes input. A conversation started on any client continues as it is on any other. The only thing kept on a device is a copy for showing the screen quickly. Clients do not operate the device directly.

**Instructions and approvals are accepted only from devices the owner registered.** The core accepts as instructions and card answers only requests that come from devices the owner registered personally. A device key a node uses to authenticate, or a message that came in from an outside channel, does not get the owner's authority.

**Clients, the helper and nodes are separate.** For each device you choose which of the three to put on it. A device a person uses gets a client and the helper, a work device gets a node, and a work Mac that has to use the screen also gets the helper.

**LINA's work runs on nodes.** It does not run directly on the devices people use; only the results finished on a node are handed to those devices.

**Only the helper touches the screen.** The permissions to see and click the screen belong to the helper alone. When the engine wants to use the screen, the request goes through the core's permissions domain to the helper on that device. When a person takes the keyboard or the mouse, the helper lets go at once.

**Memory and results can be restored.** The core backs up the database and the forge together. After a restore, the core itself checks that the addresses and the files across the database, the forge and the large-file store match. When to back up and where to keep the backups is set per install in configuration.

#### Nodes and workers

```mermaid
flowchart LR
  subgraph own["The owner's Mac · not a node"]
    direction TB
    app["LINA app"]
    h3["LINA Helper"]
  end

  core["Core · lina-core<br/>picks the smallest free slot that fits<br/>and sets the version for each run"]

  subgraph lin["Linux node · container slots of fixed sizes"]
    direction LR
    r1["lina-node"] --> s1["small slot"] & l1["large slot"] & g1["GPU slot"]
  end
  subgraph mac["Mac node · uses the whole device"]
    direction LR
    r2["lina-node"] --> q2["queued by load<br/>work that only a Mac can do"]
  end

  app -- "core API" --> core
  h3 -- "screen and clicks<br/>only through the permissions domain" --- core
  core <-- "free slots · work assignment" --> r1
  core <-- "spare capacity · work assignment" --> r2
```

**A node is a work device.** On each device one `lina-node` runs, offers its open spots to the core and fetches work. The node always opens the connection to the core; the core never reaches into a node. When a new device joins, the node measures the device's resources and proposes a way to allocate them, and once a person confirms it, that becomes the node's way.

**There are two ways to allocate resources.**

- **Split into slots.** A Linux node is split into slots, independent container workspaces of fixed sizes. The kinds of slot size are the same on every node, and the device's own share is set aside first. Each slot has resource caps, and when work goes over them, only that work ends.
- **Use the whole device.** A Mac node is not split into slots, because builds and apps that only work on a Mac need the device's environment as it is. Large work uses the whole device, and small work is queued in turn, watching the load.

**The core decides placement.** For each piece of work it sets the size needed and places the work in the smallest free slot of at least that size. Work that needs a Mac goes to a Mac node's queue.

**A worker has one way out.** All of a worker's traffic goes through the node's gate. The ways to read and receive from outside, such as search, web pages, code repositories, packages, models and work materials, are open. The ways to send out open only to the core, the model gateway, and the places written in advance in the work kit of that work, which groups skills, scripts, checks and small tools. Before data goes to a place never seen before, the permissions domain asks first.

**The core keeps versions in line.** Nodes fetch the engine and the tools in advance. The work kit travels as data the core hands over when it opens a session. For each piece of work the core records the versions of the engine, the work kit and the node, and work that has started finishes on those versions. When the server is updated, nodes fetch the new release in advance, and only nodes that have the new version take new work. A node that is working finishes the work it holds without cutting it off, and then switches. However many devices there are, the same work always runs on the same engine and the same work kit.

### Domain layer

```mermaid
block-beta
  columns 5
  db[("Storage · database, forge, large-file store · lina-core decides")]:5
  core["Core · lina-core · holds every table and rule"]:5
  talk["Talk\nturns, sessions,\ninterruptions, compression"]
  goals["Goals\ngoals, tasks, runs,\nverification, to-dos"]
  memory["Memory\ngathering and refining,\nbriefings, search, learning"]
  world["World\naffection, mood, tastes,\ninner thoughts, feed"]
  perms["Permissions\napprovals, proxy judgment,\npolicy, secrets"]
  space:5
  jturn["Conversation turns"]
  jgoal["Goal turns,\nsubagent and worker runs"]
  jrefine["Memory refining\njobs"]
  jinner["Inner-thought\njobs"]
  jask["Every risky call asks\nthe permissions domain first"]
  engine["Engine · lina-engine · every model call"]:5
  talk --> jturn
  goals --> jgoal
  memory --> jrefine
  world --> jinner
  jask --> perms
```

| Domain | What it owns |
|---|---|
| **Talk** | Turns, sessions, interruptions, compression |
| **Goals** | Goals, tasks, runs, verification, to-dos |
| **Memory** | Gathering and refining, briefings, search, learning |
| **World** | Affection, mood, tastes, inner thoughts, feed |
| **Permissions** | Approvals, proxy judgment, policy, secrets |

A domain is not a separately running program. Inside the core each domain has its own data tables and rules, and sends down to the engine, as engine jobs, only the work that needs a model's thinking. Every risky call of the engine, whichever domain's work it is, must first ask the permissions domain.

**The permissions domain judges on the owner's behalf.** Decisions outside the floor, the acts that need the owner's approval, are made by proxy judgment, following the decisions and the records of fact the owner has left, and go ahead at once. The ground of a judgment is those records, not a model's hunch. Before asking, it looks in the records first, and when the records already hold the answer, it does not ask. Each decision it makes is kept as one line so it can be traced and undone, but it is not sent to the owner. The owner looks at results, not at each decision, and the corrections and refusals the owner leaves after seeing the results become the records for the next judgment.

**Refined memories and facts always point to their source.** The core keeps the sources gathered from conversations and from outside, with secrets masked, and links each fact the memory domain refines to its source. When the owner deletes or corrects a source, the memories and grounds of judgment drawn from it are withdrawn with it.

**Agents ask only when they must.** They ask only when an instruction can be read two ways that lead to very different results and no grounds can choose between them, or when the owner asked to be asked. Otherwise they go ahead with the most plausible reading and record what they assumed. Something answered once is kept on record and not asked again.

**Secrets stay in the core and out of the model's sight.** Keys and tokens are managed by the permissions domain. They are handed only to approved run environments, and are masked in every text that goes to a model and in every stored record.

**Many agents, one mind.** Each agent has its own name, voice and relationship with a person, and that difference lives only in the world domain and in the persona in the bundle. The engine they use and the rules they follow are all the same. Memory is one and shared, but what only one agent should know is kept apart in that agent's scope.

Code folders, database schemas, database accounts and docs all use the five domain names as they are: `talk`, `goals`, `memory`, `world`, `permissions`.

## Sessions

When the core opens the engine, it hands over a bundle. Which bundle the engine receives decides the kind of session.

| Kind | Conversation | Goal | Worker |
|---|---|---|---|
| What it does | Talks with a person and hands long work to a goal | Plans work, sends out runs and checks them | Carries out long work such as coding, research and making things |
| Hands | Uses only short tools | Uses only read tools | Uses its hands inside its own spot on the node (a slot or the Mac) |
| Record | The core stores it line by line | The core stores it line by line | Uploads result files and a completion report |

- A **conversation session** does not do long work itself.
- A **goal session** is woken by the core under set rules. Each time it wakes, it does not read on from the earlier conversation; it makes the next move on top of a fresh summary of the goal's state.
- **A worker always hangs from a goal.** Work that needs a node or a work kit, however small, is opened as a goal with one task. So stopping, checking and cost records always gather in one place.
- **Goals and workers have caps on attempts and budget too.** When they go around in circles without progress or reach a cap, the core stops the run. Work that another agent should take on is handed to that agent's linked goal, and when the goal above stops, the goal it handed work to stops with it.
- A **subagent** is the same engine as the parent that called it. Its bundle can only be the parent's bundle narrowed in scope, never widened. The core sets the depth, the number and the budget, and a subagent too asks the permissions domain first before a risky call.
- **Work no person called for** is also opened by the core as engine jobs under its rules. Memory refining, inner-thought jobs and scheduled work belong here, and these runs follow the permission rules and budgets in the same way.

This is how one request becomes a verified result.

```mermaid
flowchart LR
  ask(["Owner<br/>'Fix the typo in the README'"])
  talk["1 · Conversation<br/>answers at once<br/>and opens a goal"]
  goal["2 · Goal<br/>task · fix the typo<br/>completion condition · tests pass"]
  work["3 · Worker<br/>works in a spot on a node<br/>and sends result files"]
  check{"4 · lina-core<br/>completion condition met?"}
  done(["Owner<br/>a result with evidence"])
  perm[["Permissions domain<br/>every risky call stops here first<br/>allow · block · ask the owner"]]

  ask --> talk --> goal --> work --> check
  check -- "yes" --> done
  check -- "no" --> goal
  talk -.-> perm
  goal -.-> perm
  work -.-> perm
```

## Library

The library holds only **certified workflows**. It holds only files that came in through an issue, a pull request, checks and review, and nothing in it is created or changed while LINA runs. What a conversation can choose and what a worker can load are certified ones only. The owner's personal settings, such as accounts, characters and thresholds, are kept outside the library as data.

| Layer | What it holds | When it is loaded |
|---|---|---|
| Base rules | The ground of speaking and working that every agent keeps | Every session |
| Conversation workflows | The order of thinking followed for each branch a conversation chose | Only on turns of that branch |
| Work kits | Worker bundles that group scripts, checks and small tools around a skill | Only for workers that use that work kit |

- Calls in a work kit that cost money are written into the work kit in advance, and go through the core when they run.
- The core itself runs a work kit's checks to judge the end, under rule 4. Results a machine confirmed and results a model judged are recorded apart.
- Work kits made by other people come in as plugins. The owner approves installing one, its version is pinned, and it runs only inside a slot of a node.
- Outside tool servers and plugins are attached by choice, and LINA runs without them. Responses from attached tools are passed on as data only, under rule 8, and the permissions domain holds the permission to call them and holds their secrets.

## How this document changes

This document is frozen in the same way as the manifesto. Changing it takes the owner's approval. Detailed rules, such as what is asked, data table names and wire format fields, slot sizes and storage products, belong to `docs/` and must not contradict this document. Where the implementation falls short of this document, an issue records it. This document never says "not yet".
