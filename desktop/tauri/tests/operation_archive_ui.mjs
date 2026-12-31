import assert from 'node:assert/strict';
import test from 'node:test';
import { createOperationSession } from '../frontend/operation-session.mjs';
import { createWorktreeAddSession } from '../frontend/worktree-add-session.mjs';

for (const kind of ['import', 'add']) {
  test(kind + ' archives only the reviewed record and reloads pending operations', async () => {
    const calls = [];
    const archive = '/data/operations/archived/record.json';
    const workspaceId = kind === 'add' ? 'original' : undefined;
    let pending = [{ id:'record', workspaceId, canResume:true, canArchive:true }];
    const invoke = async (command, args) => {
      calls.push([command, args]);
      if (command.startsWith('list_')) return pending;
      if (command === 'review_operation_archive') return { token:'review', archive, entries:[] };
      if (command === 'cancel_operation_archive') return;
      if (command === 'confirm_operation_archive') {
        pending = [];
        return archive;
      }
      throw Error('Unexpected ' + command);
    };
    const reloaded = [];
    const reload = async (...args) => { reloaded.push(args); };
    const session = kind === 'add'
      ? createWorktreeAddSession(invoke, () => {}, reload)
      : createOperationSession(kind, invoke, () => {}, reload);
    await session.loadOperations();
    await session.reviewAbandon('other');
    assert.equal(calls.length, 1);
    await session.reviewAbandon('record');
    assert.deepEqual(calls.at(-1), ['review_operation_archive', { kind, id:'record' }]);
    await session.cancelAbandon();
    assert.deepEqual(calls.at(-1), ['cancel_operation_archive', { token:'review' }]);
    await session.reviewAbandon('record');
    await session.confirmAbandon();
    assert.deepEqual(calls.at(-2), ['confirm_operation_archive', { token:'review' }]);
    assert.equal(session.state.operations.length, 0);
    assert.deepEqual(reloaded, [[workspaceId, undefined, true]]);
    assert.ok(session.state.feedback.includes(archive));
    assert.equal(session.state.abandon, null);
  });
}
