# 0007. Development workflow, CI, releases and project management

- **Status:** Accepted
- **Date:** 2026-11-24
- **Updated:** 2026-11-29: milestones after M8, releases are currently 0.x, mutation testing scheduled; 2026-12-27: the pnpm hash on npm updates

## Context

After M0 the project needs a workflow that scales past a single bootstrap session: protected `main`, PR-based changes, strict and uniform formatting and lints enforced both locally and in CI, secure and cached CI, a repeatable versioning and release process, and issue/milestone tracking. The repository is private on a plan that supports rulesets, has one maintainer, and commits are SSH-signed.

## Decision

### Branches and repository settings

- All changes go through PRs from `<type>/<short-name>` branches. **Squash merge only**; the squash commit uses the PR title (a Conventional Commit, checked by the `pr-title` workflow) and the PR body.
- **`main` ruleset:** PR required (0 approvals, single maintainer), required status checks `ci-ok` and `pr-title`, linear history, signed commits, no force-push, no deletion.
- **Tag ruleset (`v*`):** only repository admins may create, update or delete release tags.
- Settings: delete branch on merge, auto-merge allowed, wiki off. Actions: read-only default `GITHUB_TOKEN`, Actions may not create or approve PRs, actions must be pinned to full commit SHAs. Dependabot alerts and security updates enabled.

### Formatting, lints and hooks

- **treefmt** (`treefmt.toml`) formats everything: rustfmt, nixfmt, taplo, and Prettier for Markdown/YAML/JSON/TS/Svelte. Prettier is the frontend's locked version, so editors, hooks and CI agree.
- **Rust:** clippy `pedantic` plus restriction lints (`unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro`, `undocumented_unsafe_blocks`, `allow_attributes_without_reason`), rustc lints (`unreachable_pub`, `rust_2018_idioms`, …), `missing_docs` and no printing in `core`; `cargo shear` for unused dependencies; rustdoc with `-D warnings`. This supersedes the lint paragraph of ADR-0001.
- **Frontend:** `typescript-eslint` strict-type-checked + stylistic, stricter `tsconfig` flags, `svelte-check`, Stylelint; warnings fail like errors, as in Rust.
- **Hooks** via `git-hooks.nix`, installed by the dev shell:
  - `pre-commit`: treefmt, typos, statix, deadnix, actionlint, zizmor, merge-conflict and private-key detection;
  - `commit-msg`: convco (Conventional Commits);
  - `pre-push`: `just lint-rust test` and `just lint-ui test-ui`, each only when the pushed commits change files it covers (Rust crates and workspace files; the frontend, design tokens and their docs).
- Hooks need `node_modules` and the cargo registry, so they are not run inside the Nix sandbox; CI runs the same hook set with `pre-commit run --all-files`.

### CI

