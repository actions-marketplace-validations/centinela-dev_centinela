<p align="center"><img src="./assets/logo.png" alt="Centinela owl" width="128" height="128"></p>

# Centinela

**Language:** English · [Español](./README.es.md)

Centinela gives every pull request and issue from an outside contributor a polite first review, so it reaches the maintainer ready to review.
It posts one comment in the author's language (English or Spanish), keeps it updated, labels the item and sets a commit status that can block the merge.
A maintainer still reviews every contribution.

## Why Centinela

- **Bring your own key (BYOK):** Centinela has no seat fees. Deterministic checks run for $0, and optional AI reviews bill directly to your configured model provider at token cost, with optional USD spending caps.
- **Zero code custody, zero checkout:** your private diffs go directly from your GitHub runner to your model provider without passing through a third-party review SaaS, and contributed code is never checked out or executed.
- **Signal over comment spam:** deterministic gates catch missing context, workflow hazards and risky dependencies before spending a token; a critic pass drops low-signal AI findings before posting, and suggestion threads close automatically once a push fixes them, while maintainer findings stay open for a maintainer to confirm.

## What it checks

| Area         | Pull request                                                                                      |
| ------------ | ------------------------------------------------------------------------------------------------- |
| Description  | Conventional Commit title and the sections of your pull request template                          |
| Evidence     | Screenshots for UI changes, reproduction steps for fixes, tests for new source code               |
| Size         | Lines changed without lockfiles or generated files; large pull requests are asked to split        |
| Language     | Typos in added lines; optionally the Spanish register and locale key parity                       |
| Safety       | Workflows, lockfiles, licenses, install scripts, binaries, hidden Unicode, secrets, encoded blobs |
| Identity     | Commits that carry a maintainer identity without a verified signature                             |
| Dependencies | New npm dependencies, their license and how long ago the version was published                    |

Bug reports need steps to reproduce, expected and actual behavior, the version and the operating system.
Reports that look like a vulnerability are pointed to your security policy.

Findings fall into three groups: **to move forward** (the author fixes it), **needs a maintainer review**, and **suggestions** that never block.
The status fails while either of the first two has items. The `triage: approved` label accepts them for the current content: it follows a new commit with an identical tree (a squash or a reworded message) as long as the review finds nothing new, and any other push needs a new approval.

On a later review, items it did not report before are marked **new**, and the comment says how many from the last review are resolved.
A first-time contributor gets a welcome that links your contributing guide: `CONTRIBUTING.md`, `.github/CONTRIBUTING.md` or `docs/CONTRIBUTING.md`, or the path in `links.contributing`.

## Commands and follow-up

The author or a maintainer can comment on a pull request or issue:

- `/centinela recheck` runs the checks again, for example after a dependency is old enough or the template changed.
- `/centinela review` asks AI for a deep agentic review (maintainers only; pass `--full` to bypass incremental diffing or `--again` to re-run on the same commit).
- `/centinela pause` stops automatic reviews on a pull request, and `/centinela resume` restarts them and re-checks it (maintainers only).
- `/centinela resolve` resolves Centinela's outdated or addressed review threads; `--all` resolves every open one (maintainers only).
- `/centinela triage` runs AI issue triage: duplicates, already-fixed checks and contribution direction (maintainers only).
- `/centinela learn` harvests recent maintainer reviews and post-merge regressions (reverts/hotfixes) to propose learned rules, `rules.astGrep`, and `ai.pathInstructions` (maintainers only).
- `/centinela help` lists the commands.

Replying to a Centinela review thread or mentioning `@centinela` answers questions grounded in your rules and records dismissals for self-learning. Centinela reacts with 👀 when it starts and 👍 when it finishes.

## AI review, Smart Issue Triage and Self-Learning

