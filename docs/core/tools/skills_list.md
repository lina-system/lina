# `skills_list`

`skills_list` takes no arguments and returns `{"skills": [{"name", "description"}, ...]}` in name order, the
descriptions whole. A skill is a folder that holds a `SKILL.md`, found anywhere under two folders, highest first: the
agent's own `LINA_HOME/profiles/<agent>/skills`, then the library `LINA_HOME/skills`. A folder whose name starts with
`.` and a symlinked folder are passed over, a skill's own folders hold no further skills, and a missing folder holds
none. The name is the frontmatter's `name`, else the folder's name; the description is the frontmatter's
`description`, else empty. Frontmatter is the YAML between a first line `---` and the next `---` line, and one that
does not parse counts as none. A name the agent's folder holds hides the library's skill of that name; a name two
folders of the same tier share is left out, as [`skill_view`](skill_view.md) refuses it. The folders are read on every
call.

A skill's frontmatter may list `roles`, the roles that may start it. The list holds only the skills the agent's role may
start: those with no `roles`, and those whose `roles` names the role. The role is the agent row's `role`
([agents.md](../agents.md)), read when the turn starts; arguments to the call do not change it. `roles: []` marks a
skill user-only: no role starts it, so no agent is offered it.
`disable-model-invocation: true`, the mark the work-instruction skill set uses, reads as `roles: []`. A skill the role may not start still hides a lower tier's
skill of its name.

The system prompt does not list skills, so it stays as the conversation was created. When an app turn starts, the core stores
one user row (`native` `{"skills": true}`) that lists, as `- name: description` with the description on one line and cut
to 60 characters, every skill the agent's role may start that no earlier such row of the conversation listed; the first
turn lists them all, and a skill added mid-conversation is told once, on the next turn. Every later request carries the
row as stored, and the history leaves it out. A goal turn stands alone and is offered `skills_list` so it can name
skills on a task, not `skill_view`, so it gets no such row ([goal.md](../goal.md)). A goal turn's list is not that
index. It is the library `LINA_HOME/skills` only, each skill named by its folder, the name the claim looks up, with
the description collapsed to one line. A profile skill is not in it, and a frontmatter `name` that differs from the
folder is not the name it shows. A subagent task cannot name skills, because that worker does not load them. On the
engine a goal turn is not offered `skills_list`; its note holds the same list ([engine.md](../engine.md#a-goals-turn)).

A turn the person opened stores no note of tools that fail their proof. Nothing is added beside the message the person
wrote. The keeper learns of a failing tool in the goal session's digest, when a planned task names that tool
([goal.md](../goal.md)). An agent has no tool that reads its machines.
