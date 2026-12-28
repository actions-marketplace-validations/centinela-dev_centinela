# ADR-0001: Incremental Rust Strangler Fig Migration for Centinela

- **Status:** Accepted (2026-12-28)
- **Deciders:** Repository maintainer
- **License Invariant:** Core (`centinela` CLI, Action, libraries, and Rust crates) remains permanently `Apache-2.0` (`LICENSE` + `NOTICE`). Managed/Enterprise Cloud (`centinela-cloud` / future `centinela-server` commercial features) remains proprietary Open-Core.

## 1. Context

Centinela currently ships as a zero-checkout GitHub Action and local CLI written in pure ESM JavaScript (`src/*.mjs` and `src/lib/*.mjs`, ~13.9k LOC, 206 tests, 27 deterministic eval fixtures, and a single runtime dependency `@anthropic-ai/sdk` used only for Anthropic Workload Identity Federation).

To position Centinela as a disruptive local-first and CI-native alternative to per-seat SaaS code reviewers, three strategic capabilities drive the next architecture phase:

1. **Native single-binary CLI distribution (`brew install`, ~5–8 MB, `<5 ms` cold start)** without requiring Node.js 26 on developer machines or `setup-node` in CI.
2. **Local agent review (`centinela mcp`) paired with an embedded `tree-sitter` symbol/caller context graph (`<20 ms`)** to minimize LLM token spend and catch defects before a PR is opened.
3. **Future self-hostable `centinela-server` (Axum + SQLite/Postgres)** sharing the exact same `centinela-core` crate, enabling single-binary VPC deployment without Cloudflare vendor lock-in while preserving strict metadata-only ("never code") storage and KMS envelope encryption for BYOK credentials.

Rewriting all modules in a big-bang branch would risk silent behavior drift across deterministic rules, Spanish/English copy (`usted`/`tu`), security invariants, and GitHub Actions contracts. Instead, Centinela adopts an **incremental Strangler Fig migration** inside the same repository.

## 2. Decision

### 2.1 Strangler Fig Rules (Non-Negotiable)

1. **Front-door Rust CLI from Wave 0:** `centinela-cli` (`rust/crates/centinela-cli`) owns the command entrypoint (`clap`) and transparently delegates unported subcommands to the existing Node implementation (`src/cli.mjs`), preserving exit codes, `stdout`, `stderr`, and environment variables.
2. **Kill-switch:** `CENTINELA_ENGINE=node|rust` selects execution mode (`rust` defaults to native for ported commands and falls back to Node for unported commands; `node` forces full legacy Node execution for immediate rollback).
3. **JS core feature freeze:** After Paso 0 (`LICENSE` Apache-2.0 canonicalization and dated `gemini-3.8-flash` / `gemini-4-helium` pricing), no new features are developed in parallel in both Node and Rust. Only urgent security/pricing fixes land on the Node engine until cutover.
4. **Behavior parity before refactoring:** Port exact observable behavior first (including edge cases and error strings) and verify via the JSON parity bridge before making internals idiomatic Rust.
5. **Fail-closed fallback before side effects:** Any command or check that delegates to legacy Node must decide before mutating local files, GitHub state, or run-event logs.

### 2.2 Cargo Workspace Layout (`rust/`)

The Rust implementation lives in a Cargo workspace under `rust/` with clear runtime boundaries mirroring `src/lib/*`:

| Crate | Role | Allowed Dependencies / I/O |
|---|---|---|
| `centinela-core` | Pure deterministic engine: config validation, glob/regex checks, packs, workflows, hygiene, walkthrough, learnings, run events, EN/ES renderer, `rulesVersion`. | **Zero network, zero ambient filesystem/env reads, zero process spawning.** Pure inputs/outputs only. |
| `centinela-github` | GitHub REST/GraphQL client, retry/backoff, OIDC token exchange, base-ref safe file reads, PR/issue/review/thread mutations. | Async HTTP (`reqwest`), explicit injected base URLs for `wiremock`. |
| `centinela-ai` | Multi-provider LLM adapters (`anthropic`, `anthropic-wif`, `openai` Responses/Chat, `gemini`), pricing schedules, budgets, agentic explorer, cross-model verifier. | Async HTTP (`reqwest`), header-only auth, explicit `AbortSignal`-equivalent timeouts. |
| `centinela-cli` | `clap` binary (`centinela`), `CENTINELA_ENGINE=node\|rust` Strangler router, local git/fs wiring, `bridge` parity command, future `mcp` server and `action` runner. | Local CLI I/O, child-process wrappers. |

