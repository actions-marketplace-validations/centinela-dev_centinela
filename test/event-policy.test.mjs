import { strict as assert } from 'node:assert';
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import {
  checkEventPolicy,
  diagnoseRepo,
  EVENT_POLICY_DOCS,
  policyCoversWorkflow,
  runDoctorCli,
  workflowEvents,
} from '../src/cli-doctor.mjs';
import { EVENT_POLICY_WARNING, runInitCli, scaffoldForRepo } from '../src/cli-init.mjs';

const REL = '.github/workflows/centinela.yml';
const WORKFLOW = `name: Centinela
on:
  pull_request_target:
    types: [opened]
  issues:
  schedule:
    - cron: '23 9 * * *'
`;
const ALL_EVENTS = ['pull_request_target', 'issues', 'schedule'];
const REPO = 'repos/{owner}/{repo}';
const POLICIES = `${REPO}/actions/policies?`;
const RUNS = `${REPO}/actions/workflows/centinela.yml/runs`;

const httpError = status => Object.assign(new Error('gh failed'), { stderr: `gh: Not Found (HTTP ${status})\n` });
const allow = events => [{ type: 'restrict_action_events', parameters: { allowed_events: events } }];
const policy = (overrides = {}) => ({
  id: 1,
  name: 'Allow Centinela events',
  enforcement: 'active',
  conditions: { workflow_path: { include: [REL], exclude: [] } },
  rules: allow(ALL_EVENTS),
  ...overrides,
});

/** Runs the check against a fake `gh` that maps an API path prefix to a value or an Error to throw. */
function run(routes, text = WORKFLOW) {
  const calls = [];
  const gh = apiPath => {
    calls.push(apiPath);
    const key = Object.keys(routes)
      .sort((a, b) => b.length - a.length)
      .find(prefix => apiPath.startsWith(prefix));
    if (!key) throw httpError(404);
    if (routes[key] instanceof Error) throw routes[key];
    return routes[key];
  };
  return { ...checkEventPolicy({ workflow: { rel: REL, text }, gh }), calls };
}

const publicRepo = { [REPO]: { full_name: 'o/r', visibility: 'public' } };
const withPolicies = (policies, extra = {}) => ({ ...publicRepo, [POLICIES]: { total_count: policies.length, policies }, ...extra });

test('workflowEvents reads block, flow and scalar triggers and ignores comments', () => {
  assert.deepEqual(workflowEvents(WORKFLOW), ALL_EVENTS);
  assert.deepEqual(workflowEvents('on:\n- pull_request_target\n- issues\njobs: {}\n'), ['pull_request_target', 'issues']);
  assert.deepEqual(workflowEvents('on: [pull_request_target, issues]\n'), ['pull_request_target', 'issues']);
  assert.deepEqual(workflowEvents('"on": pull_request\n'), ['pull_request']);
  assert.deepEqual(workflowEvents('on:\n  # pull_request_target:\n  pull_request:\n'), ['pull_request']);
  assert.deepEqual(workflowEvents("on:\n  schedule:\n  - cron: '0 9 * * *'\n  issues:\n"), ['schedule', 'issues'], 'a list under an event is not an event');
});

test('policyCoversWorkflow follows include, exclude, globs and ~ALL', () => {
  const at = (include, exclude = []) => ({ conditions: { workflow_path: { include, exclude } } });
  assert.equal(policyCoversWorkflow(at([]), REL), true, 'empty include means every workflow');
  assert.equal(policyCoversWorkflow(at(['~ALL']), REL), true);
  assert.equal(policyCoversWorkflow(at(['.github/workflows/*.yml']), REL), true);
  assert.equal(policyCoversWorkflow(at(['.github/workflows/other.yml']), REL), false);
  assert.equal(policyCoversWorkflow(at([], [REL]), REL), false, 'exclude wins');
  assert.equal(policyCoversWorkflow(at(['.github/workflows/{centinela,other}.yml']), REL), true, 'braces');
  assert.equal(policyCoversWorkflow(at(['.github/workflows/[cx]entinela.yml']), REL), true, 'brackets');
});

