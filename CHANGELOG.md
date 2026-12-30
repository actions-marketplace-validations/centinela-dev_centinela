# Changelog

All notable changes to Centinela are documented in this file.

## [Unreleased]

### Changed
- **Native learning runs (`rust/crates/centinela-cli`, `rust/crates/centinela-ai`):** `--learn`, the weekly learning PR, `/centinela learn` and the `centinela: learn` label now run in the Rust binary. The Action keeps setting up Node.js for learning runs until it pins a release that includes this change, because the pinned v2.0.1 binary still runs them on Node.

### Security
- **Private repositories in shared memory (Rust engine):** a learning run stops when it cannot read the repository, and unknown visibility counts as private. Rules shared from a private repository no longer carry its name in `stats.byRepo` or `id`, and a rule whose `pattern` names the repository stays local. Entries already in a shared store are not rewritten, so remove old names by hand.
- **Other spellings of private names (Rust engine):** a rule from a private repository also stays local when its text or paths still name the repository after redaction, such as `SecretBillingTable`, `SecretBilling2Client` or `src/secret_billing/**` for `secret-billing`. Rule text is read as written and with a quoted regex's class escapes, `[Ss]` pairs and `{n,m}` removed. A one-word name counts only as whole words; a longer name also counts inside other words and across them, so a generic one keeps more rules local. An `id` or `pattern` is also read as a regex: class escapes, `[Ss]` pairs, and `?`, `*`, `+` and `{n,m}` after a letter, with every optional letter kept or dropped together. Other regex constructs are not interpreted.
- **`learnings.privatePatterns` (Rust engine):** also checks a rule's `id` (except generated `learned-<hash>` ids) and `pattern`, including the pattern without its escapes. A private pattern that does not compile now keeps every rule local, instead of being searched as literal text; the log names only its position in the list.

### Fixed
- **Learning runs never write over rules they could not read (Rust engine):** an unreadable or invalid local or shared store, or unreadable review comments, now stops the run before any write. Rules routed to a stack the repository does not use are added to that stack's shared file instead of replacing it, and a stack rule stays in the repository when no stack is active.
- **Stores and hubs that would lose data (Rust engine):** a run stops before any write when a store has no `learnings` but has keys the store does not use, its `glossary` is not an object, or its `learnings` or `suppressions` is not a list or holds an entry that would be dropped. So does a missing shared file when the hub repository or ref cannot be read, which GitHub also reports as 404.
- **Runs that cannot share (Rust engine):** with `shareScope: off`, or a private repository with `public-only`, the hub is read only so its rules count as existing, and a failed or invalid read is a warning instead of stopping local learning.
- **One view of the hub (Rust engine):** a learning run compares new rules with the hub rules a review of the repository applies: active ones for its stacks, from `global.json` and its stacks' files, the last layer winning. A new rule is skipped when the one with the same `id` has the same text, pattern, paths and severity, or, for a rule held local for privacy, the same text. Otherwise a rule bound for the repository is kept as a local override, under the hub's `id` when the hub stored it hashed. The log gives only the number skipped.
- **No second copy in the hub (Rust engine):** a rule is not added to a hub file when any hub file the run read already has its `id` or its text. It is skipped when the hub already gives the same rule here, or retired or suppressed it; otherwise it stays in the repository. In runs that can share, the model is also told which hub rules were retired or suppressed, and not to propose them again for sharing.

## [2.0.1] - 2026-12-29

### Security
- **Upgraded bundled SQLite (`rusqlite 0.44.0` / `libsqlite3-sys 0.41.0`):** addresses `RUSTSEC-2026-0459` (`CVE-2026-119375`) in `centinela-server` with SQLite `>= 3.54.0`.
- **Confined MCP config reads and capped stdio frames (`rust/crates/centinela-cli/src/mcp.rs`):** `centinela_check_config` now rejects paths or symlinks escaping the containing git repository/workspace root and enforces a `256 KiB` file cap; `stdin` JSON-RPC line buffering is capped at `1 MiB` (returning `-32600` and draining cleanly through `\n`).
- **Config files in the MCP server (`rust/crates/centinela-cli`):** `centinela_review` and `centinela_doctor` now read their config, whether passed as `config` or the default `.github/centinela.json`, like `centinela_check_config`: it must be inside the git repository that contains `dir` and at most 256 KiB, and a relative `config` starts at `dir`. A config or link that leads outside the repository is now an error in these tools; `centinela review --config` and `centinela doctor --config` still accept any path. The repository root is now found from its `.git` entry, so repository config or `GIT_DIR` cannot widen it, and a repository located only through `GIT_DIR` and `GIT_WORK_TREE` may have its config refused, or ignored in favor of the defaults, by these three tools.

