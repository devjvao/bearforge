import assert from 'node:assert/strict';
import test from 'node:test';
import { createAdvisorySession } from '../frontend/advisory-session.mjs';
import { bindAdvisoryView } from '../frontend/advisory-view.mjs';

const tick = () => new Promise(resolve => setImmediate(resolve));
const complete = advisories => ({ advisories, capped: false, inaccessible: false });

function scanFixture() {
  const calls = [];
  const scans = [];
  let token = 0;
  const session = createAdvisorySession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'begin_advisory_scan') return String(++token);
    if (command === 'cancel_advisory_scan') return;
    assert.equal(command, 'scan_path_advisories');
    const done = Promise.withResolvers();
    scans.push(done);
    return done.promise;
  });
  return { calls, scans, session };
}

test('advisories use only explicit local checks for the current scope', async () => {
  const { calls, scans, session } = scanFixture();
  session.setTarget('workspace', 'D:/One', 'one');
  assert.deepEqual(calls, []);
  const workspaceCheck = session.check();
  await tick();
  assert.deepEqual(calls, [
    ['begin_advisory_scan', undefined],
    ['scan_path_advisories', { scope: 'workspace', workspaceId: 'one', expectedFolder: 'D:/One', requestId: '1' }],
  ]);
  const result = complete([{ kind: 'unmanaged_clone', path: 'D:\\One\\local' }]);
  scans[0].resolve(result);
  await workspaceCheck;
  session.setTarget('workspace', 'D:/One', 'one');
  assert.equal(session.state.result, result);

  session.setTarget('storage', 'D:\\Bare');
  assert.equal(session.state.result, null);
  assert.equal(calls.length, 2);
  const storageCheck = session.check();
  await tick();
  assert.deepEqual(calls.slice(-2), [
    ['begin_advisory_scan', undefined],
    ['scan_path_advisories', { scope: 'storage', expectedFolder: 'D:\\Bare', requestId: '2' }],
  ]);
  scans[1].resolve(complete([]));
  await storageCheck;
});

test('switching away and back discards both stale advisories and stale failures', async () => {
  const { calls, scans, session } = scanFixture();
  const checks = [];
  for (const id of ['one', 'two', 'one']) {
    session.setTarget('workspace', 'D:/work/' + id, id);
    checks.push(session.check());
    await tick();
  }
  assert.deepEqual(calls.filter(([cmd]) => cmd === 'cancel_advisory_scan').map(([, args]) => args.requestId), ['1', '2']);
  scans[1].reject('Old check failed.');
  scans[0].resolve(complete([{ kind: 'unmanaged_clone', path: 'D:\\One\\old' }]));
  await Promise.all(checks.slice(0, 2));
  assert.equal(session.state.result, null);
  assert.equal(session.state.error, '');
  assert.equal(session.state.checking, true);
  const result = complete([{ kind: 'unmanaged_linked_worktree', path: 'D:\\One\\new', branch: 'review' }]);
  scans[2].resolve(result);
  await checks[2];
  assert.equal(session.state.result, result);
});

test('a saved folder change invalidates a scan for the same workspace ID', async () => {
  const { calls, scans, session } = scanFixture();
  session.setTarget('workspace', 'D:/old', 'same');
  const previous = session.check();
  await tick();
  session.setTarget('workspace', 'D:/moved', 'same');
  assert.deepEqual(calls.at(-1), ['cancel_advisory_scan', { requestId: '1' }]);
  scans[0].resolve(complete([{ kind: 'unmanaged_clone', path: 'D:/old/local' }]));
  await previous;
  assert.equal(session.state.result, null);
  const current = session.check();
  await tick();
  assert.equal(calls.at(-1)[1].expectedFolder, 'D:/moved');
  assert.equal(calls.at(-1)[1].workspaceId, 'same');
  scans[1].resolve(complete([]));
  await current;
});

