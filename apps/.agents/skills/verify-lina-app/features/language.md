# Language

The app speaks Korean or English. It follows the browser's language until the person chooses one under `설정`, `언어`, and the choice stays on this device.

## Platforms

- `web`: shipped.
- `mac`: planned.
- `iphone`: planned.

## Intended behavior

- With no choice made, an English browser shows English and any other browser shows Korean.
- `언어` stands under `사용 환경` in the settings menu and index, and its index row names the current language. The page lists `한국어` and `English`, each in its own words, with the current one checked. A choice reloads the page in place and holds after later reloads, whatever the browser's language is.
- It is this device's own choice: it stays open on a read-only device and while the core's settings cannot be read.
- `설정 검색` finds it as `언어`, `영어`, `language` or `English` in either language. In English every setting is still found by its Korean names too.
- The page's `lang`, its dates and its numbers follow the language. So do the words of a notification: the app keeps the language in a cache that the service worker reads, and one that cannot be read gives Korean.
- An English notification leaves out what an agent wrote when it holds a path, an address, a token, a name in code or a common command, as a Korean one does. A command that reads as a plain sentence, such as `make test`, still shows.
- The reload is the one the [new version offer](./install.md) uses: a draft, its attachments and a message that was not sent are still in their chat after the change. While something is being sent, a text or a setting is not saved, or the drafts cannot be kept, the language stays as it was and one line under the choices says why.
- Names, titles, messages and any other text that the core or an agent wrote stay as written.

## Sub-features

- `language-choice` changes the language under `설정` and keeps it.
- `language-draft` keeps the unsent message through the change.
- `language-browser` picks the first language from the browser, with Korean for one the app does not have.

## How to get to it (user POV)

Choose `나` on the wide rail or the phone's floating tab bar, open the owner's profile, then `설정`, then `언어`.

## Driving it with verify.mjs

Preconditions: `verify.mjs doctor` reports `"healthy": true` for this run. The instance serves the production build, since the worker registers only in production.

- **Draft.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive language`. It writes a draft in Pesk's chat and leaves it unsent.
- **Choice.** Search `설정` for `영어`, open the result and choose `English`. The page reloads on the same screen, its `lang` is `en`, its title is `Language`, and `English` is checked. The active service worker's address is still `sw.js`, and the language kept for it is `en`.
- **Draft kept.** Open Pesk's chat. The field holds the draft.
- **Hold.** Reload. The page is still English. Search for `알람` and check that it finds `Notifications`. Choose `한국어`. The title is `언어` again.
- **Browser.** Open the app in a new `en-US` browser, then in a new `fr-FR` one. The first is in English, the second in Korean.

## Gotchas

- Headless Chromium asks for `en-US`. Every other recipe reads Korean words, so `verify.mjs` opens its pages with the locale `ko-KR`.
- The synthetic scene is Korean text from the core and the agents. It stays Korean on an English screen and is no defect.
- A synthetic page starts its scene again on the reload. Only the kept drafts are still there.

## Not goals

- The choice does not follow the person to another device: the core's settings have no language field.
- Another open tab takes the choice at its next load.
- The work-only build's manifest names the install in Korean, since it is written before any language is known. Only the page's title follows the language.