- **One entry point:** every job runs `just` recipes, the same ones developers run; the workflows only set up tools, caches and artifacts. `just check` runs locally what CI checks (except the Nix build, `just nix-check`). Recipes that differ by platform are defined per OS (`[linux]`/`[windows]`), so the workflows carry no package lists or test flags. Release packaging is `just dist-cli`, `dist-agent`, `dist-app`, `dist-checksums` and `release-notes`, run by `release.yml` and `app-bundles.yml` from the tagged commit; re-running a release for a tag older than these recipes needs the workflow of that time.
- `ci.yml` jobs: `hooks` (`just hooks`), `clippy` (`just lint-rust`: Linux workspace, Windows core+cli), `test` (`just test-ci`: Linux instrumented nextest with coverage summary and the whole workspace; Windows core+cli), `frontend` (`just lint-ui test-ui ui-build deny-ui`), `deny` (`just deny`), `nix` (`just nix-check`), `android-agent` (`just build-agent check-agent`), `docs`, and `ci-ok`, which fails unless every job succeeded and is the single required check.
- **Security:** all third-party actions pinned by SHA with a version comment, `permissions: {}` at workflow level and minimal per-job grants, `persist-credentials: false`, untrusted values passed via `env:`, no `pull_request_target`, zizmor (online audits in CI) and actionlint on every change.
- **Caching:** `Swatinem/rust-cache` per job type, `nix-community/cache-nix-action` keyed on the flake (and `Cargo.lock` for builds), the pnpm store via `setup-node`, prebuilt tools via `taiki-e/install-action`. Caches are saved only from `main`; PRs restore but never write, so they cannot evict or poison main's caches. A key that matched is never saved again, so the key covers everything that changes what a job builds (for Rust tests, the commands `just test-ci` runs); `main` deletes superseded Nix and Rust caches to stay under the 10 GB repository limit. Runs on PR branches are cancelled when superseded; runs on `main` are not.
- **Speed:** Nix jobs use lean dev shells (`.#ci` for hooks and docs, `.#android` for the agent) instead of the full developer shell, so they download and cache well under half as much. CI builds without debug info (`CARGO_PROFILE_DEV_DEBUG=0`). The agent's `target/` is cached with `actions/cache`, saved from `main` only.
- **Selective jobs:** a `changes` job decides per pull request whether the slow `nix` (flake check, CLI package) and `android-agent` jobs are needed: only when the flake, Cargo manifests or lockfiles, the toolchain, the `justfile`, the CI workflow, or non-Rust files of the packaged crates change (plain `.rs` changes are already built by clippy and test). Pushes to `main` always run both, so caches stay warm and nothing slips into a release. `ci-ok` accepts `skipped` for these jobs.
- **Dependency updates:** Dependabot (cargo, npm, GitHub Actions, nix) weekly, grouped, with a 7-day cooldown. `just update-flake` is the manual fallback for `flake.lock`. Dependabot does not update the flake's `pnpmDeps` hash, so its npm PRs need `just pnpm-hash` run and pushed to their branch ([ADR-0026](0026-desktop-app-distribution.md)).
- **Docs site:** on `main`, once `ci-ok` passes, the `pages` job publishes the site the `docs` job built to GitHub Pages ([ADR-0008](0008-documentation-and-editor-tooling.md)). It is not part of `ci-ok`, so pull requests never wait for it.

### Versioning and releases

- One SemVer version for all crates and `ui/package.json` (`[workspace.package] version`). Releases are currently `0.x` ([ADR-0027](0027-project-direction.md)); breaking changes bump the minor version (git-cliff `[bump]`). Each milestone ends with a minor release (M0 → `v0.1.0`, M1 → `v0.2.0`, …); fixes are patch releases. The catalog schema version is independent (docs/schema.md).
- `just release [version]` on an up-to-date `main`: computes the next version from commits, bumps versions and `CHANGELOG.md`, opens the PR `chore(release): vX.Y.Z`.
- After merge, `just tag` creates an SSH-signed annotated tag on the release commit and pushes it.
- `release.yml` verifies the tag signature against `.github/allowed_signers` **read from `main`**, checks that the tag is on `main` and matches the workspace version, builds the CLI (Linux, Windows) and the Android agent, publishes `SHA256SUMS` and git-cliff notes linking the source tag. `0.x` releases are marked pre-release.

### Project management

- Issue forms (bug, feature, task); blank issues disabled. Labels: `type:*`, `area:*`, `priority:p0`–`p3`, `blocked`, `needs-decision`, `dependencies`.
- One GitHub milestone per milestone (M1–M8 from the spec, M9 onwards from [ADR-0027](0027-project-direction.md)) with its acceptance criteria and target version. Detailed issues are written when a milestone starts; later milestones have a single tracking issue until then.
- A GitHub Projects board (Todo / In progress / In review / Done) tracks open work.

## Consequences

- Nothing reaches `main` without green CI and a signed, conventional, reviewed-by-PR commit; the changelog is generated, not written by hand.
- Releases need no stored secrets; only an admin with the signing key can publish.
- Since the repository became public (2026-11-24), CodeQL, secret scanning with push protection, immutable releases and build-provenance attestations are on, all free for public repositories. CodeQL runs from `.github/workflows/codeql.yml` on pushes to `main` and weekly, not on pull requests, which CI already gates. Third-party coverage services are still not adopted.
- Mutation testing (`cargo-mutants`) is scheduled for M8 ([#189](https://github.com/Xaron11/symbolon/issues/189)).
