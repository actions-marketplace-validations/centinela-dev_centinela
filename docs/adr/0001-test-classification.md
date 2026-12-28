# ADR-0001 Test Classification Matrix (206 JS Tests -> 4 Parity Buckets)

Snapshot taken from `main` after PR #106 (`Apache-2.0` `LICENSE` + `NOTICE`) and Issue #158 (dated Gemini pricing): **206 top-level tests** across 8 files in `test/*.test.mjs`.

## Bucket Definitions

| Bucket | Verification Strategy | Target Wave | Count |
|---|---|---|---:|
| `bridge` | Executed against both Node (`src/lib/*`) and Rust (`centinela bridge`) via JSON parity harness (`scripts/parity-bridge.mjs`). | Wave 0–1 | 93 |
| `trycmd` | End-to-end CLI invocation tests (`init`, `doctor`, `review`, `check-config`, exit codes, stdout/stderr, JSON output) verified with `trycmd` / CLI harness. | Wave 0–2 | 15 |
| `wiremock` | Orchestration, GitHub REST/GraphQL, AI provider HTTP/SSE/WIF, Cloud reporter, and event-policy tests verified against local mock HTTP servers (`wiremock`). | Wave 3 | 86 |
| `js-only` | Contracts tied specifically to Node packaging, ESM barrel purity, `LICENSE`/`NOTICE` repo checks, or v1 `action.yml`/workflow YAML invariants (retired or ported at Wave 4 cutover). | Wave 4 / Keep | 12 |
| **Total** | | | **206** |

## Per-File Summary

| File | Total | `bridge` | `trycmd` | `wiremock` | `js-only` |
|---|---:|---:|---:|---:|---:|
| `test/ai-budget.test.mjs` | 10 | 5 | 0 | 5 | 0 |
| `test/centinela-v2.test.mjs` | 57 | 22 | 9 | 21 | 5 |
| `test/centinela.test.mjs` | 80 | 52 | 1 | 26 | 1 |
| `test/cloud.test.mjs` | 15 | 1 | 0 | 13 | 1 |
| `test/event-policy.test.mjs` | 10 | 2 | 2 | 6 | 0 |
| `test/license.test.mjs` | 3 | 0 | 0 | 0 | 3 |
| `test/regex-safety.test.mjs` | 11 | 8 | 2 | 1 | 0 |
| `test/run-event.test.mjs` | 20 | 3 | 1 | 14 | 2 |
| **Total** | **206** | **93** | **15** | **86** | **12** |

---

## Detailed Classification

### `test/ai-budget.test.mjs` (10 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L93 | resolveConfig validates ai USD spending cap and showCost settings | `bridge` | Wave 1 |
| L121 | Claude prices match the published USD per 1M tokens | `bridge` | Wave 1 |
| L153 | estimateMaxReviewCostUsd and applyReviewCostCap downgrade by worst-case cost and respect PR size | `bridge` | Wave 1 |
| L242 | cost marker round-trips without breaking existing AI header markers and ignores spoofed comments | `bridge` | Wave 1 |
| L342 | triagePullRequest skips repoIssueComments on count cap, pauses fail-closed on API error/truncation, and emits non-optional status notice | `wiremock` | Wave 3 |
| L475 | runAiReview applies maxCostUsdPerReview downgrade on manual calls and persists cost with injected clock | `wiremock` | Wave 3 |
| L541 | worst-case estimate adds the explorer, review and verifier calls | `bridge` | Wave 1 |
| L566 | runAiReview uses the injected clock and the labeled route honors the per-review cap | `wiremock` | Wave 3 |
| L655 | runAiReview keeps a paid review when the verifier fails, and prices each explorer request on its own | `wiremock` | Wave 3 |
| L725 | Gemini 3.8 Flash doubles on 2027-01-01, Gemini 4 Helium prices at $1.50/$7.50, and monthly cap enforces it | `wiremock` | Wave 3 (pricing part also in `bridge` Wave 1) |