### 2.3 External Security Tooling (`typos` and `ast-grep`)

`typos` and `ast-grep` remain **external SHA-256-verified subprocesses by default**:

- Preserves OS process isolation and the 15-second hard timeout against hostile PR content (critical under `pull_request_target` and future multi-tenant servers).
- Preserves all 29 `ast-grep` languages without bloating the CLI binary (~9 MB+ compressed) and avoids depending on unstable `typos_cli` Rust internals.
- Preserves fail-visible `ast-grep-unchecked` findings and binary identity probes.
- Native `tree-sitter` in Wave 2+ is an **additive** capability for symbol/caller context graphs, not a replacement for `ast-grep` rule execution.

### 2.4 Regex, Lookaround, and Unicode Parity

Rust's linear-time `regex` crate intentionally omits lookarounds and backreferences, preventing ReDoS by construction. To guarantee parity with JavaScript without compromising Spanish/Unicode matching:

1. **Rewrite built-in lookaround patterns (no `fancy-regex` in hot paths):** Every built-in lookaround audited in `src/lib/` must be rewritten as linear-time Rust logic or capture-group scanners:
   - `src/lib/core.mjs:430` — trailing unescaped `.*` strip `/(?<!\\)\.\*\??$/`: scan trailing backslash parity explicitly.
   - `src/lib/core.mjs:535` — whole-word Unicode letter boundary `(?<!\p{L})(?:...)(?!\p{L})`: match word tokens via `\p{L}+` iterator or char-boundary checks.
   - `src/lib/packs.mjs:126` — `(?<![\w.])sleep\s*\(`: check preceding char before `sleep(` match.
   - `src/lib/learnings.mjs:286` — repo name boundary `(?<![a-z0-9])<repo>(?![a-z0-9])`: scan case-folded ASCII identifier boundaries.
   - `src/lib/secrets.mjs:19` — Google key `\bAIza([\w-]{35})(?![\w-])`: match `AIza[\w-]{35,}` and require exact length 39.
   - `src/lib/workflows.mjs:16` — `${{ ... }}` non-greedy expression scanner `\$\{\{((?:(?!\}\}).)*)\}\}`: linear byte scanner for `${{` ... `}}`.
   - `src/lib/issues.mjs:71` — file:line citation `(?<![\w./-])...`: boundary check on match start byte.
   - `src/lib/ai.mjs:1137` — hunk split `split(/(?=^@@ )/m)`: line-based hunk splitter.
   - `src/lib/ai.mjs:1412`, `src/lib/conversation.mjs:112,388`, `src/lib/issues.mjs:289`, `src/lib/learnings.mjs:398` — prose `@(?=\w)` mention neutralization: single-pass char/byte sanitizer outside backticks.
2. **Per-pattern ASCII scoping (never global `(?-u)`):** Do not disable Unicode globally on regexes. Applying `(?-u)` globally breaks `\p{L}`, Spanish case-insensitive accented matching, and JS Unicode `\s`. Restrict ASCII word/digit semantics only on patterns that specifically require ASCII matching.
3. **Learned rules vs. custom rules:**
   - **Learned rules** must continue rejecting ReDoS-prone regex patterns (preserving `evals/fixtures/regression-learning-cases.json` rejection behavior even though Rust `regex` runs in linear time, because learned rules may still be consumed by JS v1 or inspected by safety checks).
   - **Custom rules (`rules.custom`)** currently emit warnings on unsafe patterns and compile them at runtime. In Rust v2, custom patterns using unsupported PCRE/JS lookarounds or backreferences fail visibly with an explicit diagnostic rather than silently skipping checks.
4. **Length unit semantics:** Pin UTF-16 code units vs. Unicode scalar (`char`) counts explicitly across line-length caps (`core.mjs`), custom-rule line skips (`checks.mjs`), and comment size budgets (`walkthrough.mjs`, `ai.mjs`), and test emojis, accented Spanish text, and CRLF line endings in the parity bridge.

### 2.5 Deterministic Cross-Platform `rulesVersion`

`rulesVersion(config)` must produce the **exact same SHA-256 hex digest** across Linux, macOS, and Windows for identical inputs:

- Hash embedded canonical rule/default sources (`include_str!`, LF-normalized) plus serialized config JSON — **never** hash the compiled executable binary.
- Preserve JSON object key order using `serde_json` with the `preserve_order` feature (`indexmap`), matching JS `JSON.stringify(config)` key ordering.
- During Strangler coexistence, Wave 0 establishes the deterministic `centinela_core::rules_version` algorithm with LF-normalized source inputs + key-order-preserving config JSON so Wave 1 can verify exact digest parity.