- **Cost-tiered incremental AI review (`ai.autoReview: "tiered"`):** runs a fast review automatically on ready external pull requests, upgrades to deep agentic review (with read-only GitHub API exploration tools `search_code`, `read_file`, `list_dir`, `list_open_prs` + a slim hunk-based critic verifier) on large PRs, critical paths, or on demand via `centinela: ai-review` / `/centinela review`. Subsequent pushes review only files whose git blob SHA changed (immune to `git merge main` and rebases), with per-PR hourly/total caps (`ai.maxAutoReviewsPerHour`, `ai.maxAutoReviewsPerPr`), optional USD spending caps (`ai.maxCostUsdPerReview`, `ai.maxCostUsdPerMonth`, `ai.showCost`), and zero-SDK BYOK support for Anthropic, OpenAI/OpenRouter, Gemini, and GitHub Models.
- **PR hygiene:** detects merge conflicts, stale branches, sequential SQL migration collisions (e.g. `0102` vs `main` at `0108`), overlapping commits across open PRs, and failing CI checks, flipping between `status: waiting-on-author` and `status: ready-for-maintainer`.
- **Smart Issue Manager (`issues.aiTriage: true`):** recognizes engineering code-level bug reports without blocking them on end-user forms, auto-labels issues, flags duplicates and bugs already fixed by a recent merged PR, and writes a contribution brief when someone offers a PR.
- **3-tier multi-project self-learning (`learnings`):** merges shared global rules (`<shared>/learnings/global.json`), active stack rules (`<shared>/learnings/stacks/<stack>.json`), and local repo rules (`.github/centinela/learnings.json`). Harvests maintainer review comments, reactions, and recent post-merge regressions (reverts and hotfix PRs via `learnings.harvestRegressions` / `learnings.regressionLookbackDays`), routes candidates by scope (`global` / `stack` / `repo`) with strict privacy isolation (`shareScope: "public-only"`), retires noisy rules, and proposes review-gated `rules.astGrep`, `ai.pathInstructions`, and `rules.custom` promotions. See [examples/centinela-memory/learnings/global.json](./examples/centinela-memory/learnings/global.json).
- **Fleet onboarding & Tier 2 execution:** use the reusable workflow ([reusable-centinela.yml](./.github/workflows/reusable-centinela.yml)), config `"extends"`, `npm run init -- --maintainer <login> --shared <owner>/centinela-memory@main --write`, and the isolated opt-in Tier 2 template ([examples/centinela-execute.yml](./examples/centinela-execute.yml)). Run `npm run eval` to verify precision and recall against historical fixtures.

A maintainer applies the `centinela: ai-review` label to a pull request, or comments `/centinela review`, to have Claude do a deep review: freezes, memory leaks and performance first, then bugs and edge cases, security, workarounds that hide a problem, departures from your written rules, missing or hollow tests, and duplication. It reads the diff, the full new version of the changed files, the unchanged files they import (relative and `@/` imports) and your project rules. Findings that sit on a changed line are posted as review comments on that line (with the default `ai.profile: "chill"`, only the ones worth a maintainer look; suggestions stay folded in the summary), in a review that only comments and never requests changes, with a one-click suggestion when the fix is a small edit of those lines; the rest, with a summary, go in a separate comment in the author's language. When the pull request closes a same-repo issue (`Closes #123`), that comment also says whether each linked issue is met, partial or unmet. Centinela removes the label when it finishes, so applying it again after a new commit asks for another review; with the comment, `--again` reviews the same commit once more.

- Only maintainers can ask for it, and it runs once per commit, so its cost stays in your hands.
- The diff and description are passed as untrusted data, the model has no tools, and its findings never change the Centinela status.
- It reads the files in `ai.rules` (`AGENTS.md` and `CLAUDE.md` by default) from the base branch as project rules.
- Full files are added up to `ai.maxFileTokens` (60,000 by default); a diff above `ai.maxInputTokens` (180,000) is not sent. A review of a mid-sized pull request costs a few tens of cents.
- A later review never repeats an inline comment it already posted.