### `test/centinela-v2.test.mjs` (57 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L138 | hygiene detects merge conflicts, stale branches, migration collisions, PR overlap and CI failures | `bridge` | Wave 1 |
| L196 | incomplete-diff exempts non-sensitive generated snapshots while failing closed on lockfiles | `bridge` | Wave 1 |
| L209 | code-level engineering bug reports are not falsely blocked for end-user OS/version fields | `bridge` | Wave 1 |
| L223 | tiered AI review selector picks fast vs deep based on size and critical paths | `bridge` | Wave 1 |
| L239 | read-only agentic tools search, read bounded lines, reject traversal, and list open PRs | `wiremock` | Wave 3 |
| L273 | agentic exploration + critic verifier filter false positives in runAiReview | `wiremock` | Wave 3 |
| L408 | multi-project 3-tier learnings isolate stacks, honor local suppressions and protect private repos | `bridge` | Wave 1 |
| L506 | self-learning planner retires noisy rules, flags deterministic promotions, and routes multi-project PRs | `bridge` | Wave 1 |
| L559 | harvested review comment paths stay literal for a file name containing glob characters | `bridge` | Wave 1 |
| L579 | smart AI issue triage detects already-fixed PRs and applies safe auto-labels | `wiremock` | Wave 3 |
| L661 | conversational thread handler answers Centinela replies and records dismissal feedback markers | `wiremock` | Wave 3 |
| L724 | config extends loads shared base config and fleet packs detect Go, Shell and opt-in UI/comment rules | `bridge` | Wave 1 |
| L749 | cli-init scaffolds valid config and reusable workflow, and eval suite passes at 100% | `trycmd` | Wave 2 |
| L774 | runLearn opens local and shared multi-project learning PRs | `wiremock` | Wave 3 |
| L811 | AI distiller generalizes maintainer comments, issues read cited code on main, and dispatch dry-run parses | `wiremock` | Wave 3 |
| L883 | harvestSignals uses repo-wide since watermark without dropping busy-week PRs | `wiremock` | Wave 3 |
| L920 | verifyOpenThreads auto-resolves addressed Centinela threads without touching other reviewers | `wiremock` | Wave 3 |
| L1048 | pullRequest.requireScreenshots and singleLineTitle support blocking, suggestion and off | `bridge` | Wave 1 |
| L1087 | CI annotations digest, active glossary, extra Swift/Go rules, recent commits tool, implicit TP/FN and AI evals | `bridge` | Wave 1 |
| L1289 | native GitHub Approve unlocks status, verifyOpenThreads reads pr.body, and verifyMaintainerSignatures is configurable | `wiremock` | Wave 3 |
| L1378 | src/lib stays runtime-agnostic and decoupled from GitHub Actions and CLI globals | `js-only` | Keep |
| L1393 | runConversation blocks bystanders, caps author replies, and prevents non-maintainers from resolving maintainer threads | `wiremock` | Wave 3 |
| L1510 | incremental blobSha tracking, deterministic thread pre-filter, and auto-review quotas prevent wasted LLM calls | `bridge` | Wave 1 |
| L1592 | prompt caching avoids one-shot diff surcharge, caches large exploreContext prefix, and verifyFindings sends slim hunks | `wiremock` | Wave 3 |
| L1669 | zero-SDK multi-provider adapters (anthropic, openai, github-models, gemini) use header auth and cost telemetry | `wiremock` | Wave 3 |
| L1754 | adversarial review regressions: null quotas, env provider override, SSE streaming, Gemini thinking, nested reply root, and anchored blobs | `wiremock` | Wave 3 |
| L1960 | an author @centinela mention never resolves a thread Centinela did not open | `wiremock` | Wave 3 |
| L2006 | a truncated AI review still counts toward the auto-review quota | `wiremock` | Wave 3 |
| L2045 | manual AI reviews, batched thread checks and an invalid provider env behave as documented | `wiremock` | Wave 3 |
| L2114 | an incremental AI review keeps earlier summary findings on unchanged files | `wiremock` | Wave 3 |
| L2159 | Phase 2: audience modes, team relaxation, pull_request base.sha safety, pathInstructions, i18n formality, CLI, and JSON Schema | `bridge` | Wave 1 |
| L2300 | callers of the reusable workflows pass secrets by name, and only declared ones | `js-only` | Wave 4 |
| L2319 | Phase 2 adversarial regressions: symlink CLI, strict parseArgs, fork PR guard, budget loop, strict config/schema, and workflow permissions | `trycmd` | Wave 2 |
| L2484 | audience modes keep untrusted authors gated and maintainers out of reminders | `bridge` | Wave 1 |
| L2566 | init and check-config reject what would fail at runtime | `trycmd` | Wave 1–2 |
| L2577 | tú formality covers every Spanish message so comments never mix registers | `bridge` | Wave 1 |
| L2626 | only Centinela can mark a maintainer thread as awaiting a maintainer | `bridge` | Wave 1 |
| L2635 | thread fetches keep the latest replies and thread checks rotate past the per-run cap | `wiremock` | Wave 3 |
| L2663 | Phase 3: walkthrough, effort score, validated Mermaid, comment budget, and deterministic agent prompt | `bridge` | Wave 1 |
| L2742 | Phase 3: same-repo linked issues verification, chill vs assertive noise profile, file-level fallback, and Agent Prompt gating | `bridge` | Wave 1 |
| L2882 | Phase 3: /centinela pause, resume, resolve commands and safe ast-grep execution | `trycmd` | Wave 2 |
| L3109 | Phase 3: local CLI `centinela review` reads staged index strictly, outputs prompt/json, and validates config/schema | `trycmd` | Wave 2 |
| L3235 | Phase 3 adversarial regressions: file-level comment split, non-ast-grep sg rejection, deleted-fork fail-closed, parent-symlink containment, spaces/subdirs, ReDoS, budget cap, and strict schema | `trycmd` | Wave 2 |
| L3495 | ast-grep reports files it could not check | `trycmd` | Wave 2 |
| L3572 | Phase 4: required ast-grep mode, Action SHA256 installer, centinela doctor, Open-Core exports, and v1.13.0 release metadata | `trycmd` | Wave 2 |
| L3764 | the Action keeps a caller-set AST_GREP_BIN unless it installed ast-grep itself | `js-only` | Wave 4 |
| L3779 | centinela doctor accepts write-all and flow-style id-token permissions | `trycmd` | Wave 2 |
| L3809 | the public barrel never imports node:fs or node:child_process | `js-only` | Keep |
| L3827 | a requested ast-grep binary must identify as ast-grep | `bridge` | Wave 2 |
| L3868 | post-merge regression config defaults, validation, and JSON schema stay aligned | `bridge` | Wave 1 |
| L3892 | parseRegressionPull and detectRegressionPulls identify reverts and hotfixes while filtering noise | `bridge` | Wave 1 |
| L3987 | harvestRegressions bounds diffs, skips lockfiles, respects toggle, and degrades cleanly | `wiremock` | Wave 3 |
| L4064 | regression prompt wraps untrusted input in XML, redacts breakout tags, and schema is provider-safe | `bridge` | Wave 1 |
| L4109 | distillRegressionsWithAi and validateRegressionCandidates strictly validate astGrep, pathInstructions, and learnings | `wiremock` | Wave 3 |
| L4268 | runLearn and /centinela learn surface regression proposals with privacy isolation, sanitization, and Spanish tú/usted copy | `wiremock` | Wave 3 |
| L4464 | regression learning keeps provenance honest and never drops or collides proposals | `bridge` | Wave 1 |
| L4586 | tracked files point at the centinela-dev org and never at the unrelated centinela npm package | `js-only` | Keep |

