# paperthin: source record

`upstream/` is paperthin 1.0.0 as published at <https://github.com/LilMGenius/paperthin>, unchanged.

- Pinned commit: `1306ea4a2c038b5dee508db23197b3a19ccfbdfc` ("chore(release): ship paperthin 1.0.0")
- Licence: MIT, Copyright (c) 2026 LilMGenius. Kept as `upstream/LICENSE` and as `LICENSES/Paperthin-MIT.txt`, SHA-256 `a3f8d514b2bdd3e16ed555c53add0b3381d3890fe2af312859c0b043867c1fb3`.
- Paths in `upstream/` are the paths in the source repository.

The copy sits outside `skills/`, so no profile receives anything from it. It is the base the merged LINA skill set is written from; which skill, playbook, principle, rule or check that set keeps, merges, changes or drops is a row of the merge issue's table, not decided here.

## What is brought in

Every file that carries a skill, a rule or a check:

| Path | What it carries |
| --- | --- |
| `skills/` | All 45 skills (5 `breadth`, 11 `coil`, 28 `depth`, 1 `mesh`), every file of each: `SKILL.md`, references, agent cards, scripts, tests, fixtures |
| `AGENTS.md` | The rules for an agent authoring skills: philosophy, anatomy, conventions, how a change ships |
| `.agents/invocation.md` | The rules for the two invocation lanes, their flags and description style |
| `CONTRIBUTING.md` | The rules for issues and pull requests |
| `README.md` | The catalog that defines every skill and the map of how they relate |
| `scripts/gates/` | The checks (`skills`, `catalog`, `links`, `prose`, `llms`, commit messages) and the tests proving each can fail |
| `scripts/e2e/` | The end-to-end checks of `ssotize-local` (identity mutants) and of `re0-upgrade`'s scheduled job |
| `hooks/commit-msg` | The commit-message check as a git hook |
| `LICENSE` | The MIT notice |
| `NOTICE` | The source's credit, with its MIT notice, for mattpocock/skills, from which `.agents/invocation.md` and `CONTRIBUTING.md` are adapted |

## What is not brought in

No skill, playbook, principle, rule or check is left out. These files of the pinned commit are not in `upstream/`:

| File | Reason |
| --- | --- |
| `CLAUDE.md` | A symlink to `AGENTS.md`, which is brought in |
| `.agents/install-block.md` | The install block for an agent handed only the repository; stays absent (see below) |
| `.claude-plugin/marketplace.json` | Marketplace listing, the route of the marketplace auto-update; stays absent |
| `.claude-plugin/plugin.json` | Plugin packaging; the roster they list is the 45 skill folders brought in |
| `.github/workflows/ci.yml`, `.github/workflows/ssotize-local.yml` | CI wiring of the source repository; the checks they run are brought in |
| `.github/workflows/schedule-e2e.yml` | A scheduled CI run of the daily update job; stays absent |
| `.github/workflows/release.yml` | Release publishing of the source repository |
| `.gitattributes`, `.gitignore` | Settings of the source repository |
| `llms.txt`, `llms-full.txt` | Generated from `README.md` and the skills, both brought in |
| `package.json`, `package-lock.json` | npm manifest and lock of the source repository (`npm test` and `npm run check` are named in `AGENTS.md`) |
| `assets/` (22 files, `assets/i18n/` included) | Images and ten translations of `README.md` |
| `scripts/brand/` (9 files) | Renders the source's banner art, with its test and fonts |

## Outside names in the copy

These names of people and accounts outside LINA appear inside `upstream/`. Company, product and institution names (OpenAI, Google DeepMind, NVIDIA, SpaceX, Tesla, npm, Vercel, Wikipedia) are not listed unless they own a repository named in the files. Paths are under `upstream/`.

