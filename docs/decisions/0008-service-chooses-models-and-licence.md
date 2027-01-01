# LINA 0008. The service chooses the models, and LINA keeps its own licence

**Accepted, partly built** · 2027-01-01 · [Decision index](README.md) · [Licence guide](../licenses.md)

## The choice

Someone spends a week on a grant application with LINA. On Wednesday they connect their own subscription. Should the second half come from another model? And may a company take the code of LINA and sell it as a service?

**The service fixes the models.** LINA offers a normal and a fast route. A subscription changes the account that pays and nothing else. Settings offer no model choice, and answers and usage pages do not name the model. The core decides the model and the account for each call, and Rhea only carries it. The one choice a person makes is [where the record of their day is processed](0005-person-starts-capture.md).

**LINA is under the [Sustainable Use License 1.0](../../LICENSE).** You may use and change it for your own business or personal use. You may not sell it or offer it as a service.

**Psyche is under AGPL-3.0-only or a commercial licence** ([Psyche 0009](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0009-agpl-dual-license-and-cla.md)). The two licences meet at one place: only `lina-psyche-bridge` links Psyche's packages, and none of Psyche's code is copied into LINA.

## Alternatives

**Let people choose a model.** An expert could match a model to a task. LINA's instructions and checks would have to work with every choice.

**Accept a model the person supplies.** It could cost less. The service would answer for quality it has never tested. This is closed for now.

**Put LINA under Psyche's licence.** There would be one text to read. LINA would give up the limit on selling it as a service.

## Consequences

The core records the model behind every call, so that a fault can be traced. Usage counts retries once, and an amount the provider does not report is unknown, never zero. When an account reaches its limit, work continues on another account the person has allowed, without repeating finished acts.

The two routes and connecting a subscription are not built. Before release, someone must check which connections each provider permits for business use. Whether the licence allows an app store is [open](https://github.com/lina-system/lina/issues/510).

A later change must not bring a model choice back into the app, must not link Psyche outside the bridge, and must keep licence notices with copied code.