### 2.6 Parity Harness & Test Classification

Parity is enforced continuously rather than manually:

1. **JSON Function Bridge:** `centinela bridge` reads a JSON request from `stdin` (`{ "op": "...", "input": ... }`) and writes a deterministic JSON envelope to `stdout`. `scripts/parity-bridge.mjs` runs identical cases through both Node (`src/lib/*`) and Rust (`centinela bridge`) and asserts deep equality.
2. **Eval Fixture Gate:** All 27 cases in `evals/fixtures/*.json` must reach `100.0%` precision and `100.0%` recall in `centinela-core` before Wave 1 closes.
3. **4-Bucket Test Classification:** Every one of the 206 existing tests in `test/*.test.mjs` is classified in [`docs/adr/0001-test-classification.md`](./0001-test-classification.md) into `bridge`, `trycmd` (CLI), `wiremock` (HTTP/GitHub/AI), or `js-only` (Node-specific module/Action contracts retired only at v2 cutover).

### 2.7 Consumer Cutover & Legacy Reference Specs

- **Consumer compatibility:** Freeze `@v1` (Node) on its own release branch/tag before removing `src/`. Extract `@centinela/contracts` (`schema/*.json` and `buildRunEvent` contract helpers) for `centinela-cloud` prior to retiring JS exports in `package.json`.
- **Up-to-date model & verifier specs for Wave 3 (`centinela-ai`):** When porting AI providers to Rust, adopt live model defaults, exact pricing schedules (`gemini-3.8-flash` dated `2027-01-01`, `gemini-4-helium`, Claude 5.6 family), OpenAI Responses API, retirement of `github-models`, and cross-model verification rather than porting retired JS v1 defaults.

### 2.8 Supply Chain for `action.yml` v2 (Fail-Closed)

When `action.yml` transitions to native Rust binaries in Wave 4:

1. Build release archives reproducibly for Linux (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`), macOS (`aarch64-apple-darwin`, `x86_64-apple-darwin`), and Windows (`x86_64-pc-windows-msvc`).
2. Generate GitHub Artifact Attestations (`actions/attest-build-provenance`) and SHA-256 checksums.
3. Commit pinned SHA-256 digests into `action.yml` before cutting the immutable release tag.
4. Enforce **fail-closed** download and checksum verification — never fall back silently to unverified binaries or alternate engines in CI.

## 3. Migration Waves

- **Paso 0 (Complete):** Land canonical `Apache-2.0` `LICENSE` + `NOTICE` (PR #106) and dated `gemini-3.8-flash` / `gemini-4-helium` pricing fix (Issue #158).
- **Wave 0 (This milestone):** Cargo workspace (`rust/`), `centinela-cli` front-door with `CENTINELA_ENGINE=node|rust`, JSON parity bridge (`centinela bridge` + `scripts/parity-bridge.mjs`), 206-test 4-bucket classification, and Rust CI job.
- **Wave 1:** Port pure `centinela-core` (`config`, `core`, `packs`, `checks`, `secrets`, `workflows`, `hygiene`, `walkthrough`, `learnings`, `run_event`, `render` EN/ES `usted`/`tu`) + native `centinela check-config`; pass 27/27 `evals/fixtures/` and all `bridge` parity tests.
- **Wave 2:** Port local CLI (`init`, `doctor`, deterministic `review`) with `trycmd` parity + add `centinela mcp` and first `tree-sitter` symbol/caller context graph.
- **Wave 3:** Port `centinela-github`, `centinela-ai` (live providers, native Anthropic WIF, cross-model verifier), and `centinela action`; pass `wiremock` suite and live Actions smoke tests.
- **Wave 4:** Release matrix, artifact attestations, Homebrew tap, `@centinela/contracts` extraction, `action.yml` v2 fail-closed cutover, and `centinela-server` (Axum + SQLite/Postgres).

## 4. Consequences

- **Positive:** Zero regressions during migration via Strangler delegation and dual-runtime parity testing; clear crate boundaries enforce the same runtime purity as `src/lib/*`; native CLI and `tree-sitter` unblock local-first differentiation and self-hosted Cloud.
- **Trade-offs:** Dual-toolchain CI (Node + Rust) during Waves 0–3; disciplined discipline required not to fork behavior between Node and Rust before cutover.