### `test/centinela.test.mjs` (80 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L90 | glob matcher handles ** and * segments | `bridge` | Wave 1 |
| L98 | glob matcher expands {a,b} alternation, nested and with ** segments | `bridge` | Wave 1 |
| L114 | glob matcher keeps brackets literal so framework route paths still match | `bridge` | Wave 1 |
| L124 | glob matcher stays fast on nested brace and star input | `bridge` | Wave 1 |
| L133 | glob matcher stays fast on mixed star and question-mark runs | `bridge` | Wave 1 |
| L144 | glob over the star budget keeps its wildcards active | `bridge` | Wave 1 |
| L155 | glob over the star budget still expands braces and honors escapes | `bridge` | Wave 1 |
| L162 | glob keeps brace alternation active however many groups and options it has | `bridge` | Wave 1 |
| L172 | glob stays fast on repeated ** segments and many stars | `bridge` | Wave 1 |
| L181 | glob wildcards span newlines in file names so a sensitive glob cannot be bypassed | `bridge` | Wave 1 |
| L188 | glob over the star budget stays linear on adversarial input | `bridge` | Wave 1 |
| L197 | glob matcher treats escaped characters as literal text | `bridge` | Wave 1 |
| L206 | added lines keep their line numbers in the new file | `bridge` | Wave 1 |
| L215 | sections ignore template comments and language detection prefers the majority | `bridge` | Wave 1 |
| L226 | review key changes only with what the review depends on | `bridge` | Wave 1 |
| L234 | description requires a conventional title and the template sections | `bridge` | Wave 1 |
| L278 | UI changes need media, and features need tests | `bridge` | Wave 1 |
| L302 | Spanish copy rejects voseo and tú but not ordinary accented words | `bridge` | Wave 1 |
| L334 | risky changes are flagged for a maintainer or blocked | `bridge` | Wave 1 |
| L359 | authorship covers package manifests and copyright lines, not author keys in other files | `bridge` | Wave 1 |
| L388 | identity trusts a maintainer only when that maintainer signed the commit | `bridge` | Wave 1 |
| L417 | dependencies are checked for license and release age | `bridge` | Wave 1 |
| L433 | size ignores generated files and picks a bucket | `bridge` | Wave 1 |
| L441 | issues: empty, incomplete bug, complete bug form and security hints | `bridge` | Wave 1 |
| L486 | the comment groups repeated findings, speaks the author language and carries its key | `bridge` | Wave 1 |
| L536 | skip, ownership and outcome rules | `bridge` | Wave 1 |
| L571 | target parsing fails without something to triage | `bridge` | Wave 1 |
| L585 | rules version is stable for the same sources and follows the project config | `bridge` | Wave 0–1 |
| L591 | enrichment: dependency diff, pinned versions and locale gaps | `bridge` | Wave 1 |
| L632 | typos runs on added lines only and maps results back to PR lines | `trycmd` | Wave 2 |
| L677 | a pull request is reviewed once per head, description and rules | `wiremock` | Wave 3 |
| L726 | a complete issue gets no comment, an incomplete one gets needs-info | `wiremock` | Wave 3 |
| L766 | a skipped maintainer pull request still gets a passing status | `wiremock` | Wave 3 |
| L791 | editing a comment from another bot identity falls back to a new comment | `wiremock` | Wave 3 |
| L804 | incomplete API data fails closed and dependency licenses render as code | `wiremock` | Wave 3 |
| L856 | results are dropped when the pull request moves during the review | `wiremock` | Wave 3 |
| L888 | overrides count as dependency changes and the lockfile needs a maintainer | `wiremock` | Wave 3 |
| L900 | an approval covers only the head it was given on | `wiremock` | Wave 3 |
| L971 | renames out of a sensitive path need a maintainer | `bridge` | Wave 1 |
| L984 | config: defaults, project overrides and the sensitive floor | `bridge` | Wave 1 |
| L996 | config is read from the base branch, never from the pull request | `wiremock` | Wave 3 |
| L1012 | only the opt-in, approval and bug labels trigger a review | `bridge` | Wave 1 |
| L1018 | a clean issue reports on content events, bug-label changes and a required opt-in, not other label events | `wiremock` | Wave 3 |
| L1035 | the comment links the project security policy and rules | `bridge` | Wave 1 |
| L1056 | the example workflow filters the same labels the defaults use | `js-only` | Wave 4 |
| L1067 | bug titles are recognized by everyday wording in both languages | `bridge` | Wave 1 |
| L1086 | stack detection reads manifests and tracked paths, and skips fixtures | `bridge` | Wave 1 |
| L1114 | stack packs add paths and rules that review added lines | `bridge` | Wave 1 |
| L1150 | project rules turn AGENTS.md invariants into checks | `bridge` | Wave 1 |
| L1209 | workflow changes are checked for injection, privileged checkouts and timeouts | `bridge` | Wave 1 |
| L1270 | a pull request review uses the detected stack and fetches changed workflows | `wiremock` | Wave 3 |
| L1311 | workflow checks resist YAML tricks and review a newly privileged workflow in full | `bridge` | Wave 1 |
| L1376 | security pack rules also scan test files | `bridge` | Wave 1 |
| L1388 | required sections come from the repository pull request template | `bridge` | Wave 1 |
| L1465 | a pull request review reads the template from the base branch | `wiremock` | Wave 3 |
| L1501 | heading parsing stays linear on hostile pull request bodies | `bridge` | Wave 1 |
| L1526 | the marker remembers findings, and the comment marks new and resolved ones | `bridge` | Wave 1 |
| L1592 | first-time contributors are welcomed with the contributing guide | `wiremock` | Wave 3 |
| L1635 | an approval follows a new head only when the tree and the findings are unchanged | `wiremock` | Wave 3 |
| L1711 | commands come from the first line and only the author or a maintainer may run them | `bridge` | Wave 1 |
| L1724 | comment and schedule events become commands and lifecycle runs | `wiremock` | Wave 3 |
| L1759 | a recheck reviews an unchanged pull request again and help answers only allowed people | `wiremock` | Wave 3 |
| L1828 | items waiting on their author get one reminder and, if enabled, a polite close | `wiremock` | Wave 3 |
| L1936 | lifecycle comments honor the pinned output language and tú formality | `wiremock` | Wave 3 |
| L1970 | the AI review prompt marks contributed text as untrusted and respects the size limit | `bridge` | Wave 1 |
| L2010 | the AI comment keeps findings on changed files and strips mentions, images and HTML | `bridge` | Wave 1 |
| L2064 | an AI review runs once per head for maintainers and never touches the status | `wiremock` | Wave 3 |
| L2186 | the Actions OIDC token is requested for the Claude API audience | `wiremock` | Wave 3 |
| L2212 | the AI review label asks for a review once and is removed afterwards | `wiremock` | Wave 3 |
| L2246 | inline comments only land on lines the diff shows | `bridge` | Wave 1 |
| L2252 | related files follow relative and @/ imports to tracked files | `wiremock` | Wave 3 |
| L2292 | one-click suggestions go out only when the whole range is on the diff | `bridge` | Wave 1 |
| L2318 | the daily run reviews open contributions Centinela never saw | `wiremock` | Wave 3 |
| L2356 | runAiReview verifies oversized heuristic prompts with countTokens before skipping | `wiremock` | Wave 3 |
| L2457 | an addressed maintainer-severity thread gets a reply but stays open for a maintainer | `wiremock` | Wave 3 |
| L2554 | issues: complete reports from common bug forms pass and empty answers do not | `bridge` | Wave 1 |
| L2626 | the secret rule covers each credential format, names the issuer and never shows the value | `bridge` | Wave 1 |
| L2702 | the secret rule stays linear on a very long line | `bridge` | Wave 1 |
| L2711 | comment workflows and composite actions get the privileged checkout and injection checks | `bridge` | Wave 1 |
| L2793 | a pull request review reads changed composite actions | `wiremock` | Wave 3 |