test('delayed token allocation is canceled before the next workspace scan starts', async () => {
  const firstToken = Promise.withResolvers();
  const checks = [];
  let starts = 0;
  const session = createAdvisorySession(async (command, args) => {
    checks.push([command, args]);
    if (command === 'begin_advisory_scan') return ++starts === 1 ? firstToken.promise : '2';
    if (command === 'cancel_advisory_scan') return;
    assert.equal(command, 'scan_path_advisories');
    return complete([]);
  });
  session.setTarget('workspace', 'D:/work/old', 'old');
  const old = session.check();
  await tick();
  session.setTarget('workspace', 'D:/work/new', 'new');
  const current = session.check();
  await tick();
  assert.equal(starts, 1);
  firstToken.resolve('1');
  await Promise.all([old, current]);
  assert.deepEqual(checks.filter(([cmd]) => cmd === 'scan_path_advisories'), [
    ['scan_path_advisories', { scope: 'workspace', workspaceId: 'new', expectedFolder: 'D:/work/new', requestId: '2' }],
  ]);
  assert.ok(checks.some(([cmd, args]) => cmd === 'cancel_advisory_scan' && args.requestId === '1'));
});

test('cancel and navigation clear advisory state without starting another check', async () => {
  const { calls, scans, session } = scanFixture();
  session.setTarget('storage', 'D:\\Bare');
  const check = session.check();
  await tick();
  session.cancel();
  scans[0].resolve(complete([{ kind: 'unregistered_bare', path: 'D:\\Bare\\manual.git' }]));
  await check;
  assert.equal(session.state.checking, false);
  assert.equal(session.state.canceled, true);
  assert.equal(session.state.result, null);
  session.setTarget(null);
  assert.equal(session.state.canceled, false);
  await session.check();
  assert.equal(calls.filter(([cmd]) => cmd === 'begin_advisory_scan').length, 1);
});

