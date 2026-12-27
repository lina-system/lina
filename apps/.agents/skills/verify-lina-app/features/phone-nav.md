# Navigation

Home shows the agent groups and goals. A phone has five tabs, with to-dos beside Home, and a separate search button. From 600 px the menu has four destinations and to-dos open from Home. The work-only build starts at the to-do list.

## Platforms

- `web`: shipped.

## Intended behavior

Below 600 px the floating bar stays put while scrolling. It hides in conversations and goal threads, where search moves to the header. From 600 px the rail stays visible. At 900 px a goal column joins the body. At 1280 px a chat detail can stand beside the conversation.

Holding a destination other than the to-dos tab opens its recent screens if it has any. On the rail, Tab moves through the icons into the list. Leaving the rail for another control outside the list or leaving the list in either direction closes it without redirecting focus. Escape closes the list and returns focus to the destination unless the person has moved on to another control. A focused rail or folded goal list icon shows its name above or below the list. Neither name nor pointer appears level with the list or beside open search.

## Sub-features

Home filters and Feed views replace the current address. Each tab has its own six-level path, except that Home and the phone's to-dos share one: pressing one of the two opens it at its first screen. In-screen links push, selecting a sibling replaces, and revisiting a screen rewinds. Re-tapping a tab shows its first screen. Back from another tab’s first screen goes Home. Reload restores the path in this session.

- `nav-names` keeps recent screens and search clear while the keyboard moves through the icons.

## How to get to it (user POV)

Open Home and choose `내 할 일` below the face row. Its count disappears at zero. On a phone a dot on the to-dos tab shows that something waits, and the tab's name carries the same count. The dot is not drawn while the tab is open. The desktop rail has neither. On desktop the selected row stays beside the tasks. On a phone the tasks fill the screen as their own tab, without a Back button. Go to Home, open a conversation from an agent name and use search. Back returns first to the conversation and then to Home.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for the disposable run at `/app/?source=synthetic`.

- **Navigation.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive phone-nav`. At both widths check the destinations, the to-do count (also in the to-dos tab's name on a phone), quick add, focused search, native Back, tab switching and re-tap.
- **Search.** At 1280 open search from a conversation. Press Shift+Tab back to the last rail icon. Search stays open and the icon shows neither name nor pointer.
- **Recent screens.** At 1280 open a conversation, fold the goal list and hold Home until `최근 항목` opens. Tab to the last rail icon. Its name appears below the list. Tab into the first recent screen and on to the folded to-dos. The list closes and the to-do link shows its name.
- **Keyboard and mouse.** `web/tests/workspace-focus.spec.ts` checks Shift+Tab back to the rail, Escape back to Home, Desk or Feed, and closing the list by mouse or moving focus outside the rail.

The browser geometry and scroll assertions are in `web/tests/m4-navigation-journey.spec.ts`, `web/tests/layout-design.spec.ts` and `web/tests/chat-layout.spec.ts`.

## Gotchas

- On an iOS Home Screen web app, swipe once from the edge. Check that Back returns exactly one level and that the previous scroll position is restored.
- In an installed Android PWA, try system Back and predictive Back. Cancel once, then commit. Check that no level is skipped and that Back on Home exits the app.

## Not goals

No horizontal swipe between tabs and no JavaScript edge drag.