test('event-policy skips workflows without pull_request_target and passes private repositories', () => {
  assert.equal(checkEventPolicy({ workflow: { rel: REL, text: 'on:\n  pull_request:\n' }, gh: () => assert.fail('no API calls') }), null);
  const result = run({ [REPO]: { full_name: 'o/r', visibility: 'private' } });
  assert.equal(result.status, 'ok');
  assert.deepEqual(result.calls, [REPO]);
});

test('event-policy passes when an active policy allows every event, fetching the rules the list leaves out', () => {
  const result = run(withPolicies([{ id: 1, name: 'Allow Centinela events', enforcement: 'active' }], {
    [`${REPO}/actions/policies/1`]: policy(),
    [RUNS]: { workflow_runs: [] },
  }));
  assert.equal(result.status, 'ok', result.detail);
  assert.match(result.detail, /o\/r is public and policy "Allow Centinela events" allows pull_request_target/);
  assert.match(result.detail, /Organization policies were not checked\.$/);
});

test('event-policy warns when no policy allows the event or a policy leaves out one the workflow uses', () => {
  for (const policies of [[], [policy({ enforcement: 'disabled' })], [policy({ conditions: { workflow_path: { include: ['x.yml'] } } })]]) {
    assert.match(run(withPolicies(policies)).detail, /no active Actions policy allows pull_request_target/);
  }
  const narrow = run(withPolicies([policy(), policy({ id: 2, name: 'Org', conditions: {}, rules: allow(['pull_request_target', 'issues']) })]));
  assert.equal(narrow.status, 'warn');
  assert.match(narrow.detail, /policy "Org" does not list `schedule`/);
});

test('event-policy flags a latest startup_failure run as a warning, or as a note once a policy allows the event', () => {
  const failed = [{ status: 'in_progress' }, { status: 'completed', conclusion: 'startup_failure', created_at: '2026-12-17T19:51:56Z' }];
  const blocked = run(withPolicies([], { [RUNS]: { workflow_runs: failed } }));
  assert.equal(blocked.status, 'warn');
  assert.match(blocked.detail, /latest pull_request_target run \(2026-12-17\) ended in startup_failure, which may mean GitHub blocked it/);
  const fixed = run(withPolicies([policy()], { [RUNS]: { workflow_runs: failed } }));
  assert.equal(fixed.status, 'ok', fixed.detail);
  assert.match(fixed.detail, /ended in startup_failure; if GitHub blocked it, edit the pull request description to start a new run/);
  const older = run(withPolicies([policy()], { [RUNS]: { workflow_runs: [{ status: 'completed', conclusion: 'success' }, failed[1]] } }));
  assert.doesNotMatch(older.detail, /startup_failure/);
});

test('event-policy survives unexpected policy shapes and prints policy names safely', () => {
  for (const [routes, pattern] of [
    [withPolicies([{ id: 9, name: 'Org rule', enforcement: 'active' }], { [`${REPO}/actions/policies/9`]: null }), /could not read policy "Org rule" \(unexpected response\)/],
    [withPolicies([policy({ conditions: { workflow_path: { include: [REL], exclude: 'x' } }, rules: 'x' })]), /no active Actions policy allows/],
    [{ ...publicRepo, [POLICIES]: { policies: 'x' } }, /unexpected Actions policies response from o\/r/],
  ]) {
    const result = run(routes);
    assert.equal(result.status, 'warn', result.detail);
    assert.match(result.detail, pattern);
  }
  const forged = run(withPolicies([policy({ name: 'x\n✔ event-policy: ok\u001b[2K' })]));
  assert.doesNotMatch(forged.detail, /[\n\u001b]/);
  assert.match(forged.detail, /policy "x\\n✔ event-policy: ok\\u001b\[2K" allows/);
});