### Changed
- **Local git calls (Rust CLI, MCP server and Node CLI):** review, context graph and doctor now run git through one helper that ignores several repository-supplied settings and embedded bare repositories. A bare repository is used only when `GIT_DIR` names it, so a `--base` review started inside one now needs `GIT_DIR=.`. Textconv diff drivers are no longer applied to reviewed diffs, submodules are shown as commit changes whatever `diff.submodule` says, and a review no longer refreshes the Git index. On Windows, the Node CLI finds `git` and the other tools it runs through `PATH`.

### Fixed
- **Graceful `SIGTERM` shutdown (`rust/crates/centinela-server/src/main.rs`):** handles `SIGTERM` alongside `SIGINT` with bounded request draining so Docker, Kubernetes, and systemd shut down cleanly without cutting SQLite WAL checkpoints short.
- **MCP protocol negotiation & `doctor` deduplication (`rust/crates/centinela-cli/src/mcp.rs`, `rust/crates/centinela-cli/src/doctor.rs`):** negotiates `2025-11-25`, `2025-06-18`, and `2024-11-05` (omitting `structuredContent` for `2024-11-05` clients), reuses `centinela_ai::providers` in `doctor`, and fixes the stale Node requirement notice.
- **Conditional Node/SDK setup in `action.yml` and reusable workflow cleanup (`action.yml`, `.github/workflows/reusable-centinela.yml`):** skips `actions/setup-node` and `npm ci` on native Rust PR/issue/WIF runs (running them only for learning runs or `CENTINELA_ENGINE=node`), hides `GITHUB_MODELS_TOKEN` from delegated Node runs, and removes `github-models-token` forwarding from `reusable-centinela.yml`.

## [2.0.0] - 2026-12-29

### Added
- **Native Rust GitHub Action (`action.yml`, `rust/`):** Centinela now runs PR triage, issue triage, AI reviews, commands, and conversations on the compiled `centinela` binary (`CENTINELA_ENGINE=rust`), downloaded with fail-closed SHA-256 checksum verification against pinned release digests.
- **Native CLI, embedded `tree-sitter` context graph, and MCP server (`rust/crates/centinela-cli`, `rust/crates/centinela-context`):** single-binary `centinela init`, `doctor`, `check-config`, `review` (deterministic + `--ai`), and stdio JSON-RPC 2.0 `centinela mcp` server with symbol/caller context graphs.
- **Self-hostable `centinela-server` (`rust/crates/centinela-server`):** Axum + bundled SQLite metadata-only server exposing `/healthz`, `/v1/events`, `/v1/events/summary`, `/v1/check-config`, and constant-time HMAC-SHA256 `/webhooks/github`, plus GitHub Actions OIDC verification.
- **`@centinela/contracts` (`packages/contracts/`):** zero-dependency `Apache-2.0` package exporting `centinela.schema.json`, `run-event.schema.json`, TypeScript declarations, `buildRunEvent`, `summarizeUsage`, `estimateCostUsd`, and `validateRunEvent`.
- **Multi-target release pipeline and Homebrew formula (`.github/workflows/release.yml`, `packaging/homebrew/centinela.rb.tmpl`, `scripts/pin-action-checksums.mjs`):** reproducible builds for Linux (`x86_64`/`aarch64` musl), macOS (`arm64`/`x86_64`), and Windows (`x86_64`), with `SHA256SUMS.txt` and `actions/attest-build-provenance`.

