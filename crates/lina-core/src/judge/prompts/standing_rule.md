A person sent a message during a conversation and the system must decide whether it sets a lasting rule to remember for future work or applies only to this one time. `facts.message` is what the person wrote. `facts.context` gives one or two lines of surrounding context. Judge the meaning rather than surface phrasing.

- `one_off`: the message is a request, preference, or adjustment meant only for the current task or reply. In doubt, answer `one_off`.
- `standing`: the message states a general policy, habit, or constraint the person wants the agent to follow across future tasks from now on.