It supports both zero-SDK BYOK API keys (`anthropic-api-key`, `gemini-api-key`, `openai-api-key` + optional `openai-base-url`, or `github-models-token` with `models: read`) and secretless [Anthropic workload identity federation](https://platform.claude.com/docs/en/manage-claude/wif-providers/github-actions). For WIF, connect a GitHub Actions workload in the Claude Console whose rule matches `ref` `refs/heads/main`, the `Centinela` workflow and the `pull_request_target` and `issue_comment` events, then set the four IDs as repository variables and add `id-token: write` to the job, as in [examples/centinela.yml](./examples/centinela.yml):

```bash
gh variable set ANTHROPIC_FEDERATION_RULE_ID --body fdrl_...
gh variable set ANTHROPIC_ORGANIZATION_ID --body <organization-id>
gh variable set ANTHROPIC_SERVICE_ACCOUNT_ID --body svac_...
gh variable set ANTHROPIC_WORKSPACE_ID --body wrkspc_...
```

The rule is what protects your account: the four IDs are not secret and show up in public logs, and any workflow that can request an identity token can try them. Matching the repository, branch and event is not enough, because another workflow in the same repository also passes. Give the rule the `workspace:inference` scope and a condition that names the workflow file:

```text
claims.event_name in ["pull_request_target", "issue_comment", "issues", "pull_request_review_comment", "workflow_dispatch", "schedule"]
  && claims.workflow_ref == "<owner>/<repo>/.github/workflows/centinela.yml@refs/heads/main"
```

List only the events your workflow uses. If you also run the Tier 2 template, accept `centinela-execute.yml` too. Renaming the file or the default branch makes Claude answer 401 until you update the rule.

A dedicated workspace with a monthly spend limit caps what reviews can cost.

Once a day it also gives a first review to open contributions it never saw, such as those opened before Centinela was installed, up to ten per run. It looks at items waiting on their author (`status: waiting-on-author` or `needs-info`). After `lifecycle.remindAfterDays` without activity from the author (14 by default) it posts one reminder in the author's language. Closing is off by default; set `lifecycle.closeAfterDays` to close the item that many days after the reminder, with a message that invites the author to come back. Approved items, items waiting on a maintainer, drafts and maintainer items are never touched.

## How it stays safe

- It runs on `pull_request_target`, `issues`, `issue_comment` and a daily `schedule`, and never checks out or executes contributed code. It reads the pull request only through the GitHub API.
- It reads its config from the base branch, so a pull request cannot change its own rules.
- When the API returns a truncated diff it fails closed and asks for a maintainer.
- It reviews an item again only when something it reads changes: a new commit, the title, the description, the opt-in or approval labels, or its rules.

## Setup

To onboard another repository in one step with the CLI:

```bash
npx github:centinela-dev/centinela init --dir ../<repo> --mode all --provider anthropic --write
npx github:centinela-dev/centinela check-config ../<repo>/.github/centinela.json
npx github:centinela-dev/centinela doctor --dir ../<repo>
npx github:centinela-dev/centinela review --staged --format prompt
```

Or install globally (`npm i -g github:centinela-dev/centinela`) to run `centinela init`, `centinela doctor`, and `centinela review` directly.

Run `centinela doctor` to verify Node version, config schema, local BYOK credentials, `typos`/`ast-grep` binaries, workflow alignment, and, in public repositories, the [event policy](#public-repositories-allow-pull_request_target) (read-only through `gh`; `--offline` skips it). Run `centinela review` locally before opening a PR (`--staged` reads directly from the git index, `--base main` diffs against a branch, `--ai` enables BYOK AI review, and `--format prompt` outputs a structured prompt for coding agents such as Claude Code, Cursor or Antigravity).

Use `--mode team` for private/internal repositories (generates a safer `pull_request` workflow), `--mode external` for outside-contributor triage, or `--mode all` for both. Add `--schedule` if you also want daily stale reminders and backfill. With `pull_request`, the workflow file comes from the pull request branch, so `team` trusts every same-repo author not to edit it.

Or set it up manually:

1. Copy [examples/centinela.yml](./examples/centinela.yml) to `.github/workflows/centinela.yml` (or call [reusable-centinela.yml](./.github/workflows/reusable-centinela.yml)).
2. Add `.github/centinela.json` with what is specific to your project. Every key is optional; see [Configuration](#configuration).
3. Optional, to post with the Centinela name and avatar: install the Centinela GitHub App on the repository and set its credentials.

   ```bash
   gh variable set CENTINELA_APP_CLIENT_ID --body <client-id>
   gh secret set CENTINELA_APP_PRIVATE_KEY < centinela.private-key.pem
   ```

   Without them it posts as `github-actions`.

4. After the first run, make the `centinela` status a required check in the branch rules.

In default `mode: "external"`, maintainer contributions are skipped unless they carry the `triage` label. Set `"mode": "team"` or `"mode": "all"` to review internal team PRs automatically (with `pullRequest.relaxForTeam: true` relaxing missing template/screenshot blockers to suggestions for verified `write+` team members). Drafts and bots are always skipped.

### Public repositories: allow pull_request_target

GitHub blocks `pull_request_target` in public repositories unless an Actions policy allows it. A blocked run ends in `startup_failure` with no jobs or logs and cannot be rerun, so pull requests get no review. Private repositories are not affected.

Allow it only for the Centinela workflow in **Settings → Actions → Policies**, or run this with admin access to the repository:

```bash
gh api -X POST repos/OWNER/REPO/actions/policies --input - <<'JSON'
{
  "name": "Allow Centinela events",
  "enforcement": "active",
  "conditions": { "workflow_path": { "include": [".github/workflows/centinela.yml"], "exclude": [] } },
  "rules": [{ "type": "restrict_action_events", "parameters": { "allowed_events": [
    "pull_request_target", "issues", "issue_comment", "pull_request_review_comment",
    "pull_request_review", "schedule", "workflow_dispatch"
  ] } }]
}
JSON
```

The policy is an allowlist for that file: it must list every event the workflow uses, or those runs are blocked too. Organizations can have their own policies as well. `centinela doctor` checks the repository's policies (not the organization's) and the latest runs. After a blocked run, edit the pull request description to start a new one.

## Configuration

`.github/centinela.json` is merged over [src/defaults.json](./src/defaults.json) and supports editor autocomplete via `"$schema": "https://raw.githubusercontent.com/centinela-dev/centinela/v1/schema/centinela.schema.json"`: objects merge key by key, and lists replace the default list.
The exception is `paths.sensitive`, which always keeps the built-in floor (workflows, lockfiles, `CODEOWNERS`, licenses, security policy, `.npmrc`).

| Key                                                      | Purpose                                                                                     |
| -------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| `mode`                                                   | `"external"` (default), `"team"` (internal PRs only), or `"all"` (every PR)                 |
| `maintainers`                                            | Logins whose identity is protected and whose pull requests count as team contributions      |
| `license`                                                | Your license, named when a dependency license is rejected                                   |
| `pullRequest.conventionalTitle`, `relaxForTeam`, `walkthrough` | Require Conventional Commit titles; relax template/screenshot blockers for team; collapsible layer walkthrough + effort (1–5) + validated Mermaid |
| `pullRequest.sections`                                   | `"template"` reads them from your pull request template; or a list with names per language  |
| `paths.ui`, `source`, `tests`                            | Globs that decide when screenshots and tests are needed                                     |
| `paths.sensitive`                                        | Extra paths that always need a maintainer                                                   |
| `size`                                                   | Files left out of the size, and the bucket from which a split is suggested                  |
| `language.typos`, `typosExclude`                         | Typo check on added lines                                                                   |
| `language.output`, `formality`, `reviewLanguage`         | Pin UI language (`auto`/`en`/`es`), Spanish register (`usted`/`tu`) and AI review language  |
| `language.spanishRegister`                               | `{ "register": "usted" or "tu", "paths": [...] }` flags voseo, and tú in usted copy         |
| `language.localeParity`                                  | `{ "dir": "src/locales", "languages": ["en", "es"] }` flags keys missing in a language      |
| `stack`                                                  | `"auto"` detects the stack packs below from the base branch; a list forces them             |
| `rules.workflows`                                        | Check changed workflows for injection, privileged checkouts, pins and timeouts              |
| `rules.custom`, `rules.astGrep`                          | Regex rules and optional structural `ast-grep` rules from the base branch (pass `ast-grep: 'true'` in your workflow to install SHA256-verified `ast-grep`; files `ast-grep` cannot check are flagged for a maintainer) |
| `deps`                                                   | Minimum release age in days and blocked license prefixes                                    |
| `issues.productName`, `bugLabel`                         | Names used in bug report checks                                                             |
| `ai.provider`, `model`, `effort`, `rules`, `inline`      | Provider (`auto`/`anthropic`/`openai`/`gemini`/`github-models`), model, rules and inline    |
| `ai.profile`, `ai.agentPrompt`                           | Noise profile (`"chill"` collapses suggestions; `"assertive"` posts all inline) and collapsible Prompt for AI Agents (`"auto"`/`"always"`/`"off"`) |
| `ai.pathInstructions`                                    | Glob-scoped review instructions `{ paths, instructions }` injected when matching files edit |
| `ai.incremental`, `maxAutoReviewsPerHour`, `maxAutoReviewsPerPr` | Per-file `blobSha` incremental reviews and hourly/per-PR auto-review caps           |
| `ai.maxCostUsdPerReview`, `maxCostUsdPerMonth`, `showCost` | Optional per-review threshold that downgrades `deep` to `fast` and then skips exploration, never a hard abort (it compares the worst case, with up to 64k output tokens on `deep` and 16k on `fast`, or on OpenAI 25k in both for GPT-5.6 and later on its own API and 16k in both otherwise, so a cap below that output cost always downgrades), monthly cap on the recorded cost of PR reviews in GitHub Actions (automatic reviews also pause when the history cannot be read, or when a configured model or one used this month has no listed price; excludes `verifyOpenThreads`, issue triage, conversations, local CLI `--ai`, small concurrent-PR races, and reviews that fail or that a new push or edit cancels before they finish, which the provider may still bill; manual `/centinela review` stays available), and footer cost display (`false`). Costs are estimates from the price table in `src/lib/providers.mjs`, so the caps are only as accurate as its prices; the per-review threshold is skipped for a model it does not list |
| `ai.maxInputTokens`, `maxFileTokens`, `maxRelatedTokens` | Input limit, and how much of it changed and imported files may use                          |
| `learnings.harvestRegressions`, `regressionLookbackDays` | Harvest recent merged revert/hotfix PRs (`true`, `30` days default, `1–180`) into review-gated learning, `rules.astGrep`, and `ai.pathInstructions` proposals |
| `lifecycle.remindAfterDays`, `closeAfterDays`            | Days before the reminder (`null` turns it off) and before closing after it (off by default) |
| `links.security`, `rules`, `contributing`                | Repository paths, one string or one per language, linked from the comment                   |
| `labels`, `optInLabel`, `overrideLabel`, `statusContext` | Names and colors Centinela uses                                                             |

## Required sections

By default Centinela reads `.github/pull_request_template.md` from the base branch. A heading whose body prompts the author with an HTML comment is required; checklists and headings such as Screenshots, Notes or Linked issues are optional.
Common synonyms count: a body with **Verification**, **Checks** or **Evidence** fills a **Testing** section, **Summary** or **Description** fills **What**, and Spanish headings such as **Qué** or **Cómo probar** work too.
A repository without a template only gets the title check.

## Stack packs

Centinela reads the base branch tree and its package manifests, turns on the packs that match, and names them in the comment footer.
Each pack adds rules for added lines and paths that need screenshots, tests or a maintainer.

| Pack        | Detected by                                         | Looks for                                                                                                                             |
| ----------- | --------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| Electron    | an `electron` dependency                            | Disabled sandbox or isolation, Node modules in preload, remote module, `sendSync`, `openExternal`, sync I/O in main                   |
| React       | a `react` dependency                                | `dangerouslySetInnerHTML`, async functions passed to `useEffect`                                                                      |
| Node server | `fastify`, `express`, `@trpc/server`, `koa`, `hono` | Sync I/O in server code, SQL built with template interpolation                                                                        |
| Swift       | `Package.swift`, an Xcode project or `project.yml`  | Uncommented `@unchecked Sendable`, `nonisolated(unsafe)`, `DispatchQueue.main.sync`, thread sleeps, hand edits to an XcodeGen project |
| Rust        | `Cargo.toml`                                        | `unsafe` code, changes to `build.rs`                                                                                                  |

Changed workflows and actions (`action.yml`) are always checked: untrusted text in `run:` scripts, `pull_request_target`, `workflow_run` and `issue_comment` jobs that reference the PR head, `permissions: write-all`, third-party actions without a SHA pin, and jobs without `timeout-minutes`.

## Project rules

`rules.custom` turns the invariants in your `AGENTS.md` into checks. A rule with a `pattern` fires on each added line that matches; a rule with only `paths` fires once for each changed file.

```json
{
  "rules": {
    "custom": [
      {
        "id": "tenant-scope",
        "severity": "maintainer",
        "paths": ["packages/server/src/trpc/routers/**"],
        "pattern": "\\.from\\(",
        "unless": "tenantId",
        "message": {
          "en": "Every query must scope by ctx.tenantId.",
          "es": "Toda consulta debe filtrar por ctx.tenantId."
        }
      }
    ]
  }
}
```

Keys: `id`, `severity` (`blocking`, `maintainer` or `suggestion`), `message` (a string or one per language), `pattern` and `flags`, `unless` (skip lines that also match it), `paths`, `exclude`, and `tests: true` to include test files.

A `pattern` does not run on lines over 2,000 characters. Each file with skipped lines gets one `pattern-line-too-long` finding, with the highest severity among the skipped rules; use `paths` or `exclude` to leave out minified files. Centinela also warns, without failing, when a `pattern` or `unless` could stall on a crafted line or cannot be checked for it.

## Trying a change

Run it against a real pull request without posting anything:

```bash
GITHUB_REPOSITORY=owner/repo GH_TOKEN=$(gh auth token) \
  node src/centinela.mjs --dry-run --force --pr 123 --config path/to/centinela.json
```

`npm test` runs the suite. Add `--review` to see the size of the AI review prompt; with `--dry-run` it calls nothing.
Centinela uses Node.js built-ins plus the official Claude SDK, which is installed only when the AI review is configured.

## Run events

Set the `run-events-file` input (or `CENTINELA_RUN_EVENTS_FILE`) to a path and Centinela appends one JSON line each time a run publishes a result: the deterministic checks, the AI review or the AI issue triage.
An AI issue triage whose model call fails publishes nothing, but still reports its outcome and cost.
An issue that passes the checks reports too, even though Centinela leaves no comment on it; the daily backfill skips those.
Dry runs and skipped contributions report nothing.

```yaml
- uses: centinela-dev/centinela@v1
  with:
    run-events-file: ${{ runner.temp }}/centinela-events.jsonl
```

With the reusable workflow, pass a path relative to the workspace; the file is uploaded as the `centinela-run-events` artifact.

```yaml
jobs:
  centinela:
    uses: centinela-dev/centinela/.github/workflows/reusable-centinela.yml@v1
    with:
      run-events-file: centinela-events.jsonl
    secrets:
      CENTINELA_APP_PRIVATE_KEY: ${{ secrets.CENTINELA_APP_PRIVATE_KEY }}
      ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}
```

Pass only the secrets you use: `CENTINELA_APP_PRIVATE_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `GEMINI_API_KEY`. Avoid `secrets: inherit`, which is meant to hand over every secret in the repository.

Each line follows [`schema/run-event.schema.json`](./schema/run-event.schema.json): repository and pull request numbers, outcome, counts per group, rule ids, a repository-scoped fingerprint per finding, the labels Centinela set, engine version, whether the config came from the default branch, tokens and estimated cost.
It never carries code, comment text, file paths or logins, so you can upload the file as an artifact or feed a dashboard without exposing the contribution.
Set the `cloud-url` input (the reusable workflow takes it under `with:` too), or the repository or organization variable `CENTINELA_CLOUD_URL` that [examples/centinela.yml](./examples/centinela.yml), the reusable workflow and a workflow from `centinela init` read, to send the same events to a Centinela Cloud server.
When the server does not answer or is unavailable, Centinela tries up to three times before it logs the failure.
The job signs in with its own GitHub Actions identity, so it needs `id-token: write` and no extra secret; the token's audience is the origin of the URL; it is off unless you set it. That token also names the repository, branch and actor, so the server sees them even though the event does not.
From code, pass `onRunComplete(event)` to `triagePullRequest`, `triageIssue` or `runAiReview`; a reporter that throws is logged and never fails the review.

## Versions

Pin `centinela-dev/centinela@v1` for the latest compatible release, or a full commit SHA to review every update yourself.
A new rule or message changes the rules version, so each open contribution is reviewed once more after you update.

## License

[Apache-2.0](./LICENSE)
