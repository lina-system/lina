### Added

- When World is on and a judge model is set, an agent's reply in conversation is checked before you get it, unless the agent used a tool for it. A reply that is cruel or shows a feeling the agent does not hold is not sent. Neither is one the judge model does not check in time. What such a reply was to answer comes up again with your next message. The conversation can also carry an agent's mood and affection for you, but nothing records them yet, so every agent still stands neutral toward you (lina#179)
- While World is on, the relationship line in the chat's right panel is a sentence the agent writes from what it remembers of you and it together. It goes when that memory changes or you have it forgotten, until the agent writes a new one (lina#179)
- When World is on and a judge model is set, an agent that says it will say more goes on at once instead of leaving you waiting (lina#179)
- `PATCH /api/lina/settings/models/uses` accepts `judge`, the model that checks these replies (lina#179)
- An agent's persona now also says whether it minds when a message it sent you first gets no answer. An agent that minds can grow a little distant after several such silences, and any other stays as it is. Nothing records these silences yet (lina#179)
- Tell an agent to feel things more strongly, and its moods start one step stronger; tell it to take things more mildly, and they start no stronger than you allow. Nothing starts a mood yet (lina#179)

### Changed

- What an agent came to feel about you stays when you correct a message or have it forgotten. Only the words quoted from a forgotten message go (lina#179)
- The core keeps one more store connection for the work on what agents feel, besides the one for the quota samples (lina#2598). An installation that sets `--store-pool` needs at least the engine limit plus 15, or plus 16 with `--forge-sync`, and is refused at start below that; the default already is enough (lina#179)
