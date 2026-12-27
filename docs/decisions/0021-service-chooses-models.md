# 0021. The service fixes the models and a subscription changes only who pays

**Accepted** · [Decision index](README.md) · [Agent runtime](../ARCHITECTURE.md#agent-runtime-icarus)

## The choice

Someone spends a week on a grant application with LINA. On Wednesday they connect their own subscription. If that also let them pick a model, the second half could read differently from the first. They would have to work out whether the model, the instructions or their notes caused it.

The service decides which models LINA uses. It offers two fixed routes, a normal one and a fast one. Connecting a subscription changes the account that pays for the work. Settings offer no model choice, and answers, work records and usage pages do not name the model. LINA does not announce a model change. An open conversation uses the new model from the next message.

## Alternatives

**Let people choose a model in settings.** An expert could match a model to a task or leave a bad one quickly. LINA's instructions and checks would then have to work with every choice, and most people would have little basis for choosing.

**Accept a model the person runs or supplies.** This could cost less and keep text on their own machine. The service would have to answer for quality it has never tested. This option is closed for now and may be reconsidered.

**Show the model on request.** It could help explain a strange answer. An internal record serves that purpose without asking the person to interpret model names.

## Consequences

The core must record the model behind every call so that a fault can be traced. Usage must count retries and delegated work once. An amount the provider does not report is unknown, never zero.

When an account reaches its limit, work should continue on another account of the same provider that the person has allowed. It must not [repeat finished acts](0015-check-before-retry.md). Today a worker run [waits for the limit to reset](../core/goals.md#runs-at-a-usage-limit).

The web app has no page for choosing a model. The API still lets an owner device [set models](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/model-uses.md#change-the-goal-entry) for agents, goals, reply checks and subagents. A later change must not bring that choice back into the app.

The two routes are not in the code yet. Connecting a subscription is planned for 0.2.0 and is not built either. The runtime [has no provider sign-in](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#process-isolation-and-lina-entry) and reaches models only through the gateway. Before release, someone must check which connections each provider permits for business use. Whether a person can switch routes is undecided.

The day record is the one exception. There the person chooses [where processing happens](0022-external-processing-is-a-choice.md).
