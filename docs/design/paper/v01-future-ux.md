# Later drafts (V01)

[Paper drafts](README.md) · [Screens and gaps](screens-and-gap.md) · [Design map](../../DESIGN-MAP.md)

V01 draws seven desktop screens (1440 × 900) for behavior the app does not have yet. Each entry gives the layout, the behavior worth keeping and the card, decision and issues that own it. Milestones are those of 2026-12-28. The release that ships a behavior need not ship it as drawn.

| Draft | Main owner | Earliest milestone | In the web app |
| --- | --- | --- | --- |
| [V01.01](#v0101-리나의-아침) morning | `core/routine-stop`, `core/conversation-turns` | First release for the list of waiting decisions, Next for the morning report | Missing |
| [V01.02](#v0102-파급-정정-캔버스) correction canvas | `core/correction-and-forget` | First release | Missing |
| [V01.03](#v0103-안경-음성-데스크톱-연속-작업) glasses, voice, desktop | `apps/glasses-listening`, `core/approval-recovery` | First release for joined messages, Later for listening | Approval card only |
| [V01.04](#v0104-대담-스튜디오) dialogue studio | `core/decision-dialogue` | Later | Missing |
| [V01.05](#v0105-모이라이-기억-서재) memory library | `apps/memory-library`, `core/correction-and-forget` | First release for the rules, Later for the screen | Missing |
| [V01.06](#v0106-나만의-리나-세계-시작하기) onboarding | `apps/first-setup` | Next | Missing |
| [V01.07](#v0107-조용한-기기-오케스트레이션) quiet devices | `core/connections-settings`, and `core-slot/fleet-auto-placement-and-approval` in Psyche | First release for notification switches, Next for the recording Mac | Partial, in Settings |

## V01.01 리나의 아침

- **Layout:** A header with the date and the number of decisions. The wide left column holds one finding LINA made on its own, then **판단이 필요한 일**. The right column holds promised reports and the World day. A message field floats at the foot.
- **Behavior:**
  - The finding says why LINA looked and that it only researched: nothing was booked and nobody was contacted. **지금은 괜찮아요** ends it.
  - A decision card carries a colleague's disagreement next to the proposal. Checking goes on while the change waits for approval.
  - A paused job is asked about once. No answer means no second question.
  - A promised report is recorded in the conversation even with notifications off.
- **Owners:** [`core/routine-stop`, `core/conversation-turns` and `agents/team-and-voice`](../../DESIGN-MAP.md), decision [LINA 0007](../../decisions/0007-one-core-many-screens.md). Waiting decisions [#384](https://github.com/lina-system/lina/issues/384) (First release), morning report [#3007](https://github.com/lina-system/lina/issues/3007) (Next), unasked preparation [#2164](https://github.com/lina-system/lina/issues/2164) and speaking first [#658](https://github.com/lina-system/lina/issues/658) (Later).
- **Open:** Home is the goal list today. No card gives this screen a place in the menu.

## V01.02 파급 정정 캔버스

- **Layout:** A strip shows the old and new date. Below it stand three goal columns, each with its own state, then a line on what was left alone and a field for a further instruction.
- **Behavior:**
  - One correction reaches each affected goal, and every goal shows its true state: applied, being checked, or needing a follow-up. The screen never shows one overall success.
  - Partial output opens at once and is marked **완료 아님**.
  - A report already sent keeps its first version. Its correction is a new version that links the changed cells to their source.
  - Goals that do not depend on the date stay untouched and are counted.
- **Owners:** [`core/correction-and-forget`](../../DESIGN-MAP.md), decisions [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) and [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md). All First release: [#1544](https://github.com/lina-system/lina/issues/1544), [#1583](https://github.com/lina-system/lina/issues/1583), [#1752](https://github.com/lina-system/lina/issues/1752), [#1755](https://github.com/lina-system/lina/issues/1755), [#1536](https://github.com/lina-system/lina/issues/1536), [#1757](https://github.com/lina-system/lina/issues/1757).
- **Open:** These issues cover the core's behavior. None asks for a separate canvas.

## V01.03 안경, 음성, 데스크톱 연속 작업

- **Layout:** A dark screen with three columns: what the glasses heard, the full draft waiting for approval, and work whose outcome is not known yet.
- **Behavior:**
  - LINA answers when addressed. A sentence that only mentions its name goes to the meeting record.
  - Each request shows when it arrived and when LINA read it, so another device does not run it again. Words added during an answer stop the old draft and join the new one.
  - Approval shows the whole text, sender, recipient and attachments. Any edit voids it.
  - **멈추는 중** is not **멈춤**. If a connection drops during a booking, retry stays blocked until the outcome is found, and "could not be confirmed" is a valid final report.
- **Owners:** [`apps/glasses-listening` and `core/approval-recovery`](../../DESIGN-MAP.md), decisions [LINA 0004](../../decisions/0004-personal-and-team-authority.md), [Psyche 0004](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0004-check-before-retry.md) and [LINA 0005](../../decisions/0005-person-starts-capture.md). Joined messages [#1819](https://github.com/lina-system/lina/issues/1819) and late answers [#2929](https://github.com/lina-system/lina/issues/2929) (First release). Outbound drafts [#9](https://github.com/lina-system/lina/issues/9), delegated sends [#2325](https://github.com/lina-system/lina/issues/2325) and unknown mail outcomes [#2617](https://github.com/lina-system/lina/issues/2617) (Next). Glasses [#23](https://github.com/lina-system/lina/issues/23), [#24](https://github.com/lina-system/lina/issues/24), [#48](https://github.com/lina-system/lina/issues/48), [#49](https://github.com/lina-system/lina/issues/49), [#82](https://github.com/lina-system/lina/issues/82), [#90](https://github.com/lina-system/lina/issues/90), [#1610](https://github.com/lina-system/lina/issues/1610) and [#1970](https://github.com/lina-system/lina/issues/1970) (Later).
- **Limit:** Listening starts only when the person starts it, and what bystanders say is not collected by default. The draft's running transcript has to follow that rule.

## V01.04 대담 스튜디오

- **Layout:** The left list holds open and decided topics with the chapters of the open one. The middle compares each agent's view. The right panel records the person's decision and reason.
- **Behavior:**
  - Views stand side by side with their evidence. Two rooms quoting one notice count as one source. A dissent stays visible and a guess is labelled as a guess.
  - No majority decides. The person chooses and writes the reason, and an older decision is kept as withdrawn.
  - A decision can become a shared principle. Names and dates of the case are masked first, and private conversation is not shared.
- **Owners:** [`core/decision-dialogue`](../../DESIGN-MAP.md), [#2611](https://github.com/lina-system/lina/issues/2611) (Later) and shared knowledge in the Desk [#1674](https://github.com/lina-system/lina/issues/1674) (Next). D16 draws an [earlier version](screens-and-gap.md#d16-proposals-and-grid).
- **Agreed 2026-12-28:** LINA will use the [design-map](https://github.com/thisisjun786/t3-daedalus) engine planned for Psyche. A one-off session opens where goals do, without a separate menu entry. The question, options, evidence from one or more agents and live draft take center stage. Confirming a choice and reason closes the session and returns the decision to the original conversation or goal.
- **Open:** When and how to enter on desktop and phone, how to arrange the material, where to revisit decisions, how to handle long silences and whether a decision becomes shared knowledge.

## V01.05 모이라이 기억 서재

- **Layout:** The left column lists what is held now and what was believed before. The right column separates two kinds of forgetting. The header shows how many memories an answer found and how many it used.
- **Behavior:**
  - A corrected fact keeps both times: when it was true and when LINA learned it. The current answer stays short, and history opens on request.
  - Hearsay, interpretation, guess and unknown look different. A guess may order choices but never remove one. Two equal sources that conflict stay open.
  - **잊어줘** removes the original and its direct copies and blocks their return from a backup. **앞으로 기억하지 마** adds a rule for the future and leaves the past alone.
- **Owners:** [`apps/memory-library` and `core/correction-and-forget`](../../DESIGN-MAP.md), decisions [Psyche 0001](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0001-forget-originals-keep-later-understanding.md) and [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md). Sources of an answer [#153](https://github.com/lina-system/lina/issues/153), [#162](https://github.com/lina-system/lina/issues/162) and leftovers after forgetting [#2892](https://github.com/lina-system/lina/issues/2892), [#2910](https://github.com/lina-system/lina/issues/2910), [#2935](https://github.com/lina-system/lina/issues/2935) (First release), forgetting that starts in an outside messenger [#1915](https://github.com/lina-system/lina/issues/1915) (Next). The cognition engine that keeps memory is [Psyche's](https://github.com/thisisjun786/psyche).
- **Open:** The memory screen has a card and no issue yet. **기억 내보내기** has neither.

## V01.06 나만의 리나 세계 시작하기

- **Layout:** The key illustration fills the left. The right is step 1 of 2: team size, chosen people, then relationship background and the World switch.
- **Behavior:**
  - Start with one agent, two or three, or the preset of nine. Only the chosen people arrive, without anyone else's past.
  - A person can add an agent of their own. People and relationship background are separate choices.
  - Turning World off leaves work and memory as they are.
- **Owners:** [`apps/first-setup` and `agents/team-and-voice`](../../DESIGN-MAP.md), decision [LINA 0002](../../decisions/0002-lasting-agents-led-by-one.md). Starting choice [#1636](https://github.com/lina-system/lina/issues/1636) (Next), changing the lead [#1634](https://github.com/lina-system/lina/issues/1634) and World independence [#3140](https://github.com/lina-system/lina/issues/3140) (First release), vault setup [#2155](https://github.com/lina-system/lina/issues/2155) (Later).
- **Open:** Step 2 is not drawn.

## V01.07 조용한 기기 오케스트레이션

- **Layout:** One Settings page with devices and accounts on the left and notifications on the right.
- **Behavior:**
  - Work goes to an idle device by itself. A Mac that is recording gets none, even without keyboard input.
  - A used-up account hands over to another allowed account of the same service, and work resumes from its checkpoint. An amount the service does not report reads **알 수 없음**, never 0.
  - Notifications turn off as a whole, by kind or by agent. There is no do-not-disturb schedule, and an urgent notice does not break through.
  - If the core, memory or World fails, the product stops as a whole instead of answering without memory.
- **Owners:** [`core/connections-settings`](../../DESIGN-MAP.md) and Psyche's card `core-slot/fleet-auto-placement-and-approval`, decisions [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md), [LINA 0008](../../decisions/0008-service-chooses-models-and-licence.md) and [LINA 0007](../../decisions/0007-one-core-many-screens.md). Switches by kind and by agent [#177](https://github.com/lina-system/lina/issues/177) (First release), recording Mac [#2324](https://github.com/lina-system/lina/issues/2324) (Next), quieter phone pushes [#1590](https://github.com/lina-system/lina/issues/1590) (Later).
- **Today:** Settings shows nodes, account limits with unknown amounts and one notification switch for the device. Switches by kind and by agent are missing.
