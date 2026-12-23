# Can the iPhone app go to TestFlight and the App Store under its licences? (Issue #510)

**Status: open.** This page asks the question and collects the facts for a legal review. It gives no answer and is not
legal advice. Text marked *Interpretation* is a reading by the authors of this page that the review may reject. Nothing
is submitted to Apple before the review answers.

The repository facts were read at `c6a85b0fb`, and every outside page on 2026-12-24.

## The answer we need

One of these three, for TestFlight and for the App Store separately:

1. **As it is.** The app can be submitted under the present licences.
2. **Under a named condition.** For example, the copyright holder gives a second licence for the store build, or the
   app carries a custom end user licence agreement (EULA). The review names the condition.
3. **No.** The app cannot be submitted.

## Licences in the iPhone binary (provisional)

On `main`, the app in `apps/native/` is still a skeleton with no outside crates. This list comes from the lockfile of
its first real build, the open work on #35, as it stood on 2026-12-24, for the target `aarch64-apple-ios`. That build
uses `gpui` 0.3.0 and `gpui_platform` 0.3.0 without their default features. The list stays provisional until #35 is
merged: make it again from the lockfile on `main` before the review closes.

| Set | Crates | Not under MIT, Apache-2.0, BSD, ISC, Zlib, Unicode or CC0 |
| --- | --- | --- |
| Normal dependencies without procedural macros (what can be linked into the binary) | 273 | `option-ext` 0.2.0, MPL-2.0 |
| The same, with procedural macros and build scripts (tools that run during the build) | 325 | `option-ext` 0.2.0 and `cbindgen` 0.28.0, both MPL-2.0 |

- `option-ext` arrives through `gpui_platform`, `gpui_platform_ios`, `gpui_platform_apple`, `zed-font-kit`, `dirs` and
  `dirs-sys`. `cbindgen` is a build dependency of `gpui_platform_apple`, which uses it to write a shader header.
- Some crates offer a choice that includes another licence (Unlicense, 0BSD or BSL-1.0). Each also offers MIT or
  Apache-2.0. No crate for this target names a GPL, LGPL or AGPL licence.
- `aws-lc-rs` and `aws-lc-sys`, the cryptography behind the app's connections, declare several permissive licences that
  apply together (ISC, Apache-2.0, MIT and BSD-3-Clause). Question 8 asks how to show such notices.