### `test/cloud.test.mjs` (15 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L26 | the cloud reporter is off unless a URL is set | `bridge` | Wave 1 |
| L32 | the cloud reporter posts the event with a token minted for Centinela Cloud only | `wiremock` | Wave 3 |
| L45 | a refused delivery names the reason without echoing arbitrary server text | `wiremock` | Wave 3 |
| L72 | a delivery the server could not take is sent again, unchanged | `wiremock` | Wave 3 |
| L81 | the wait the server asks for is honored | `wiremock` | Wave 3 |
| L90 | a wait longer than the limit is not worth the job time | `wiremock` | Wave 3 |
| L102 | the wait may be given as a date | `wiremock` | Wave 3 |
| L110 | only an answer that may pass is sent again | `wiremock` | Wave 3 |
| L124 | during an outage only the first event of a run waits | `wiremock` | Wave 3 |
| L137 | the identity token is never requested for an unsafe URL, and its absence is explained | `wiremock` | Wave 3 |
| L150 | the token audience is the origin of the configured URL | `wiremock` | Wave 3 |
| L163 | a URL with credentials is refused before any request, without echoing it | `wiremock` | Wave 3 |
| L170 | the endpoint keeps a path under the configured URL | `wiremock` | Wave 3 |
| L178 | one failing reporter does not keep the event from the others | `wiremock` | Wave 3 |
| L192 | the Action and every workflow Centinela offers pass the cloud URL through | `js-only` | Wave 4 |