class Element {
  constructor() {
    this.children = [];
    this.listeners = {};
    this.attributes = new Map();
    this.textContent = '';
  }
  append(...values) { this.children.push(...values); }
  replaceChildren(...values) { this.children = values; }
  addEventListener(name, action) { this.listeners[name] = action; }
  setAttribute(name, value) { this.attributes.set(name, value); }
  removeAttribute(name) { this.attributes.delete(name); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
  focus() { document.activeElement = this; }
  get text() {
    return [this.textContent, ...this.children.map(child => child.text ?? child)].join(' ');
  }
}

function advisoryElements() {
  const keys = ['advisories', 'advisory-check', 'advisory-cancel', 'advisory-status', 'advisory-error', 'advisory-rows'];
  return Object.fromEntries(keys.map(key => ['workspace-' + key, new Element()]));
}

test('advisory controls preserve keyboard focus through scan start and completion', () => {
  const previousDocument = globalThis.document;
  globalThis.document = { createElement: () => new Element() };
  try {
    const elements = advisoryElements();
    const check = elements['workspace-advisory-check'];
    const cancel = elements['workspace-advisory-cancel'];
    let starts = 0;
    const session = {
      state: { checking: false, canceled: false, result: null },
      check() {
        ++starts;
        Object.assign(session.state, { checking: true, canceled: false, result: null });
        render(true);
      },
      cancel() {
        Object.assign(session.state, { checking: false, canceled: true });
        render(true);
      },
    };
    const render = bindAdvisoryView(elements, 'workspace', session);
    render(true);
    check.focus();
    check.listeners.click();
    assert.equal(document.activeElement, check);
    assert.equal(check.disabled, false);
    assert.equal(check.getAttribute('aria-disabled'), 'true');
    assert.equal(cancel.hidden, false);
    check.listeners.click();
    assert.equal(starts, 1);

    cancel.focus();
    Object.assign(session.state, { checking: false, result: complete([]) });
    render(true);
    assert.equal(document.activeElement, check);
    assert.equal(check.getAttribute('aria-disabled'), null);
    assert.equal(cancel.hidden, true);

    check.listeners.click();
    cancel.focus();
    cancel.listeners.click();
    assert.equal(document.activeElement, check);
    assert.equal(cancel.hidden, true);
  } finally {
    if (previousDocument === undefined) delete globalThis.document;
    else globalThis.document = previousDocument;
  }
});

test('in-place invalidation returns focus to Check and navigation leaves focus alone', () => {
  const previousDocument = globalThis.document;
  globalThis.document = { createElement: () => new Element() };
  try {
    const elements = advisoryElements();
    const check = elements['workspace-advisory-check'];
    const cancel = elements['workspace-advisory-cancel'];
    const session = { state: { checking: true, canceled: false, result: null, error: '' }, check() {}, cancel() {} };
    const render = bindAdvisoryView(elements, 'workspace', session);
    render(true);
    cancel.focus();
    session.state.checking = false;
    render(true);
    assert.equal(document.activeElement, check);

    const destination = new Element();
    destination.focus();
    render(false);
    assert.equal(document.activeElement, destination);
  } finally {
    if (previousDocument === undefined) delete globalThis.document;
    else globalThis.document = previousDocument;
  }
});

test('the idle advisory live region stays exposed and repeated renders preserve its text', () => {
  const previousDocument = globalThis.document;
  globalThis.document = { createElement: () => new Element() };
  try {
    const elements = advisoryElements();
    const status = elements['workspace-advisory-status'];
    let writes = 0, content = '';
    Object.defineProperty(status, 'textContent', {
      get: () => content,
      set: value => { ++writes; content = value; },
    });
    const session = { state: { checking: false }, check() {}, cancel() {} };
    const render = bindAdvisoryView(elements, 'workspace', session);
    render(true);
    assert.equal(status.hidden, false);
    assert.equal(writes, 0);
    session.state.checking = true;
    render(true);
    render(true);
    assert.match(content, /Checking local folders/);
    assert.equal(writes, 1);
  } finally {
    if (previousDocument === undefined) delete globalThis.document;
    else globalThis.document = previousDocument;
  }
});

test('a successful mutation can invalidate a same-target advisory without starting a scan', async () => {
  const { calls, scans, session } = scanFixture();
  session.setTarget('storage', 'D:/Bare');
  const scan = session.check();
  await tick();
  session.invalidateScope('storage');
  scans[0].resolve(complete([{ kind: 'unregistered_bare', path: 'D:/Bare/api.git' }]));
  await scan;
  assert.equal(session.state.result, null);
  assert.equal(session.state.checking, false);
  assert.deepEqual(calls.map(([command]) => command), ['begin_advisory_scan', 'scan_path_advisories', 'cancel_advisory_scan']);
});

test('advisory panels render Git types, paths, and managed relationships separately', () => {
  const previousDocument = globalThis.document;
  globalThis.document = { createElement: () => new Element() };
  try {
    const elements = advisoryElements();
    const session = {
      state: { result: complete([
        { kind: 'unmanaged_clone', path: 'D:\\Project\\local' },
        { kind: 'unmanaged_linked_worktree', path: 'D:\\Project\\review', branch: 'feature/x', repositoryId: 'team-api' },
        { kind: 'unmanaged_linked_worktree', path: 'D:\\Project\\detached', repositoryId: 'team-api' },
        { kind: 'unregistered_bare', path: 'D:\\Bare\\manual.git' },
        { kind: 'origin_changed', path: 'D:\\Bare\\team-api.git', repositoryId: 'team-api' },
      ]) },
      check() {}, cancel() {},
    };
    const render = bindAdvisoryView(elements, 'workspace', session);
    render(true);
    const { children } = elements['workspace-advisory-rows'];
    assert.equal(children.length, 5);
    assert.match(children[0].text, /Unmanaged Git clone.*D:\\Project\\local/);
    assert.match(children[1].text, /Unmanaged linked worktree.*D:\\Project\\review.*feature\/x.*team-api/);
    assert.match(children[2].text, /Unmanaged linked worktree.*D:\\Project\\detached.*Detached HEAD.*team-api/);
    assert.match(children[1].text, /different workspace.*managed destination/i);
    assert.match(children[1].text, /branch.*another path.*different branch/i);
    assert.match(children[3].text, /Unregistered bare repository.*D:\\Bare\\manual\.git.*Local folder/);
    assert.match(children[4].text, /Origin changed.*D:\\Bare\\team-api\.git.*team-api.*verify/i);

    session.state.result = { advisories: [], capped: true, inaccessible: true };
    render(true);
    assert.match(elements['workspace-advisory-status'].text, /scan limit/i);
    assert.match(elements['workspace-advisory-status'].text, /could not be checked/i);
    assert.doesNotMatch(elements['workspace-advisory-status'].text, /No unmanaged/i);
    assert.equal(elements['workspace-advisory-rows'].hidden, true);

    render(false);
    assert.equal(elements['workspace-advisories'].hidden, true);
    assert.equal(elements['workspace-advisory-rows'].children.length, 0);
  } finally {
    if (previousDocument === undefined) delete globalThis.document;
    else globalThis.document = previousDocument;
  }
});
