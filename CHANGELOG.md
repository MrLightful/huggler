# Changelog

## Unreleased

### Changed

- Managed worktrees use short dictionary names by default. Hosts can supply a custom dictionary or request an exact directory name. [#74](https://github.com/MrLightful/huggler/pull/74)

### Removed

- Huggler Desktop moved out of this repository. This repository ships the Rust SDK and its bindings. [#71](https://github.com/MrLightful/huggler/pull/71)

## [0.1.0](https://github.com/MrLightful/huggler/compare/v0.0.1...v0.1.0) (2026-12-19)


### ⚠ BREAKING CHANGES

* **api:** add native Codex context compaction ([#97](https://github.com/MrLightful/huggler/issues/97))
* **api:** add cross-project thread launch ([#96](https://github.com/MrLightful/huggler/issues/96))
* **api:** Rust callers using HugglerOptions struct literals with the application feature must set agent_repository_access or use ..HugglerOptions::default(). Exhaustive Error matches must handle RepositoryRateLimited and RepositoryHeadChanged.

### Features

* add bounded queued message reads ([b22a8d7](https://github.com/MrLightful/huggler/commit/b22a8d7e21c39e8d21f6505cb8db73dcdf28ac0b))
* add exact-number GitHub pull request lookup ([#90](https://github.com/MrLightful/huggler/issues/90)) ([abeea9f](https://github.com/MrLightful/huggler/commit/abeea9f5c322a30f6a67749b04bae55c5ae40a08))
* add history pages with run activity ([3b2711b](https://github.com/MrLightful/huggler/commit/3b2711b172b579467cbda2dc2235aa8ef7861e92))
* add opt-in conversation title generation ([39d9551](https://github.com/MrLightful/huggler/commit/39d9551576ac941a44da2693ba79cc064b8c46b1))
* add opt-in conversation title generation ([f75b065](https://github.com/MrLightful/huggler/commit/f75b0653677c4e364a724326e175f6245873cba7))
* add project-scoped Codex MCP settings ([#95](https://github.com/MrLightful/huggler/issues/95)) ([e40b7da](https://github.com/MrLightful/huggler/commit/e40b7da430717183ec3a704fff98f9f985a67792))
* add shared SSH connections and retry-safe worktree launches ([cf7181a](https://github.com/MrLightful/huggler/commit/cf7181a913bb07681a430ea045739ed1ff29c034))
* add shared SSH connections and retry-safe worktree launches ([0615050](https://github.com/MrLightful/huggler/commit/061505048dded12ac5f7c0f4dcaab5eb09d4deda))
* **api:** add agent conversation, worktree, and GitHub tools ([#91](https://github.com/MrLightful/huggler/issues/91)) ([34d1cb4](https://github.com/MrLightful/huggler/commit/34d1cb40bf77a8f09dc2e14c4b6b5489aeaee099))
* **api:** add cross-project thread launch ([#96](https://github.com/MrLightful/huggler/issues/96)) ([62313f5](https://github.com/MrLightful/huggler/commit/62313f5347f182b8e73bfbc185a11a8fb4d7c377))
* **api:** add native Codex context compaction ([#97](https://github.com/MrLightful/huggler/issues/97)) ([4b71369](https://github.com/MrLightful/huggler/commit/4b713691fc1ba7e93140ae63b0c4dd3ce63c1a57))
* archive and restore conversation worktrees ([b2b80cb](https://github.com/MrLightful/huggler/commit/b2b80cbd7838aa46d2876935d1c76c3f5a437679))
* connect Huggler to Railway Cloud Agents ([92efa78](https://github.com/MrLightful/huggler/commit/92efa78f456e8f181dacf1923b4827a99a595bae))
* manage the worktree lifecycle in Huggler ([f1adde6](https://github.com/MrLightful/huggler/commit/f1adde625f0d4f4faa8efaf9984a620017b90345))
* manage worktree cleanup and build caches ([74a211c](https://github.com/MrLightful/huggler/commit/74a211caafb78292a416f2c3bd1aaacfcba8f244))
* prepare the unscoped huggler npm package ([505df20](https://github.com/MrLightful/huggler/commit/505df200f0d36c1a26ff611bbc0e7e9bb40fb3f0))
* retrieve provider usage limits ([#92](https://github.com/MrLightful/huggler/issues/92)) ([91d3a63](https://github.com/MrLightful/huggler/commit/91d3a630807d47ebf2740261065bd578a1dca7b6))
* support host-supplied developer instructions ([#89](https://github.com/MrLightful/huggler/issues/89)) ([cb4db30](https://github.com/MrLightful/huggler/commit/cb4db30b45182d467d8216c8a8b3b3ee55f216d8))
* support Windows x64 in the npm SDK ([412a90e](https://github.com/MrLightful/huggler/commit/412a90e341e8b8c9b6c2ebbf346ed1afe4aedd28))


### Bug Fixes

* **bindings:** restore license notice generation ([3079135](https://github.com/MrLightful/huggler/commit/30791359e9df3dbc02992e58fa469d5d31fed9eb))
* clear worktree lifecycle Clippy errors ([0e422a0](https://github.com/MrLightful/huggler/commit/0e422a0f3144ae9d614c041453086dfa67c0b96e))
* clear worktree lifecycle Clippy errors ([e340b99](https://github.com/MrLightful/huggler/commit/e340b99b90a457c8912f94cef068edbfee106fe5))
* **node:** harden npm package qualification ([799eebe](https://github.com/MrLightful/huggler/commit/799eebee8cceeb8cee36fc03aeffa20648157627))
* preserve graphemes in generated titles ([cb48061](https://github.com/MrLightful/huggler/commit/cb48061a9e3ee64bd8f3e24d35b8dbf6ecbba353))
* recover undelivered Codex prompts after Stop ([f03cc78](https://github.com/MrLightful/huggler/commit/f03cc78f028324d74d9c20c3d2acb571b99a57b4))
* recover undelivered Codex prompts after Stop ([625762b](https://github.com/MrLightful/huggler/commit/625762b8e4692fe403956afc5a37c509a9d772cc))
* reduce live activity preview latency and memory ([2304deb](https://github.com/MrLightful/huggler/commit/2304deb83f933236707b93e76dc109f9c102394a))
* reduce live activity preview latency and memory ([3099430](https://github.com/MrLightful/huggler/commit/309943037955e8e08fa1eb58c32981c1dfcb6212))
* restore and update T3 Code upstream review ([3548c74](https://github.com/MrLightful/huggler/commit/3548c74b1b4ded07ccd745da8b8d68ee903580c6))
* synchronize binding locks with the core crate ([60df696](https://github.com/MrLightful/huggler/commit/60df69670147139cedaeb655b79b3aea5bfcb986))
* verify Codex prompt delivery before replay ([59d8a68](https://github.com/MrLightful/huggler/commit/59d8a6830ba3e904dd6637a4690813e64a8599ab))


### Performance Improvements

* speed up literal history search ([126cba8](https://github.com/MrLightful/huggler/commit/126cba808578fab8840b0712cea79d077d673691))

## [0.0.1](https://github.com/MrLightful/huggler/releases/tag/v0.0.1) (2026-11-26)

### Added

- Initial crates.io release of the Huggler Rust SDK for in-process coding-agent orchestration.
- Durable conversations with named provider instances, history, restart recovery, and runtime controls.
- Host-configurable storage, Git worktree management, GitHub pull request operations, and attachment support.
- Optional application integrations and the `hugglerd` machine service.