| Name | Who | Files |
| --- | --- | --- |
| LilMGenius, Bran Lee | The source's author (GitHub account and name); owner of `LilMGenius/paperthin`, `LilMGenius/vibeghost`, `LilMGenius/openflirt` and the LilMSkills collection | `LICENSE`, `README.md`, `CONTRIBUTING.md`, `scripts/e2e/schedule.mjs`, `scripts/gates/fixture.cjs`, `scripts/gates/llms.cjs`, `scripts/gates/prose.test.cjs`, `skills/breadth/re0-upgrade/SKILL.md`, `skills/breadth/re0-upgrade/scripts/upgrade.mjs`, `skills/breadth/re0-upgrade/scripts/upgrade.test.mjs`, `skills/breadth/re0-upgrade/scripts/schedule/schedule.mjs`, `skills/breadth/re0-upgrade/scripts/schedule/schedule.test.mjs`, `skills/coil/re0-memo/references/failure-taxonomies.md` |
| `vibeghost` README text (`LilMGenius/vibeghost`, browser profile name "Bran") | Fixture files copied from another project of the author, whose repository no longer resolves, so its licence could not be checked; the test names them. Whether LINA's set keeps them is a row of the merge issue's table | `skills/breadth/re0-readme/scripts/fixtures/vibeghost-before.txt`, `skills/breadth/re0-readme/scripts/fixtures/vibeghost-after.txt`, `skills/breadth/re0-readme/scripts/audit.test.mjs` |
| mattpocock, Matt Pocock | Owner of `mattpocock/skills`, from which `.agents/invocation.md` and `CONTRIBUTING.md` are adapted, credited in `NOTICE` | `NOTICE`, `README.md`, `AGENTS.md` |
| lidge-jun, code-yeongyu, router-for-me, oven-sh | Owners of repositories used as test data | `skills/coil/re0-watch/scripts/goal-rearm.test.mjs` |
| openai (`openai/codex`), vercel-labs (`vercel-labs/skills`) | Repositories cited in a code comment and a documentation link | `skills/coil/re0-watch/scripts/goal-rearm.mjs`, `skills/breadth/re0-upgrade/SKILL.md` |
| daedal-games (`daedal-games/tools`) | Repository named as prior art in a code comment, which says no source was copied | `skills/breadth/ssotize/scripts/snapshot-candidates.mjs` |
| octocat, Copilot, Claude, Codex | GitHub's example account and machine co-author identities, in test data | `scripts/gates/prose.test.cjs`, `scripts/gates/check-commit-messages.test.cjs` |
| Elon Musk (`elonmusk`) | Public figure the `elon` skill is named after and quotes | `skills/depth/elon/` (all six files), `skills/coil/backprop/SKILL.md`, `skills/coil/re0-memo/SKILL.md`, `skills/breadth/re0-upgrade/SKILL.md`, `README.md`, `AGENTS.md`, `scripts/gates/check-commit-messages.test.cjs` |
| Walter Isaacson (surname), Lex Fridman, Everyday Astronaut (`Erdayastronaut`), Tim Urban, Benjamin Hardy, Myron Golden | Public figures cited as sources of the `elon` skill and the README | `skills/depth/elon/SKILL.md`, `README.md` |
| Belcak | Author of the paper the README cites | `README.md` |
| Gerard Meszaros, Martin Fowler | Authors cited by `demock` | `skills/depth/demock/SKILL.md` |
| Nelson Mandela, Richard Feynman (eponyms) | "Mandela effect", the `mandela` skill's name; "Feynman technique", a former skill name | `skills/depth/mandela/`, `skills/depth/sip/SKILL.md`, `skills/breadth/re0-upgrade/SKILL.md`, `AGENTS.md`, `README.md`, `.agents/invocation.md` |
| Jane Roe, Alex Example, Jane Doe, Ann, Bob, Tester, helper[bot] | Made-up people and accounts in tests | `skills/depth/deid/scripts/deid.test.mjs`, `skills/depth/re0-git/scripts/rebuild.test.mjs`, `skills/coil/re0-work/scripts/restart-handoff.test.mjs`, `scripts/gates/check-commit-messages.test.cjs` |
| acme, owner, Me, Other, someone, handle, o, a, A, u, x, t | Placeholder owners, handles and git user names in examples and tests | `skills/depth/re0-squash/`, `skills/breadth/re0-readme/SKILL.md`, `skills/breadth/re0-readme/scripts/audit.mjs`, `skills/breadth/re0-readme/scripts/audit.test.mjs`, `skills/breadth/re0-upgrade/scripts/upgrade.test.mjs`, `skills/breadth/re0-upgrade/scripts/schedule/schedule.test.mjs`, `skills/coil/re0-watch/scripts/goal-rearm.test.mjs`, `skills/depth/re0-git/scripts/rebuild.test.mjs`, `skills/coil/re0-work/scripts/restart-handoff.test.mjs`, `skills/depth/re0-release/SKILL.md`, `skills/depth/re0-merge/SKILL.md`, `AGENTS.md`, `scripts/gates/prose.cjs`, `scripts/gates/prose.test.cjs`, `scripts/gates/check-commit-messages.test.cjs`, `scripts/gates/catalog.test.cjs`, `scripts/gates/fixture.cjs` |

No secret is in the copy.