test('event-policy never passes when it cannot verify the repository, the policies or the runs', () => {
  for (const [routes, pattern] of [
    [{ [REPO]: httpError(404) }, /could not read the repository \(GitHub answered HTTP 404; pass --repo owner\/name\)/],
    [{ [REPO]: { full_name: 'o/r' } }, /could not determine the visibility of o\/r/],
    [{ ...publicRepo, [POLICIES]: httpError(403) }, /HTTP 403; reading them needs admin access/],
    [{ ...publicRepo, [POLICIES]: { total_count: 101, policies: [policy()] } }, /read 1 of 101 Actions policies/],
    [withPolicies([policy(), { id: 9, name: 'Org rule', enforcement: 'active' }], { [`${REPO}/actions/policies/9`]: httpError(403) }), /could not read policy "Org rule"/],
  ]) {
    const result = run(routes);
    assert.equal(result.status, 'warn', result.detail);
    assert.match(result.detail, pattern);
  }
  assert.match(run(withPolicies([policy()], { [RUNS]: httpError(500) })).detail, /Recent runs not checked \(GitHub answered HTTP 500\)/);
  assert.doesNotMatch(run(withPolicies([policy()])).detail, /Recent runs not checked/, 'a 404 means no runs yet');
});

test('doctor asks gh for the repository of the checkout or --repo, honors --offline, and validates --repo', async () => {
  const dir = await realpath(await mkdtemp(path.join(tmpdir(), 'centinela-event-policy-')));
  try {
    await mkdir(path.join(dir, '.github/workflows'), { recursive: true });
    await writeFile(path.join(dir, REL), WORKFLOW);
    const ghCalls = [];
    const execImpl = (bin, args, opts) => {
      if (bin === 'git' && args[0] === 'rev-parse') return `${dir}\n`;
      if (bin === 'gh') {
        ghCalls.push({ args, cwd: opts.cwd, repo: opts.env.GH_REPO, timeout: opts.timeout });
        if (args[1] === REPO) return JSON.stringify({ full_name: 'o/r', visibility: 'private' });
      }
      throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
    };
    const base = { dir, env: {}, nodeVersion: '26.14.0', execImpl };

    assert.equal(diagnoseRepo(base).checks.find(c => c.name === 'event-policy').status, 'ok');
    assert.deepEqual(ghCalls, [{ args: ['api', REPO], cwd: dir, repo: undefined, timeout: 10000 }]);

    ghCalls.length = 0;
    assert.equal(runDoctorCli(['--dir', dir, '--repo', 'x/y'], () => {}, base), 0);
    assert.equal(ghCalls[0].repo, 'x/y');

    ghCalls.length = 0;
    diagnoseRepo({ ...base, offline: true });
    assert.equal(ghCalls.length, 0);

    for (const invalid of ['not a repo', 'o/..', 'o/r/x', 'host/o/r']) {
      assert.throws(() => runDoctorCli(['--dir', dir, `--repo=${invalid}`], () => {}, base), /invalid --repo/, invalid);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('init points pull_request_target workflows to the event policy section and warns', async () => {
  const dir = await mkdtemp(path.join(tmpdir(), 'centinela-init-policy-'));
  try {
    for (const mode of ['external', 'all', 'team']) {
      const expected = mode !== 'team';
      assert.equal(scaffoldForRepo({ dir, mode }).workflow.includes(EVENT_POLICY_DOCS), expected, `${mode} template`);
      const logs = [];
      runInitCli([`--dir=${dir}`, `--mode=${mode}`], msg => logs.push(msg));
      assert.equal(logs.some(msg => msg.includes(EVENT_POLICY_WARNING)), expected, `${mode} warning`);
      assert.equal(logs.at(-1), 'Pass --write to write these files.', `${mode} ends with the --write hint`);
    }
    const example = await readFile(new URL('../examples/centinela.yml', import.meta.url), 'utf8');
    assert.ok(example.includes(EVENT_POLICY_DOCS));
    for (const [file, heading] of [
      ['README.md', '### Public repositories: allow pull_request_target'],
      ['README.es.md', '### Repositorios públicos: permitir pull_request_target'],
    ]) {
      assert.ok((await readFile(new URL(`../${file}`, import.meta.url), 'utf8')).includes(heading), file);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
