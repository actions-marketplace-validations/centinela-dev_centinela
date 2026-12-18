import { strict as assert } from 'node:assert';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import {
  checkEventPolicy,
  diagnoseRepo,
  EVENT_POLICY_DOCS,
  parseGitHubRemote,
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
  workflow_dispatch:
`;
const ALL_EVENTS = ['pull_request_target', 'issues', 'schedule', 'workflow_dispatch'];

const httpError = status => Object.assign(new Error('gh failed'), { status: 1, stderr: `gh: Not Found (HTTP ${status})\n` });

const policy = (overrides = {}) => ({
  id: 1,
  name: 'Allow Centinela events',
  enforcement: 'active',
  conditions: { workflow_path: { include: [REL], exclude: [] } },
  rules: [{ type: 'restrict_action_events', parameters: { allowed_events: ALL_EVENTS } }],
  ...overrides,
});

/** Fake `gh api`: maps an API path prefix to a value or an Error to throw. */
function fakeGh(routes) {
  const calls = [];
  const gh = apiPath => {
    calls.push(apiPath);
    const key = Object.keys(routes)
      .sort((a, b) => b.length - a.length)
      .find(prefix => apiPath.startsWith(prefix));
    if (!key) throw httpError(404);
    const value = routes[key];
    if (value instanceof Error) throw value;
    return typeof value === 'function' ? value(apiPath) : value;
  };
  return { gh, calls };
}

const publicRepo = { 'repos/o/r': { visibility: 'public' } };
const noRuns = { 'repos/o/r/actions/workflows/': { workflow_runs: [] } };
const run = (opts, routes) => checkEventPolicy({ workflow: { rel: REL, text: WORKFLOW }, repo: 'o/r', ...opts, gh: fakeGh(routes).gh });

test('workflowEvents reads block, flow and scalar triggers and ignores comments', () => {
  assert.deepEqual(workflowEvents(WORKFLOW), ALL_EVENTS);
  assert.deepEqual(workflowEvents('on: [pull_request_target, issues]\n'), ['pull_request_target', 'issues']);
  assert.deepEqual(workflowEvents('on: {pull_request_target: {types: [a, b]}, issues: null}\n'), ['pull_request_target', 'issues']);
  assert.deepEqual(workflowEvents('"on": pull_request\n'), ['pull_request']);
  assert.deepEqual(workflowEvents('on:\n  # pull_request_target:\n  pull_request:\n'), ['pull_request']);
  assert.deepEqual(workflowEvents('jobs: {}\n'), []);
});

test('parseGitHubRemote accepts https, ssh and scp-like remotes only', () => {
  assert.deepEqual(parseGitHubRemote('git@github.com:o/r.git'), { host: 'github.com', repo: 'o/r' });
  assert.deepEqual(parseGitHubRemote('https://github.com/o/r'), { host: 'github.com', repo: 'o/r' });
  assert.deepEqual(parseGitHubRemote('ssh://git@ghe.example.com:22/o/r.git'), { host: 'ghe.example.com', repo: 'o/r' });
  assert.equal(parseGitHubRemote('/tmp/some/dir'), null);
  assert.equal(parseGitHubRemote('https://github.com/o'), null);
});

test('policyCoversWorkflow follows include, exclude, globs and ~ALL', () => {
  const at = (include, exclude = []) => ({ conditions: { workflow_path: { include, exclude } } });
  assert.equal(policyCoversWorkflow(at([REL]), REL), true);
  assert.equal(policyCoversWorkflow(at([]), REL), true, 'empty include means every workflow');
  assert.equal(policyCoversWorkflow(at(['~ALL']), REL), true);
  assert.equal(policyCoversWorkflow(at(['.github/workflows/*.yml']), REL), true);
  assert.equal(policyCoversWorkflow(at(['.github/**/centinela.yml']), REL), true);
  assert.equal(policyCoversWorkflow(at(['.github/workflows/other.yml']), REL), false);
  assert.equal(policyCoversWorkflow(at([], [REL]), REL), false, 'exclude wins');
  assert.equal(policyCoversWorkflow({}, REL), true);
});

test('event-policy is skipped when the workflow does not use pull_request_target', () => {
  const result = checkEventPolicy({ workflow: { rel: REL, text: 'on:\n  pull_request:\n' }, repo: 'o/r', gh: () => assert.fail('no API calls') });
  assert.equal(result, null);
});

test('event-policy passes for private repositories without reading policies', () => {
  const { gh, calls } = fakeGh({ 'repos/o/r': { visibility: 'private' } });
  const result = checkEventPolicy({ workflow: { rel: REL, text: WORKFLOW }, repo: 'o/r', gh });
  assert.equal(result.status, 'ok');
  assert.match(result.detail, /private/);
  assert.deepEqual(calls, ['repos/o/r']);
});

test('event-policy passes when an active policy allows every event, fetching rules the list leaves out', () => {
  const { gh, calls } = fakeGh({
    ...publicRepo,
    ...noRuns,
    'repos/o/r/actions/policies?': { policies: [{ id: 1, name: 'Allow Centinela events', enforcement: 'active' }] },
    'repos/o/r/actions/policies/1': policy(),
  });
  const result = checkEventPolicy({ workflow: { rel: REL, text: WORKFLOW }, repo: 'o/r', gh });
  assert.equal(result.status, 'ok', result.detail);
  assert.match(result.detail, /"Allow Centinela events" allows pull_request_target/);
  assert.ok(calls.includes('repos/o/r/actions/policies/1'));
  assert.ok(calls.some(c => c.startsWith('repos/o/r/actions/workflows/centinela.yml/runs?event=pull_request_target')));
});

test('event-policy warns when no active policy allows pull_request_target', () => {
  for (const policies of [
    [],
    [policy({ enforcement: 'disabled' })],
    [policy({ conditions: { workflow_path: { include: ['.github/workflows/other.yml'], exclude: [] } } })],
    [policy({ rules: [{ type: 'restrict_action_events', parameters: { allowed_events: ['issues'] } }] })],
  ]) {
    const result = run({}, { ...publicRepo, ...noRuns, 'repos/o/r/actions/policies?': { policies } });
    assert.equal(result.status, 'warn');
    assert.match(result.detail, /no active Actions policy allows pull_request_target/);
    assert.ok(result.detail.includes(EVENT_POLICY_DOCS));
  }
});

test('event-policy warns when the allowlist leaves out an event the workflow uses', () => {
  const allowed = ['pull_request_target', 'issues', 'workflow_dispatch'];
  const result = run({}, {
    ...publicRepo,
    ...noRuns,
    'repos/o/r/actions/policies?': { policies: [policy({ rules: [{ type: 'restrict_action_events', parameters: { allowed_events: allowed } }] })] },
  });
  assert.equal(result.status, 'warn');
  assert.match(result.detail, /does not list `schedule`/);
  assert.doesNotMatch(result.detail, /no active Actions policy/);
});

test('event-policy warns when the latest run ended in startup_failure, and not for an older one', () => {
  const routes = runs => ({
    ...publicRepo,
    'repos/o/r/actions/policies?': { policies: [policy()] },
    'repos/o/r/actions/workflows/': { workflow_runs: runs },
  });
  const blocked = run({}, routes([
    { status: 'in_progress', conclusion: null },
    { status: 'completed', conclusion: 'startup_failure', created_at: '2026-12-17T19:51:56Z' },
  ]));
  assert.equal(blocked.status, 'warn');
  assert.match(blocked.detail, /latest pull_request_target run \(2026-12-17\) ended in startup_failure/);

  const recovered = run({}, routes([
    { status: 'completed', conclusion: 'success' },
    { status: 'completed', conclusion: 'startup_failure' },
  ]));
  assert.equal(recovered.status, 'ok');
});

test('event-policy never passes when it cannot read the repository or its policies', () => {
  const cases = [
    [{ 'repos/o/r': httpError(404) }, /could not read o\/r \(GitHub answered HTTP 404\)/],
    [{ ...publicRepo, ...noRuns, 'repos/o/r/actions/policies?': httpError(403) }, /could not read the Actions policies of o\/r \(GitHub answered HTTP 403; reading them needs admin access\)/],
    [
      { ...publicRepo, ...noRuns, 'repos/o/r/actions/policies?': { policies: [{ id: 9, name: 'Org rule', enforcement: 'active' }] }, 'repos/o/r/actions/policies/9': httpError(403) },
      /could not read policy "Org rule"/,
    ],
    [{ 'repos/o/r': Object.assign(new Error('spawn gh ENOENT'), { code: 'ENOENT' }) }, /`gh` is not installed/],
  ];
  for (const [routes, pattern] of cases) {
    const result = run({}, routes);
    assert.equal(result.status, 'warn');
    assert.match(result.detail, pattern);
  }
  const noRepo = checkEventPolicy({ workflow: { rel: REL, text: WORKFLOW }, repo: null, gh: () => assert.fail('no API calls') });
  assert.equal(noRepo.status, 'warn');
  assert.match(noRepo.detail, /--repo owner\/name/);
});

test('doctor resolves the repository from origin, honors --repo and --offline, and validates --repo', async () => {
  const dir = await mkdtemp(path.join(tmpdir(), 'centinela-event-policy-'));
  try {
    await mkdir(path.join(dir, '.github/workflows'), { recursive: true });
    await writeFile(path.join(dir, REL), WORKFLOW);
    const ghCalls = [];
    const execImpl = (bin, args, opts) => {
      if (bin === 'git' && args[0] === 'rev-parse') return `${dir}\n`;
      if (bin === 'git' && args[0] === 'remote') return 'git@github.com:o/r.git\n';
      if (bin === 'gh') {
        ghCalls.push({ args, timeout: opts?.timeout });
        const apiPath = args.at(-1);
        if (apiPath === 'repos/o/r' || apiPath === 'repos/x/y') return JSON.stringify({ visibility: 'public' });
        if (apiPath.includes('/actions/policies?')) return JSON.stringify({ policies: [] });
        throw httpError(404);
      }
      throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
    };
    const base = { dir, env: {}, nodeVersion: '26.14.0', execImpl };

    const fromOrigin = diagnoseRepo(base).checks.find(c => c.name === 'event-policy');
    assert.equal(fromOrigin.status, 'warn');
    assert.match(fromOrigin.detail, /o\/r is public and no active Actions policy/);
    assert.deepEqual(ghCalls[0].args, ['api', 'repos/o/r']);
    assert.ok(ghCalls[0].timeout >= 10000, 'network calls get a longer timeout');

    ghCalls.length = 0;
    const logs = [];
    assert.equal(runDoctorCli(['--dir', dir, '--repo', 'x/y', '--json'], msg => logs.push(msg), base), 0);
    assert.deepEqual(ghCalls[0].args, ['api', 'repos/x/y']);
    assert.match(JSON.parse(logs[0]).checks.find(c => c.name === 'event-policy').detail, /x\/y is public/);

    ghCalls.length = 0;
    assert.equal(diagnoseRepo({ ...base, offline: true }).checks.some(c => c.name === 'event-policy'), false);
    assert.equal(ghCalls.length, 0);

    assert.throws(() => runDoctorCli(['--dir', dir, '--repo', 'not a repo'], () => {}, base), /invalid --repo/);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('init points pull_request_target workflows to the event policy section and warns', async () => {
  const dir = await mkdtemp(path.join(tmpdir(), 'centinela-init-policy-'));
  try {
    for (const mode of ['external', 'all']) {
      assert.ok(scaffoldForRepo({ dir, mode }).workflow.includes(EVENT_POLICY_DOCS), `${mode} template links the section`);
      const logs = [];
      runInitCli([`--dir=${dir}`, `--mode=${mode}`], msg => logs.push(msg));
      assert.ok(logs.some(msg => msg.includes(EVENT_POLICY_WARNING)), `${mode} prints the warning`);
    }
    const logs = [];
    runInitCli([`--dir=${dir}`, '--mode=team'], msg => logs.push(msg));
    assert.equal(logs.some(msg => msg.includes(EVENT_POLICY_DOCS)), false, 'team uses pull_request');

    const example = await readFile(new URL('../examples/centinela.yml', import.meta.url), 'utf8');
    assert.ok(example.includes(EVENT_POLICY_DOCS));
    for (const [file, heading] of [
      ['README.md', '### Public repositories: allow pull_request_target'],
      ['README.es.md', '### Repositorios públicos: permitir pull_request_target'],
    ]) {
      const readme = await readFile(new URL(`../${file}`, import.meta.url), 'utf8');
      assert.ok(readme.includes(heading), `${file} has the section`);
      assert.match(readme, /gh api -X POST repos\/OWNER\/REPO\/actions\/policies/);
      for (const event of ['pull_request_target', 'issues', 'issue_comment', 'pull_request_review_comment', 'pull_request_review', 'schedule', 'workflow_dispatch']) {
        assert.ok(readme.includes(`"${event}"`), `${file} allows ${event}`);
      }
    }
    assert.ok(EVENT_POLICY_DOCS.endsWith('#public-repositories-allow-pull_request_target'));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