## How a new version is taken in

Only by choice. Nothing updates itself.

1. Only a new pinned commit of the source is considered, never a moving branch.
2. Its changed lines (`git diff <pinned>..<new>` over the files above) are read against the merge issue's table, row by row.
3. The new files replace those in `upstream/` on a branch, this record gets the new commit and the new hash lines (`sha256sum` over every file, sorted by path), and `scripts/ci/check_upstream_copies.sh` passes before the branch merges.

What stays absent from LINA: the daily update job (`re0-upgrade`'s scheduled install is not installed or run), the marketplace auto-update, files fetched from a remote branch, and the install block.

## SHA-256 of every file in `upstream/`

`bash scripts/ci/check_upstream_copies.sh` checks each line below and fails on any changed byte or unlisted file.

```sha256
bac406a024b415f1cfff6f8815b661c7052a1b32e2f73c9c5e4096041ae581a5  .agents/invocation.md
281b7d63e2bb5ff293c059bf6cad0b92f77c7c84c45b6d7ba07de20993d0a830  AGENTS.md
6e49c0141deeb962c5d6157d6e75354e777a1625089fec9215a8f83385b01360  CONTRIBUTING.md
a3f8d514b2bdd3e16ed555c53add0b3381d3890fe2af312859c0b043867c1fb3  LICENSE
ca355031966845a3f75bf0031689508025c79fc4e01239860d986230a89ada10  NOTICE
c509ccd464549c1bce80e001aa25641606c273c818e0e1cf26c16803face0ae8  README.md
b63f4b75490b6a9661bdda9f5a96c9c6f8d2c577738b82b34c822d81f274dcd0  hooks/commit-msg
3bcf5a04af2b734010201194d8121063b59f14e37e7045b677ea148afc97f262  scripts/e2e/identity-mutants.mjs
bf3b15a6e963204a421edf184f081e7c4635376619e4158d9620e9f187bc917a  scripts/e2e/schedule.mjs
0679414304fba42e123c460929a13722627ab64ae8fdecf5a8f16b7334737f20  scripts/gates/alias.test.cjs
7619fb858dcbbabd53234e0569b3cb69ca7cc7c2accb8de6fe1ab76b99c5751a  scripts/gates/catalog.cjs
9d940fa680a4540a8f2eed15963f8fc449a91faabef0519406ca6a62505a3563  scripts/gates/catalog.test.cjs
94606d88b298e7855347cfc74b57813440e69009f3db16add8f926a9ad7da482  scripts/gates/check-commit-messages.cjs
ed43b9bca9b5ad12d807381e6ef950097ff302ec875e4e9b165d3fc94ebeee29  scripts/gates/check-commit-messages.test.cjs
63eaab63a431854edfd19d3972a965df0095eeff5844f16c371de7e2706c72d1  scripts/gates/check.cjs
bb2c6bc7dfd0b1b85e2a2eefc3e0e0873acc0aa263b8b1023e21590b03353665  scripts/gates/check.test.cjs
b2c9958810c8a96a74192464d9a65c70046f59fd91b4ba9219bb219a8fd48492  scripts/gates/fixture.cjs
1793c9731a679a72e8ec80146f53d4c42f8ef04ba384ba009fdd2f1aac8dfee8  scripts/gates/links.cjs
ba974c558f556d443dd956188b3b72ce67eca48637e13d67c3b45fd12934c2a6  scripts/gates/links.test.cjs
7822b81e249477d50d18cea33d3611c36c09eb108d35c8f68825b359ddf1872c  scripts/gates/llms.cjs
603dbbee6ca22994283337108a69c3bd231ed1a8f11f60b690fe67c313daf580  scripts/gates/llms.test.cjs
203173e32e80e5e0250341732aa164ee0fc81eb0e2c6d9c2db3bcb84180a7b96  scripts/gates/prose.cjs
801cb71e7f1317a68b8beda7d77ec9f5f1feb9435c073ee0119a3a769f102e2d  scripts/gates/prose.test.cjs
b891e8ba263cf5d2d16d17e604dcc49406fbd5e80e1f38b2b2e85d48a07318e9  scripts/gates/repo.cjs
35a4466b99d6947b0562330aaf06ed3a615ab6021ed5f08659315efea750467a  scripts/gates/skills.cjs
0c024b4328e70633533f2865b4355765eb0860f2edfd78cb3a5d52a3c574a1c4  scripts/gates/skills.test.cjs
197a3246a1a8fb8136d85010cb80ea10819872556c283b24cc11c3598d2911e3  skills/breadth/re0-import/SKILL.md
9389751ae84d23370517d90485a0ed006889d67a2e66fdb2844c4e3b66aae9e7  skills/breadth/re0-import/agents/openai.yaml
988a2c96d1cd5c1db5315d45585be2af39ba4ca57318b3247013919b7d21f319  skills/breadth/re0-import/references/grammars.md
47cbe8a16efa350e88efde24ac3e84491dd661dd7c8e136458f961fdd300d068  skills/breadth/re0-import/scripts/guard.mjs
f3405a4e70207be04ec178dadd637e65da8f6d46ef5c0e7549ff787ce64eb2de  skills/breadth/re0-import/scripts/guard.test.mjs
6de6060da44b9bc70cf59f3d09269b8265d4660fbcf2bb0020f47205bc5a27a3  skills/breadth/re0-readme/SKILL.md
db1a0444524af1eb016c72774f2cf4d47c4a28202e4fc61bff13a5431b60a529  skills/breadth/re0-readme/agents/openai.yaml
c72319651be8104b922e80aa840d6048d61d151fd16972bf0cdb1b50c81e66c8  skills/breadth/re0-readme/scripts/audit.mjs
0ac6314d01a72cdfe9acac0d6d5e538f4e5881001d3a78b83bbda5d048c40fce  skills/breadth/re0-readme/scripts/audit.test.mjs
907cb238acf4e24a75a46a8624e7eecc8d469a6e151a5766909f30a601ac4cca  skills/breadth/re0-readme/scripts/fixtures/vibeghost-after.txt
79bd0b71dcb330abb70753a76ffd337aae98ea69cf495bc6e240449e868b4ef7  skills/breadth/re0-readme/scripts/fixtures/vibeghost-before.txt
ea4c7ee2bcf575c3ac66ad8b3861de3d84c88c10ac9d8471ba706149fe249be1  skills/breadth/re0-upgrade/SKILL.md
5e1c903ba55938d4826444726bfaec9903d7cd7fe11cef53c4cb060d6a4e3bc0  skills/breadth/re0-upgrade/agents/openai.yaml
40bca16b764968c040730899b4f3c5ee41f4317cdc84ace1ddafcdd2fe6d37a3  skills/breadth/re0-upgrade/scripts/schedule/schedule.mjs
33084beb5388a6313b9d588f3cd1cdaea6b60394e2845493e72be7b2abd6a65e  skills/breadth/re0-upgrade/scripts/schedule/schedule.test.mjs
7d5593b3c661c2d6fc39964f19de7c6dbe2bd60160844526bab3e84f9a0d3e8e  skills/breadth/re0-upgrade/scripts/upgrade.mjs
5900728c7936196fda91c5c705a57ee3991d00d4a6d6ed08d06f553c0f87fa14  skills/breadth/re0-upgrade/scripts/upgrade.test.mjs
72590911350ac26e0c24a4d8e891d26b3bab0c1c86d3586622f8bd4676ed4e78  skills/breadth/ssotize-local/SKILL.md
c9e5ba64dc188d46993fe6d8d24de017bd75a595a005cf33385ed31f19dbc457  skills/breadth/ssotize-local/agents/openai.yaml
a6eb7436cf8a1c781ca2786c3553dec62b3b18426d31d502bce98dd2723625a3  skills/breadth/ssotize-local/scripts/identity.mjs
c00821af19a5161681b40561ab6190935124de6a96a317c0242a18a1717dd2e3  skills/breadth/ssotize-local/scripts/identity.test.mjs
579325e90c9533aa5f18532bb35fffc6ebda7d882b7326cd2f62ff906de02c21  skills/breadth/ssotize/SKILL.md
cd24ee7bb30f47ebf7ac695ef3d9c32c4dd363b19a9fc23100a5b8fe68b8a4b9  skills/breadth/ssotize/agents/openai.yaml
57d675a5b3ef2558529e85ad55722593c8821b29c35071d14cff46e476e91a59  skills/breadth/ssotize/scripts/snapshot-candidates.mjs
6eb436632450c3b05437a643076ea1bf78a69c36a02840bab0ae617a887c6237  skills/breadth/ssotize/scripts/snapshot-candidates.test.mjs
b47f8079c44fa1aab492ad831f9393cade2cf7b37da79fff0760ce3e5700e56e  skills/coil/backprop/SKILL.md
d62bf1dc24db3497d50583c0bda33b22ae07e7b36209870ef4dbe26c8321a600  skills/coil/backprop/agents/openai.yaml
838bf77f0084c0fae9f4013e208c1e156aa72de4c4d561211e7594b1ea1783ca  skills/coil/catchup/SKILL.md
b3bb5916be96c7dec290de584f0419c6046818c387cfc46d0ca1694ae97efc1d  skills/coil/catchup/agents/openai.yaml
ab44651d80ff9e7aceff3eceb317ef8503c8c87919e88980d215a93222c6162f  skills/coil/nba/SKILL.md
4cf5b3ae2b13b53dc403fab9a91d5e6bbc9c0d737f3ba5e61a63d8b6206a8557  skills/coil/nba/agents/openai.yaml
4116b32a4233330be517657329acc540c701e0ce6e36cbdb8c2129d898d216bf  skills/coil/paperthin/SKILL.md
a5c719543c3a8b059898bcdaf01f992fb15e0d96a9f0c1f27b926e2242ed3e70  skills/coil/paperthin/agents/openai.yaml
2694662443191079c6418b1f5021667660cd39d296889690339b3e2ead9b970e  skills/coil/re0-loop/SKILL.md
6254c6c6ee9535400af518db84e16dbae5810dce7504400de78196aafa157a18  skills/coil/re0-loop/agents/openai.yaml
806f54e00988f86c059d45c445b705403dbd8c5aa66813890b08c3050d341a2a  skills/coil/re0-memo/SKILL.md
ae0344b01ef3800b3db9e62f671393f7ba341c9d4f2ade02722625e384eae1f8  skills/coil/re0-memo/agents/openai.yaml
d3de0e54f75ae6b2531390c3ff4b68c74492888dd6c6b562b3564d3d5357cadb  skills/coil/re0-memo/references/failure-taxonomies.md
4434a1fc40651c3be171cb754e2df9f602d54dfe746dce4be3053915cbfdf631  skills/coil/re0-plan/SKILL.md
bfb658db47b24ebbdd3e82f0a2464d61de1e1286fc3271b42fa5562210b93910  skills/coil/re0-plan/agents/openai.yaml
b699f506f72bfe359672cf0676bcdc0c28ef647cd0f5cd228f256ad20148d4d1  skills/coil/re0-tutorial/SKILL.md
5a8bf04cfadd7f5b046b7e6356a55dc9a0aaf9706c93d9b5535319ea75b99de6  skills/coil/re0-tutorial/agents/openai.yaml
c7b00f8ba6373963f57c00ec737070fd6a8416ab92e691df7f0a418f8d742f9f  skills/coil/re0-tutorial/scripts/attempt.mjs
7bc051dab3d217439ef7487030d5de2094e85822c681fbbfecd6a1e3f6faa21f  skills/coil/re0-tutorial/scripts/attempt.test.mjs
11d07a6e13e11d47fc513db03f8f2b77cfd342cab7c81a00289868e90904edd8  skills/coil/re0-watch/SKILL.md
e7765e5934857e1cff656431133a23168f669a7b86385f3eed6fd6d6d029722e  skills/coil/re0-watch/agents/openai.yaml
1e5565842deb59b71138a309dce123e30ea3721141a28ddadf3e23e87ef3ca46  skills/coil/re0-watch/scripts/goal-rearm.mjs
a46759b2bd050421c9d0e2b6f010f824a80a465e3a73a9452c83f58e1409f2a4  skills/coil/re0-watch/scripts/goal-rearm.test.mjs
edd7aa85518137d7ab4a0ed25e84c0ee231fce372991c09ffbef0c256fe33f83  skills/coil/re0-watch/scripts/wake.mjs
7c8b70ed957c65c25aa5dbabe2b5f0f8060ec2425a1dd40ad93d00fbd8bdbe1c  skills/coil/re0-watch/scripts/wake.test.mjs
0dffc73a7c746ad36b73a9e17204c921fcedac9204cc2a15b80bdb154c78f956  skills/coil/re0-work/SKILL.md
2605218508764dca29d54f809ddae3d9714bfaeabfa092da1fd1baec41898cff  skills/coil/re0-work/agents/openai.yaml
8b300c8bb808b4895c4801df37c6b49d0d1387e5df60bf9ee73608d480c2d9e4  skills/coil/re0-work/scripts/restart-handoff.mjs
19ded3be60f092b6bab69b8e2cf10edf668afa482304df521506d9bf6be7f351  skills/coil/re0-work/scripts/restart-handoff.test.mjs
a11c74257c23141226c705c34ac640117baa2eba19dd5bbb05c469d529b64bf9  skills/coil/re0-workflow/SKILL.md
7bf56660a7736bab419f019abe38390d3f16f36e6589717faf70416d433b90a1  skills/coil/re0-workflow/agents/openai.yaml
46bf7c6215f403b3e5569460efd1da68efe46165e9a04902c69e844cbd2d4a55  skills/depth/aim/SKILL.md
801b26fdedb0685389d8a21e8e7df54042f7b44e9a1b291b384803e4771846d4  skills/depth/aim/agents/openai.yaml
207ae6ac3a42020ac73b7e2ccbd66195e048c6a55ccb983ba1cf97e09ecb83f0  skills/depth/autobahn/SKILL.md
f69eca2b606bca7e9a50432b0a804257cb5039b6459b25dbd61a309287d04a9f  skills/depth/autobahn/agents/openai.yaml
a94695996b52315ff02e0b6786ffc10d69f4d0e5657b8cb09e705e195b23c518  skills/depth/crossthink/SKILL.md
8a762a4b09daa10dcf6a60bba95af65a992f47e91e9e387275ce044e6c135696  skills/depth/crossthink/agents/openai.yaml
18c770af75181677c6463e528e1774a45c8bad0dc832fe25e8ee37ae3666d964  skills/depth/debloat/SKILL.md
43af4e69fe8d6a46fb160f8887ed77a33d6699019d7c468409c0c0fd74fa72f1  skills/depth/debloat/agents/openai.yaml
605263f37de6a8948ca4213001051ad9a1c97ff36e456ea53de2ba275956daa3  skills/depth/dedash/SKILL.md
86df94a3c9d68400fbce02404fe3194d3fe053fa8164e184cbb08e800ff0daad  skills/depth/dedash/agents/openai.yaml
14a7b2c560f98ed747cfdb151ca4b1b516b82fbbbc7998c5828768a36ad81bf0  skills/depth/dedash/scripts/find.mjs
9b74309e05815f80bfb747f4545edb06b2f27b5a6ca3c9d8ee574e931b16d394  skills/depth/dedash/scripts/find.test.mjs
72d2ac3f5297ee99af84f9c2fee81e33354859444deb7cfa1096925ed015c2da  skills/depth/dedot/SKILL.md
ac2dbc1edd30bba6f58570f609fa8526fd06d1c35960de8f4123d664bba0b9ba  skills/depth/dedot/agents/openai.yaml
03c96f99fe119848035598c1767208beba7e5ade4424444d74dfcb3f251020a7  skills/depth/dedot/scripts/find.mjs
a83ae66d60883017841de2f1bace34a159891eb426cf3946955202f03154001b  skills/depth/dedot/scripts/find.test.mjs
7fa0f8cf2ecefeeecf6b1b8edc71670e3716fd76f4faba30ecaf11bdb6b7cd09  skills/depth/deid/SKILL.md
7205ca6a7b7171010796a49f878305f655cf9ea468426bacf839d403abf10281  skills/depth/deid/agents/openai.yaml
a1619e89218139395adb3459487b6c779da169842cca291f9e1ae5f6d725911c  skills/depth/deid/scripts/deid.mjs
f599e16e992d481fb15d33ba48e33c37392dd651293fed2ccc01be08828012bc  skills/depth/deid/scripts/deid.test.mjs
7b09c0806fde17e83368a0e468a62245706633f4a8d36d16abc44d35cfcb15c8  skills/depth/demock/SKILL.md
b21db37397718c36030f4950394c9f9521b8232d5e25a7a30a29c2537f0d7557  skills/depth/demock/agents/openai.yaml
93e10cb3157ebcd208f2008752b8c1e322dc5ec8cf146ab6cfb78116c4ef1c6f  skills/depth/demock/scripts/scan.mjs
de6e0458c43e280fe0ff45ba6da53b291b05384d7c2d74b08977d662e86480de  skills/depth/demock/scripts/scan.test.mjs
41dd41ef8769a2cb83e5cb5e4bfe006c6b04fddffdc677acf0d0d1b4f0816eed  skills/depth/detool/SKILL.md
b862c5e520cd54ed1aebf5e830be501b656a2b3efe46bf0b2027e943ce57058e  skills/depth/detool/agents/openai.yaml
28138108789b2f94f732abd084ee4d9a4e5a536aebe28c75129488a902331ee3  skills/depth/elon/SKILL.md
a2de2c1d6a9de90dcd855a5bfb8ea5d0856fc37896f8e718b6d633a056bd4121  skills/depth/elon/agents/openai.yaml
9f5a59214aaf76b79f2e4cf84a35e42d401d348cf30b1719d824c1f6870cfd14  skills/depth/elon/scripts/ledger.mjs
839816d38bc69c218fea29b8024d7a4700df5bc6f0bb308915cde626573359bc  skills/depth/elon/scripts/ledger.test.mjs
86ac7db7ecc3eda237586eb54a4ff488da2e624c6837d2f1712bdc7d38b9e02a  skills/depth/elon/scripts/table.mjs
80b8a15f3f1d65636481c2aac079ff88a9669a388895df9def088f209f4c881c  skills/depth/elon/scripts/table.test.mjs
f73e7cc2706102fdfe3ba6f5667344b65284405fdf9922497898a22960cefbba  skills/depth/factchk/SKILL.md
45a4473c4cea88b0bcf2ec340602d980c88c93ffdab6e69964014739d93f9518  skills/depth/factchk/agents/openai.yaml
25ea20820840e0b6c59cfae0bd0a9617e3a1c3caff0a3fda3e872b4f94d2545a  skills/depth/hate/SKILL.md
5c9bc4869447bf2dc6857331f5f2cd871c67688cb3fac99e27f0a89cfeead4cd  skills/depth/hate/agents/openai.yaml
d68b0e67c5d28a98c4d39ef2a8506cb1bf42f4343921a49f15ae6e476f8e717a  skills/depth/macrothink/SKILL.md
142a67295090ac8e6451cc031e9dac949f4e55f7773f9902fbe506f7c55c5ad8  skills/depth/macrothink/agents/openai.yaml
054d7fe89da9410b25ec4caab12698ef9fcfea5ac2d33e3119496533d32f0cb5  skills/depth/mandela/SKILL.md
1945a406719c57da026d05f88b123f68169a62e9bf69411b8095d01f122c499a  skills/depth/mandela/agents/openai.yaml
e550510c7234d8efabd6fd63d788d43bcdd2f9ab231ef2acc1d0bcc28c659bf3  skills/depth/modelchk/SKILL.md
d0813056b67a9b7afa9cf874f82ba7824eea706db8b2168e37781f1ee8b0dc7a  skills/depth/modelchk/agents/openai.yaml
f0a0285836b8b7362ee9f5ab33bae5d1e2e78b98ace62800bae0e682ace65294  skills/depth/re0-decide/SKILL.md
5b7db975a37d59afe64038a03b3a844ee4d9748c2eefbabd118f70064b9a9404  skills/depth/re0-decide/agents/openai.yaml
51468410e7f2064cecd658493ddc017513cd2c7a8218621ff019e4afd4cef07c  skills/depth/re0-decide/references/rendering-contract.md
c979352b4856c2ff0543a5fd2b72c33faf7071edbe20d0392b6a0bdd7f7235b2  skills/depth/re0-decide/scripts/render.mjs
2d4e4d1b5c19cacab0a95cb0f1c8994bf7c7ff6ae626615787981443547c4c0f  skills/depth/re0-decide/scripts/render.test.mjs
c5e754552a00ec6033b57bc5bb8143a730ef69239454104c856616784f3ca8f8  skills/depth/re0-git/SKILL.md
a46f64c017f45dd164fb650af3a9cc96af71efb49983f02acae2b99098679e40  skills/depth/re0-git/agents/openai.yaml
af39e3e021c7252723c316f92af0ce93541e6f8b22a87dd036c30c37c72cf2ea  skills/depth/re0-git/scripts/rebuild.mjs
0d3f55d43f820f8d57c3a85efce06b2fb5fb2b83f57b5e92c7849a32bd330fa8  skills/depth/re0-git/scripts/rebuild.test.mjs
1ac67ed0bfd259a57cec78f08c16c1099c13fa0f8582efc63253cbcc3d8d25a3  skills/depth/re0-merge/SKILL.md
3155a137b614869f564d0a04950115a26903cb8ec8aadb8bb80f432ec5e840c8  skills/depth/re0-merge/agents/openai.yaml
7d85f647d932dda564cd183abeda328f4266c0416c503cb3fb08a4df0256aeb1  skills/depth/re0-order/SKILL.md
3bc2172bb02ff858a59b673a10126f7a6d40c1526cb81446fdea3d8c4eb5b6d2  skills/depth/re0-order/agents/openai.yaml
c982a9ea54938c16fd7a33c8f5aa8aef982a8e5bd551a7ac22f454b6fe8e1988  skills/depth/re0-order/scripts/same-set.mjs
bab4b0ffd89ad32cc4bdf85524a488ea36091ee3021edfbeb997304a27bf8667  skills/depth/re0-order/scripts/same-set.test.mjs
418a6e3b667d47b23183f0f2849e7bab25ac9db33b58403ac6bdf9f6ebe42c12  skills/depth/re0-release/SKILL.md
56a968155d156a15dafd6cc498ca60c7d2312247a0d7f0d22f1ac9dfbef4e9af  skills/depth/re0-release/agents/openai.yaml
5341e4953724f7b2b125636331b4c0e99f72bf45c134b05100552cfc0f6cf4ff  skills/depth/re0-squash/SKILL.md
e564cc6eb0ef8ad692b64a0ae434ee394b93471a1f28398f264151e03bf16130  skills/depth/re0-squash/agents/openai.yaml
6285a98efc9241ed9f88a9d698b9ab17c8820fd720d62ee38aeb95abddd24b71  skills/depth/re0-squash/scripts/squash.mjs
420e0d101ec371924f11ce556879ee80df42feaa06d0592cc783ff4c43eac011  skills/depth/re0-squash/scripts/squash.test.mjs
c4b8e9e58f3bfb1cfdc00749b781cfd3b0727cd931b7cfb9c892604feebfa708  skills/depth/re0-style/SKILL.md
9b474aa55e81d124f1f90aee9f269288dbde74238b16088432079a167153bdb5  skills/depth/re0-style/agents/openai.yaml
0ec4e74d8cff363252f1d7e8b5b665e3b7a45fd9025287bc044c77e19f41ee80  skills/depth/re0-style/scripts/scope.mjs
9939c592c51c394f4ab9aa30d4e9bd20104e85ed42f003da23c39f76affdfebd  skills/depth/re0-style/scripts/scope.test.mjs
09ba34e2d78272a57ef59d10233d3d31e5eb9ef65bbddc3538697c245ab34d42  skills/depth/re0/SKILL.md
6821edcf9d32129d183aadd45cadfa2326d12f35ac42fd696358b77ca6ff883e  skills/depth/re0/agents/openai.yaml
836552fb9c3d7cb02e4c7af72702cb757a064f640b82578b8a6fc22106e317a2  skills/depth/re0/scripts/unwrap.mjs
772f294bdeb1be142232ab917ccb1275d5eb26fd7e2faf9e9acc0657de879b87  skills/depth/re0/scripts/unwrap.test.mjs
3bcf8b3d107e54aec5e05be18e738b5a768eb35c853fdb89a0639772c11f7402  skills/depth/readback/SKILL.md
76e88957dbb436df15ca787e0f09212478e95ed2aaad09282dcc3517a560a646  skills/depth/readback/agents/openai.yaml
a65b71eb0d72e7be5330206676092aa52957aa7315da81fb174e4b462db8d30b  skills/depth/scopechk/SKILL.md
7c324d3cf4cb9dc41853eb78019625a098bf0394a09c7e38f441d3479139dee2  skills/depth/scopechk/agents/openai.yaml
15fc61158846efc5292907099862ed6261ae334c76af45c525b8d0230dd79718  skills/depth/shower/SKILL.md
fd5f29aca90289e19ae3f7e01b10552164472ec43973b00ffb2383f23d17dcf0  skills/depth/shower/agents/openai.yaml
c99f69d00cfee44063f4d3a72a75c70b5128250831de4bd10db5ba8d002b2eb8  skills/depth/sip/SKILL.md
cf59111bded507c68d25fb2e4e48e28c54157985e05d2e6ba6814b0e20d214b0  skills/depth/sip/agents/openai.yaml
6e78253ebf6af0e63bfbaac813d1828d5134fd90fe6b1d7b1d25ca2461726d09  skills/depth/whychk/SKILL.md
e0f178a7db4806cd1784d66487649036cddb0a38b43a615744e0d31838af4fdc  skills/depth/whychk/agents/openai.yaml
674a5c1fbb909f04b4552a817f804abbcca877b14d28dde2b85a7105dc510856  skills/mesh/multithink/SKILL.md
340174272959beb077e65341c7dc1231600df5b9f9f3505636862da1da33f912  skills/mesh/multithink/agents/openai.yaml
fe221e6dab2bf3bef2bd369abf336ccaa5031fa60ab279467ee3f44ba97f9ab4  skills/mesh/multithink/scripts/segments.mjs
c364cad31c4ccec4c5768d9c34cd9a2620ff36841faaa8c664fe9b85cd4a4ea7  skills/mesh/multithink/scripts/segments.test.mjs
```
