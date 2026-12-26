# Navigation

Home shows the agent groups and goals. A phone has five tabs, with to-dos beside Home, and a separate search button. From 600 px the menu has four destinations and to-dos open from Home. The work-only build starts at the to-do list.

## Platforms

- `web`: shipped.

## Intended behavior

Below 600 px the floating bar stays put while scrolling. It hides in conversations and goal threads, where search moves to the header. From 600 px the rail stays visible. At 900 px a goal column joins the body. At 1280 px a chat detail can stand beside the conversation.

## Sub-features

Home filters and Feed views replace the current address. Each tab has its own six-level path, except that Home and the phone's to-dos share one: pressing one of the two opens it at its first screen. In-screen links push, selecting a sibling replaces, and revisiting a screen rewinds. Re-tapping a tab shows its first screen. Back from another tab’s first screen goes Home. Reload restores the path in this session.

Holding a destination, except the to-dos tab, opens the list of its recent screens if it has any. Escape closes the list and returns the focus to the destination. On the rail and in the folded goal list an icon with the keyboard focus shows its name beside it, but not while that list is open level with the icon.

## How to get to it (user POV)

Open Home and choose `내 할 일` below the face row. Its count disappears at zero. On a phone a dot on the to-dos tab shows that something waits, and the tab's name carries the same count. The dot is not drawn while the tab is open. The desktop rail has neither. On desktop the selected row stays beside the tasks. On a phone the tasks fill the screen as their own tab, without a Back button. Go to Home, open a conversation from an agent name and use search. Back returns first to the conversation and then to Home.

## Driving it with verify.mjs

Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive phone-nav`. At both widths check the destinations, the to-do count (also in the to-dos tab's name on a phone), quick add, focused search, native Back, tab switching and re-tap. For the recent screens, open a conversation on a wide window and hold Home until the list opens. Press Escape: Home has the focus and shows its name. Hold Home again: nothing lies over the list. Then open a goal's conversation, fold the goal list, hold Home and press Tab through the rail and the goal list: no name lies over the list, and an icon above or below it shows its name. `tests/workspace-focus.spec.ts` checks this. The browser geometry and scroll assertions are in `tests/m4-navigation-journey.spec.ts`, `tests/layout-design.spec.ts` and `tests/chat-layout.spec.ts`.

## Gotchas

- On an iOS Home Screen web app, swipe once from the edge. Check that Back returns exactly one level and that the previous scroll position is restored.
- In an installed Android PWA, try system Back and predictive Back. Cancel once, then commit. Check that no level is skipped and that Back on Home exits the app.

## Not goals

No horizontal swipe between tabs and no JavaScript edge drag.