### Breaking Changes
- **Retired `github-models` provider in v2:** `ai-provider: github-models` and `github-models-token` are retired in the native engine and leave AI off with a warning; use BYOK (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`) or Anthropic Workload Identity Federation, or stay on `@v1` (`releases/v1`).
- **Fail-closed binary verification in `action.yml`:** `action.yml` verifies pinned SHA-256 digests before extracting or running the native binary and never falls back to unverified downloads.

## [1.16.4] - 2026-12-28

### Security
- **Images, HTML and mentions in comments (`src/lib/core.mjs`, `src/lib/ai.mjs`, `src/lib/conversation.mjs`, `src/lib/issues.mjs`, `src/lib/learnings.mjs`, `src/lib/render.mjs`):** fixed several ways in which text written by a model, or a file name, could still show an image, raw HTML or a mention in a comment. Code spans are now found the way GitHub finds them, a backtick without a pair or a link left open is escaped so it cannot affect the text after it, and a file name stays in one code span. The native engine gets the same fix.

### Fixed
- **Retired OpenAI and Gemini default models (`src/lib/providers.mjs`, `src/lib/ai.mjs`, `src/centinela.mjs`):** the defaults are now `gpt-6.2-sol` (deep) and `gpt-6-luna` (fast) for OpenAI, and `gemini-3.8-flash` (deep) and `gemini-3.5-flash-lite` (fast) for Gemini. OpenAI shut down `gpt-5` on 2026-12-11 and retires `gpt-4.1-mini` on 2027-01-14; Google has routed `gemini-2.5-pro` and `gemini-2.5-flash` to the new defaults since 2026-12-01. Set `ai.model`, `ai.fastModel` and `ai.verifierModel` to keep fixed models. On OpenAI's own API, GPT-5.6 and later get 25,000 output tokens, because reasoning counts as output; compatible servers keep the previous limit. Verifier, triage and reply calls ask for `low` reasoning on the models that document it.
- **OpenAI and Gemini prices (`src/lib/providers.mjs`):** added the new models, added `gpt-6-sol`, `gpt-6.1-sol`, `gpt-6.1-terra` and `gpt-5.5-pro`, corrected `gpt-5.5` and `gpt-5.6-sol` ($5/$30), `gpt-4.1` ($2/$8), `gpt-4o-mini` ($0.15/$0.60) and the cached input of `gpt-4.1-mini`, and counted OpenAI cache writes in the recorded cost and in the `ai.maxCostUsdPerReview` estimate. The native engine gets the same prices.
- **Tool calls in the agentic explorer (`src/lib/ai.mjs`, `src/lib/providers.mjs`):** calls past the limit of 4 per step now get a "skipped" result, since a provider can reject a turn with unanswered calls, and Gemini tool results carry the id of their call. On OpenAI's API the explorer turns reasoning off for the models that allow it, and is skipped for those that cannot call tools over chat completions, such as `gpt-6.2-sol`.
- **AI reviews when a helper call fails (`src/lib/ai.mjs`, `src/centinela.mjs`, `src/cli-review.mjs`):** a failed explorer call no longer stops the review, which goes on without its context and keeps the cost already paid. The log now says when the verifier answer was truncated, empty or unreadable.
- **Learning runs (`src/lib/learnings.mjs`):** their recorded usage includes cache reads and writes.

## [1.16.3] - 2026-12-28

### Fixed
- **Pull request checkouts started by a comment (`src/lib/workflows.mjs`, `src/lib/render.mjs`):** `workflow-pr-target-checkout` now covers `issue_comment` workflows, which run with the base repository's token and secrets. Fetching `refs/pull/N`, `pull/N/head` or `gh pr checkout` blocks, and a `ref` computed in an earlier step needs a maintainer. Before, only `pull_request_target` and `workflow_run` were checked.
- **Actions in the workflow checks (`src/lib/workflows.mjs`, `src/centinela.mjs`, `src/cli-review.mjs`):** changed `action.yml` files get the script injection, pull request checkout and pinning checks. Before, moving a step from a workflow to a composite action hid it from them.
- **Canonical Apache-2.0 license detection (`LICENSE`, `NOTICE`, `package.json`):** restored the verbatim Apache-2.0 license text (including the `APPENDIX`) and moved the copyright notice to `NOTICE`, so GitHub and SPDX scanners recognize the repository as `Apache-2.0`.
- **Dated Gemini pricing (`src/lib/providers.mjs`, `src/lib/ai.mjs`, `src/lib/run-event.mjs`, `src/centinela.mjs`):** added explicit pricing for `gemini-3.8-flash` (`$0.75/$3.75` through `2026-12-31`, doubling to `$1.50/$7.50` with `0.1x` cache reads starting `2027-01-01T00:00:00Z`) and `gemini-4-helium` (`$1.50/$7.50`), threading injected timestamps into cost estimation so `ai.maxCostUsdPerMonth` and cost telemetry do not undercount Gemini spend.

## [1.16.2] - 2026-12-25

### Security
- **Explicit secrets instead of `secrets: inherit` (`.github/workflows/reusable-centinela.yml`, `src/cli-init.mjs`, `examples/centinela-execute.yml`):** the reusable workflow declares its four optional secrets, `centinela init` passes them by name, and the Tier 2 example passes none because it uses none. Callers that still use `secrets: inherit` keep working.
- **Strict federation rule (`README.md`, `README.es.md`):** documented a condition on `workflow_ref` and the `workspace:inference` scope, so another workflow in the same repository cannot use the Claude rule.

### Fixed
- **Complete bug reports flagged as incomplete (`src/lib/checks.mjs`):** the bug report check now accepts GitHub's default "What happened?" field as the expected and the actual result, longer field names such as "Actual behavior and output", and fields titled in bold. Before, a fully answered form with any of those got `needs-info` for data the form never asked for.
- **Empty form fields counted as answers (`src/lib/checks.mjs`):** `_No response_`, which GitHub writes for an empty issue form field, and `None` no longer satisfy the bug report check.
- **Secret formats (`src/lib/secrets.mjs`, `src/lib/checks.mjs`, `src/lib/render.mjs`):** the `secret` rule now also recognizes OpenAI and Gemini keys, fine-grained GitHub tokens, npm, Slack, Stripe (live), GitLab and Hugging Face tokens, and Slack and Discord webhook URLs. It knew only AWS, classic GitHub, Anthropic and private keys, so a key for two of the providers Centinela supports left the check green. The finding names the issuer and never the value, keeps the `secret` id so existing suppressions still apply, and skips placeholders such as `sk-proj-xxxx` in the new formats.

## [1.16.1] - 2026-12-24

### Fixed
- **Run event for an opted-in issue (`src/centinela.mjs`):** adding the opt-in label to a clean issue that was skipped without it now reports its run: a maintainer's issue in the default mode, an outside contributor's in `team` mode. Before, neither run reported, so a repository that connected with a maintainer's test issue never showed its first run in Centinela Cloud. A clean issue keeps no record of what was sent, so adding the label again, adding it after `/centinela triage`, or opening an issue with it already set can send the event more than once.

## [1.16.0] - 2026-12-23

### Added
- **Cloud server as a reusable workflow input (`.github/workflows/reusable-centinela.yml`):** callers can pass `cloud-url` under `with:`; when it is empty, both jobs use the `CENTINELA_CLOUD_URL` variable as before.
- **USD spending caps for AI review (`src/lib/ai.mjs`, `src/lib/config.mjs`, `src/lib/github.mjs`, `src/lib/render.mjs`, `src/centinela.mjs`):** added `ai.maxCostUsdPerReview` (worst-case downgrade threshold from `deep` to `fast` and disabling exploration, never hard-aborting), `ai.maxCostUsdPerMonth` (monthly cap on the recorded cost of PR reviews, kept in a `<!-- centinela-ai-costs YYYY-MM:<usd> -->` marker; automatic reviews pause with a status notice when it is reached, when the history cannot be read or when the model has no listed price, and manual `/centinela review` stays available), and `ai.showCost` to display estimated cost in the AI review footer.
- **Static regex safety checks (`src/lib/core.mjs`, `src/lib/learnings.mjs`, `src/lib/config.mjs`, `src/lib/checks.mjs`):** added `regexRisk`, which never runs the pattern and flags repeated groups that can match the same text in several ways (`(a+)+`, `(\d|\w){28}`), quantifiers that would take cubic time or more on a 2,000-character line (`.*.*x`), backreferences, and any syntax it does not model (inline flags, `\q{...}`, quantified lookbehinds). Learned rule validation, promotion, and direct candidate insertion now drop risky patterns, and the learn run logs each dropped pattern with its reason; `rules.custom` logs non-blocking warnings via injected `warn` callbacks (keeping `centinela doctor --json` and `centinela review --format json` stdout clean). `checkPatterns` skips lines over 2,000 characters for `rules.custom` and built-in `suggestion` rules, with one warning per file. When custom rules skip lines, the file gets one `pattern-line-too-long` finding that names them, takes their highest severity, and follows their suppressions. Built-in `blocking` and `maintainer` rules stay active on every line.

### Changed
- **Model pricing & cacheRead precedence (`src/lib/providers.mjs`):** updated the Claude rates to Anthropic's published prices (Opus and Sonnet 5.5 were overestimated and Haiku underestimated), added Fable and Mythos, and ensured per-model `cacheRead` takes precedence over generic provider multipliers.
- **Neutral BYOK copy (`README.md`, `README.es.md`):** replaced third-party per-seat SaaS pricing references with neutral BYOK copy and documented the USD spending cap options and caveats.

### Fixed
- **Glob budget fails closed (`src/lib/core.mjs`):** a glob over the `*` budget no longer turns its `*` and `?` into literal text, which silently stopped a broad `paths.sensitive` glob from matching and skipped the maintainer gate. Such a glob now uses a linear matcher with its wildcards, brace alternation and escapes intact, so it stays correct and cannot backtrack. Stars are counted per brace alternative (the largest one) instead of summed, so `{a*,b*,c*,d*}` stays on the RegExp path.
- **Glob matching (`src/lib/core.mjs`):** `{a,b}` alternation (nested too) now matches in every configured path glob (`paths.*`, `size.ignore`, rule `paths` / `exclude`, `ai.pathInstructions`); it was treated as literal text, so such a glob never matched a file. `[` / `]` stay literal so route paths like `app/[id]/page.tsx` still match, and an unclosed `{` or a single-option `{a}` stays literal. A backslash makes the next character literal, and review comment paths harvested into learnings are escaped with `escapeGlob`, so a file name with `*`, `?`, `{`, `}` or `\` matches only itself.
- **Glob matching cannot stall or fail open (`src/lib/core.mjs`):** every glob runs on a linear matcher instead of a backtracking RegExp, so no glob (many `*`, repeated `**/` segments, many brace groups) can stall a run, and no star or brace budget can turn wildcards or `{a,b}` into literal text, which would stop a broad `paths.sensitive` glob from matching and skip the maintainer gate. `*`, `**` and `?` also span newlines in file names, so `secrets/**` cannot be bypassed with one. `globToRegExp` now returns an object with `test(file)` instead of a RegExp.

## [1.15.0] - 2026-12-18

### Added
- **Default branch in run events (`src/lib/run-event.mjs`):** the optional `defaultBranch` field says whether the project config came from the repository's default branch, so a consumer can tell a run on a release branch apart. It never names the branch.
- **Event policy for public repositories (`src/cli-doctor.mjs`, `src/cli-init.mjs`, READMEs):** GitHub blocks `pull_request_target` in public repositories unless an Actions policy allows it, and a blocked run ends in `startup_failure` with no logs. Both READMEs explain how to allow it for the Centinela workflow only, with a ready-to-run `gh api` command. `centinela init` and `examples/centinela.yml` point to that section. `centinela doctor` adds an `event-policy` check that, through read-only `gh api` calls, warns when a public repository has no active policy allowing the event, when a policy leaves out an event the workflow uses, or when the latest run ended in `startup_failure`; it warns instead of passing when it cannot read the policies. New `--repo owner/name` and `--offline` flags.

### Fixed
- **Run event delivery (`src/lib/cloud.mjs`):** an event the server could not take (no answer, `408`, `429`, `502`, `503` or `504`) is sent up to three times, waiting what the server asks for, and not retrying when it asks for more than 10 seconds. During an outage only the first event of a run waits between tries; the rest get one attempt each until the server answers.
- **Authorship false positive (`src/lib/checks.mjs`):** `"author"`, `"contributors"` and `"maintainers"` keys raise the `authorship` finding only in `package.json`, `manifest.json`, `plugin.json` and `marketplace.json`, so a JSON Schema property or an API payload no longer asks for a maintainer review. Copyright lines are still flagged in any file.

## [1.14.0] - 2026-12-17

### Added
- **Run events (`src/lib/run-event.mjs`, `schema/run-event.schema.json`):** every published run (deterministic triage, AI review, AI issue triage), and every AI issue triage whose model call fails, can report a metadata-only event through an injectable `onRunComplete(event)` reporter. The `run-events-file` Action input / `CENTINELA_RUN_EVENTS_FILE` appends each event as one JSON line. Events carry outcome, counts, rule ids, repository-scoped finding fingerprints, status, engine version, tokens and estimated cost, and never code, prose, file paths or logins.
- **Run events in the reusable workflow (`.github/workflows/reusable-centinela.yml`):** a `run-events-file` input passes the path to both Centinela steps and uploads the file as the `centinela-run-events` artifact.
- **Run events over HTTP (`src/lib/cloud.mjs`):** the `cloud-url` Action input / `CENTINELA_CLOUD_URL` sends each event to a Centinela Cloud server, authenticated with the job's GitHub Actions OIDC token. Off by default; a failed delivery is logged and never fails the review. The reusable workflow, `examples/centinela.yml` and the GitHub Models workflow from `centinela init` read it from the `CENTINELA_CLOUD_URL` variable.
- **Run events for clean issues (`src/centinela.mjs`):** an issue that passes the checks without a comment or label change reports its event, so a consumer can list it as ready. Label events for the opt-in, override and AI triage labels do not, because they cannot change the review; the daily backfill does not either, because it cannot tell which clean issues it already reported.

## [1.13.1] - 2026-12-04

### Changed
- **GitHub Marketplace metadata (`action.yml`):** set unique Action name `Centinela AI Code Review` and updated the Marketplace description for multi-audience BYOK teams.

## [1.13.0] - 2026-12-04

### Changed
- **Package and repository rename:** the repository moved to `centinela-dev/centinela` and the npm package is now `centinela-dev` (the `centinela` and `centinela-init` commands remain, plus a `centinela-dev` command). Update `uses:` references to `centinela-dev/centinela@v1`.

### Added
- **Zero-SDK BYOK multi-provider support (`src/lib/providers.mjs`):** native `fetch` adapters for Anthropic (`ANTHROPIC_API_KEY`), OpenAI & OpenAI-compatible endpoints (`OPENAI_API_KEY` + `OPENAI_BASE_URL`), Google Gemini (`GEMINI_API_KEY` via `x-goog-api-key` header only), and GitHub Models (`GITHUB_MODELS_TOKEN` with `models: read`), alongside secretless Anthropic Workload Identity Federation (WIF).
- **Incremental reviews & cost controls:** per-file `blobSha` tracking immune to `git merge main` and rebases, immutable auto-review quotas (`maxAutoReviewsPerHour`, `maxAutoReviewsPerPr`, exempting manual maintainer reviews), deterministic thread pre-filter, intra-model prompt caching, slim hunk-based `verifyFindings`, and estimated USD usage telemetry in `GITHUB_STEP_SUMMARY`.
- **Audience modes & role-based relaxation:** `mode: "external" | "team" | "all"` (backwards-compatible default `"external"`) and `pullRequest.relaxForTeam` to downgrade template/screenshot blockers to suggestions for verified `write+` team members.
- **Path-scoped instructions & i18n:** `ai.pathInstructions`, `language.output` (`auto | en | es`), full Latin American Spanish `tú` copy (`language.formality: "tu"`), and `language.reviewLanguage` for AI review prose in any language.
- **Unified CLI & JSON Schema:** `centinela init`, `centinela review` (`--staged` reading strictly from git index, `--base <ref>`, `--format text|json|prompt`, optional `--ai`), `centinela doctor`, `centinela check-config`, and Draft 2020-12 `schema/centinela.schema.json`.
- **Walkthrough, linked issues, noise profiles, commands, and structural AST rules:**
  - Collapsible layer-ordered `<details>` walkthrough inside Centinela's sticky comment (never mutating `pr.body`) with deterministic `1–5` effort score, exported symbol changes, validated Mermaid diagram, and `55,000`-char comment budget.
  - Deterministic **Prompt for AI Agents** (`buildAgentPrompt`) gated by `ai.agentPrompt`.
  - Same-repo linked issue verification (`Closes/Fixes/Resolves #N`) with `Met | Partial | Unmet` assessments.
  - `ai.profile: "chill" | "assertive"` (default `chill` posts inline comments only for `maintainer` defects, with standalone file-level comment fallback, and collapses `suggestion` findings).
  - Maintainer commands `/centinela pause`, `/centinela resume`, and `/centinela resolve [--all]`.
  - Optional structural `rules.astGrep` with fail-closed `ast-grep-unchecked` coverage reporting and opt-in SHA256-verified 4-platform `ast-grep` (`0.51.3`) + `typos` (`v1.51.1`) installers in `action.yml`.
- **Public runtime-agnostic core exports:** `src/lib/index.mjs` and `package.json` `exports` enabling external/Worker reuse without pulling Actions or CLI globals. The `exports` map also closes deep imports such as `centinela/src/centinela.mjs`; use the listed subpaths.

### Security
- Restricted `@centinela` conversations to verified `write+` maintainers and PR authors (with reply caps), and prohibited non-maintainers from auto-resolving `maintainer`-severity threads.
- Hardened Tier 2 execution (`reusable-centinela-execute.yml`) against TOCTOU head movement and untrusted fork PRs.
- Always reads `.github/centinela.json` from `pr.base.sha` on both `pull_request` and `pull_request_target`, guards fork PRs on `pull_request`, and fails closed on missing fork metadata for `agentPrompt`.
- Switched license to **Apache-2.0**.

## [1.12.1] - 2026-12-03

- Verified oversized heuristic prompts with `countTokens` before skipping and raised default input limit to 180k tokens.