### `test/event-policy.test.mjs` (10 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L59 | workflowEvents reads block, flow and scalar triggers and ignores comments | `bridge` | Wave 1 |
| L68 | policyCoversWorkflow follows include, exclude, globs and ~ALL | `bridge` | Wave 1 |
| L79 | event-policy skips workflows without pull_request_target and passes private repositories | `wiremock` | Wave 3 |
| L86 | event-policy passes when an active policy allows every event, fetching the rules the list leaves out | `wiremock` | Wave 3 |
| L96 | event-policy warns when no policy allows the event or a policy leaves out one the workflow uses | `wiremock` | Wave 3 |
| L105 | event-policy flags a latest startup_failure run as a warning, or as a note once a policy allows the event | `wiremock` | Wave 3 |
| L117 | event-policy survives unexpected policy shapes and prints policy names safely | `wiremock` | Wave 3 |
| L132 | event-policy never passes when it cannot verify the repository, the policies or the runs | `wiremock` | Wave 3 |
| L148 | doctor asks gh for the repository of the checkout or --repo, honors --offline, and validates --repo | `trycmd` | Wave 2 |
| L183 | init points pull_request_target workflows to the event policy section and warns | `trycmd` | Wave 2 |

### `test/license.test.mjs` (3 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L16 | LICENSE matches the canonical Apache-2.0 text byte for byte | `js-only` | Keep |
| L29 | NOTICE preserves the copyright notice at repo root | `js-only` | Keep |
| L39 | package.json declares Apache-2.0 and ships LICENSE and NOTICE | `js-only` | Keep |