- The licences are what each crate declares. The list does not cover the Rust standard library, Apple's frameworks,
  fonts and images, or the planned push notification bridge (#44).

To make the list again, run this in `apps/native/`. LINA's own three crates show an empty licence because they use
`license-file`, and the counts above leave them out; read the licence file of any other crate that shows an empty one.

```sh
cargo tree --locked -p lina-native-app --target aarch64-apple-ios -e normal,no-proc-macro --prefix none -f '{p} | {l}' \
  | sed -E 's/ \(\*\)$//; s/ \(\/[^)]*\)//' | sort -u
```

For the second row, replace `normal,no-proc-macro` with `normal,build`.

## Who holds the copyright of the app code

This section is about LINA's own code. The web app also holds other people's code under MIT and Apache-2.0, listed in
the "Chat parts" row of [licences and notices](../licenses.md). None of it is in the native app.

- **Named licensor.** [`LICENSE`](../../LICENSE) and [`apps/LICENSE`](../../apps/LICENSE) are the same text and say
  "Copyright (c) 2026 LINA". The repository does not say whether LINA is a legal entity or which person or company
  stands behind the name.
- **Native app.** 12 non-merge commits touch its paths, all from one account. `git blame` gives that account all 175
  lines there.
- **All apps.** 571 non-merge commits touch the app paths: 568 from the same account and 3 from a dependency update
  bot, which changed only `package.json` and the lockfile. 61 of the 571 carry a co-author line, all for one other
  account, whose name suggests a coding agent. None of the 61 touches the native app.
- **Outside contributions.** Git shows no commit from another human account. Both
  [contribution](../../CONTRIBUTING.md) [guides](../../apps/CONTRIBUTING.md) say outside pull requests are not accepted
  during alpha and that contributions are under the project's licence. Neither has a copyright assignment or a right to
  license again under other terms.
- **Limit of this evidence.** History here starts with an import on 2026-12-06. Earlier authors cannot be counted from
  this repository. A commit account also does not prove who owns the copyright.

## Is any AGPL code left in the app build

- Commit `223380df5` (#1856, 2026-12-18) replaced AGPL-3.0 with the Sustainable Use License 1.0 (SUL) in both licence
  files and in every native source header. Of the 12 native commits, 6 came before it.
- No file under `apps/native/` names the AGPL today, and no crate in the provisional list does.
- One sentence in [`apps/README.md`](../../apps/README.md) still says the web app is under the AGPL. It disagrees with
  `apps/LICENSE` and should be corrected.
- The public tags `legacy-import`, `v0.0.1-alpha.1` and `v0.0.1-alpha.1.1` carry the AGPL text. No release archive holds
  the native app.

*Interpretation:* the tree shows no third-party AGPL code in the app build. Whether the earlier AGPL offer still matters
is question 7.

## What Apple's terms ask

**[Apple Developer Program License Agreement][dpla]** (version of 2026-10-29)

- 3.3.4(A)(v): "If Your Application or Your Corresponding Product includes any FOSS, You agree to comply with all
  applicable FOSS licensing terms." It also bars using FOSS in a way "that would cause the non-FOSS portions of the
  Apple Software to be subject to any FOSS licensing terms or obligations". The definition of FOSS includes software
  whose terms require it "to be redistributed free of charge".
- 5.1: the licensing terms of the app and of third-party code "will be consistent with and not conflict with the digital
  signing or content protection aspects of the Program or any of the terms, conditions or requirements of the Program or
  this Agreement". In particular, they "will not purport to require Apple (or its agents) to disclose or make available
  any of the keys, authorization codes, methods, procedures, data or other information related to" signing and content
  protection. In a conflict, Apple "may immediately cease distribution".
- 6.5: to reach testers outside the company or organization, "You must first submit Your Application to Apple for
  review".
- 7.4: external TestFlight distribution is "solely for their testing and evaluation", and "You may not charge Your Beta
  Testers fees of any kind".
- Schedule 1 (free apps), 1.1: the developer appoints Apple as "Your agent for the marketing and delivery of the
  Licensed Applications to end users"; in some regions the word is commissionaire.
- Schedule 1, 4.1(a): "You have the right to enter into this Agreement, to reproduce and distribute each of the Licensed
  Applications, and to authorize Apple to permit end users to download and use each of the Licensed Applications".
- Schedule 1, 4.1(b): the apps do not infringe the rights "of any other person, firm, corporation or other entity", and
  "You are not submitting the Licensed Applications to Apple on behalf of one or more third parties".

**[Standard EULA][eula]** (no version date on the page)

- "Licensor grants to you a nontransferable license to use the Licensed Application on any Apple-branded products that
  you own or control and as permitted by the Usage Rules."
- "You may not transfer, redistribute or sublicense the Licensed Application". Copying and modifying are also barred,
  with exceptions. One is what "the licensing terms governing use of any open-sourced components" permit.

**Usage Rules** ([Apple Media Services Terms][ams], section F, US version, last updated 2026-09-14)

- "You may use the Services and Content only for personal, noncommercial purposes (except as set forth in the App Store
  Content section below or as otherwise specified by Apple)."
- The App Store Content section adds: "Individuals acting on behalf of a commercial enterprise, governmental
  organization or educational institution (an "Enterprise") may download and sync non-Arcade Apps" for use on devices
  that the Enterprise owns or controls.

**Custom EULA**

- [App Store Connect help][custom]: "If you don’t provide a custom EULA, the standard EULA is applied to your app".
- [Schedule 1][dpla], 3.2: a custom EULA "must include and may not be inconsistent with the minimum terms and conditions
  specified on Exhibit B". Exhibit B, 2 limits it to "a non-transferable license to use the Licensed Application on any
  Apple-branded Products that the end user owns or controls and as permitted by the Usage Rules". Exhibit B, 8 asks for
  the developer's name and address.

**[App Review Guidelines][guidelines]** (last updated 2026-10-16)

- 5.2.1: "Apps should be submitted by the person or legal entity that owns or has licensed the intellectual property and
  other relevant rights."
- 2.2: "Any app submitted for beta distribution via TestFlight should be intended for public distribution and should
  comply with the App Review Guidelines."

**[TestFlight Terms of Service][testflight]** (dated 2023-06-21)

- The developer grants the tester a "non-sublicensable license to access, download and use the Beta App", "for a limited
  time and subject to these TestFlight Terms of Service".
- The tester may not "make any copy of or otherwise reproduce any Beta App" or "distribute, transmit, or otherwise
  transfer any Beta App".

**TestFlight licence agreement of the app**

- Apart from those terms, [each app][beta-licence] "has a single beta license agreement. You can edit the agreement
  text." [Apple describes it][beta-licence-object] as "The custom terms and conditions presented to TestFlight testers
  before they begin testing an app."

## Questions for the legal review

Each question applies to TestFlight and to the App Store unless it says otherwise. The middle column names the headings
of the [SUL](../../LICENSE) that the question touches.

| # | Question | SUL clause | Apple source |
| --- | --- | --- | --- |
| 1 | Who is the licensor "LINA" in law, and is it the same person or entity as the Apple developer account? If not, may that account holder submit the app at all, given that it must not submit "on behalf of one or more third parties"? If it may, what must LINA grant to it? | Definitions ("licensor", "you"); Copyright License | Agreement, Schedule 1, 4.1(a) and (b); Guidelines 5.2.1 |
| 2 | If the copyright holder submits the app, do the SUL limits bind the holder at all, or only others who receive the software? | Acceptance; Copyright License; Definitions ("you") | Schedule 1, 4.1 |
| 3 | Is the evidence of ownership enough, given the history before the import, the bot commits and the co-author lines? Would a later outside contribution, received under the SUL only, block a store build or a second licence? | Copyright License ("non-sublicensable, non-transferable"); No Other Rights | Schedule 1, 4.1; Guidelines 5.2.1 |
| 4 | Does delivery through Apple as agent fit "free of charge for non-commercial purposes"? Does the answer change if the app is free but a paid service, or business use, stands behind it? | Limitations (distribution) | Schedule 1, 1.1; for TestFlight, 7.4 |
| 5 | Which terms govern the copy a user or tester gets? The SUL lets them copy, modify and distribute within limits; the standard EULA and the TestFlight terms do not. Both sides also limit the purpose of use: the SUL to "your own internal business purposes" or "non-commercial or personal use", and Apple's Usage Rules to "personal, noncommercial purposes", with an exception for an Enterprise. Do these limits fit together? Is a second licence for the store build, a custom EULA, or both needed? For TestFlight, can the app's beta licence agreement carry such a condition, and how does it rank against the TestFlight Terms of Service? | Copyright License; Limitations (use); Notices; Termination | Standard EULA; Usage Rules; Schedule 1, 3.2 and Exhibit B; TestFlight terms; beta licence agreement |
| 6 | Is the SUL "FOSS" as Apple defines it, and are its terms "consistent with" Apple's signing and content protection? | Limitations (distribution, notices); Copyright License | Agreement, FOSS definition, 3.3.4(A)(v), 5.1 |
| 7 | Does the earlier AGPL offer of the same code affect a store build made after the change to the SUL? Does the stale sentence in `apps/README.md` matter? | Definitions ("software"); No Other Rights | Agreement, 5.1 |
| 8 | What must the app show or offer for `option-ext`, for the permissive crates and for the SUL itself? The [MPL-2.0][mpl], 3.2, asks that recipients learn how to get the source and that other terms do not "limit or alter the recipients' rights in the Source Code Form". Is a notices screen with a source link enough? Does `cbindgen`, a build tool, add any duty? | Notices; Limitations (notices) | Agreement, 3.3.4(A)(v), 5.1; standard EULA, open-source exception |

*Interpretation:* questions 1 to 3 come first. If one holder owns all the app code, a second licence for the store build
looks like that holder's decision, and questions 4 to 6 may become narrower. The review decides whether this is right.

## When the answer arrives

Record it in #510 and in [licences and notices](../licenses.md), point the TestFlight item of #44 to it, and note which
app lockfile it was based on. A new crate under another licence, or an outside contribution, reopens the question.

[dpla]: https://developer.apple.com/support/terms/apple-developer-program-license-agreement/
[eula]: https://www.apple.com/legal/internet-services/itunes/dev/stdeula/
[ams]: https://www.apple.com/legal/internet-services/itunes/us/terms.html
[custom]: https://developer.apple.com/help/app-store-connect/manage-app-information/provide-a-custom-license-agreement/
[guidelines]: https://developer.apple.com/app-store/review/guidelines/
[testflight]: https://www.apple.com/legal/internet-services/itunes/testflight/us/terms.html
[beta-licence]: https://developer.apple.com/documentation/appstoreconnectapi/beta-license-agreements
[beta-licence-object]: https://developer.apple.com/documentation/appstoreconnectapi/betalicenseagreement
[mpl]: https://www.mozilla.org/en-US/MPL/2.0/