### `test/regex-safety.test.mjs` (11 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L19 | regexRisk flags patterns that can stall and syntax it does not model | `bridge` | Wave 1 |
| L62 | regexRisk accepts fast patterns and every built-in rule | `bridge` | Wave 1 |
| L91 | learnings reject ReDoS regexes in regression validation, promotions, and direct candidates | `bridge` | Wave 1 |
| L177 | a learn run logs each pattern the safety check drops, without raw newlines | `wiremock` | Wave 3 |
| L245 | resolveConfig and parseConfig warn on unsafe rules.custom without throwing | `bridge` | Wave 1 |
| L288 | checkPatterns skips long lines for custom/suggestion rules, warns once per file, and keeps blocking built-ins active | `bridge` | Wave 1 |
| L384 | a skipped line keeps the highest severity among its rules, and never more | `bridge` | Wave 1 |
| L394 | suppressing the skipped rules lowers and then removes the skipped-line finding | `bridge` | Wave 1 |
| L409 | a file name cannot start a new line in the skipped-line warning | `bridge` | Wave 1 |
| L415 | centinela review fails when a padded line hides a blocking rule | `trycmd` | Wave 2 |
| L441 | CLI JSON outputs stay clean when rules.custom triggers regex warnings | `trycmd` | Wave 2 |

### `test/run-event.test.mjs` (20 tests)

| Line | Test | Bucket | Wave |
|---:|---|---|---|
| L96 | a run event carries counts and rule ids but no prose, paths or logins | `bridge` | Wave 1 |
| L150 | a run knows whether its config came from the default branch | `wiremock` | Wave 3 |
| L190 | a run event degrades unknown inputs to null and rejects impossible ones | `bridge` | Wave 1 |
| L252 | usage totals add every model call and an unknown price makes the cost unknown | `bridge` | Wave 1 |
| L332 | a published pull request review reports one triage event, and only when it publishes | `wiremock` | Wave 3 |
| L377 | an Actions run reports its repository and where its config came from | `wiremock` | Wave 3 |
| L432 | a failing reporter never fails the review | `wiremock` | Wave 3 |
| L472 | an issue that lacks information reports needs-info with the repository ids it was given | `wiremock` | Wave 3 |
| L512 | an AI review reports its findings by category and what the model calls cost | `wiremock` | Wave 3 |
| L580 | the run event sink appends one JSON line per event and is off unless a file is set | `trycmd` | Wave 2 |
| L605 | action.yml preserves workflow-level CENTINELA_RUN_EVENTS_FILE when input is empty | `js-only` | Wave 4 |
| L612 | the reusable workflow passes run-events-file to every Centinela step and uploads it | `js-only` | Wave 4 |
| L646 | skipped PRs emit no events, backwards clocks clamp to 0, and thread verification reports usage | `wiremock` | Wave 3 |
| L733 | ai-review reports author.maintainer, resolved error model, empty exploration usage, and cache-only calls | `wiremock` | Wave 3 |
| L792 | ai-triage measures only its own duration, includes cache tokens, and emits after labels with needs-info status | `wiremock` | Wave 3 |
| L868 | auto-triggered ai-review from triagePullRequest preserves author.maintainer | `wiremock` | Wave 3 |
| L923 | the opt-in label reports a clean issue only when its review required that label | `wiremock` | Wave 3 |
| L958 | clean issues report on each review but not in a backfill, and oversized ai-review reports too-large | `wiremock` | Wave 3 |
| L1029 | ai-review marks findings new or resolved against the previous summary, and skips the maintainer lookup without a reporter | `wiremock` | Wave 3 |
| L1095 | a failed ai-triage call still reports its outcome and what it cost | `wiremock` | Wave 3 |
