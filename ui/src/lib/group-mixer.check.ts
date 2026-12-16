import { groupMixerState, selectGroup, refreshGroup, needsGroupRefresh } from './group-mixer.ts';

function ok(condition: boolean, message: string): void {
	if (!condition) throw new Error(`FAIL: ${message}`);
}

const state = groupMixerState<string>();
let calls = 0;
let finish!: (rows: string[]) => void;
const first = selectGroup(state, 'group-a', () => {
	calls++;
	return new Promise<string[]>((resolve) => { finish = resolve; });
});
ok(state.busy && calls === 1, 'selection starts discovery without opening the menu');
ok(selectGroup(state, 'group-a', async () => { calls++; return []; }) === undefined,
	'second picker does not start duplicate discovery');
ok(!needsGroupRefresh(state), 'opening during preload does not start a second request');
await refreshGroup(state, 'group-a', async () => { calls++; return []; });
ok(calls === 1, 'manual refresh does not overlap preload');
finish(['left', 'right']);
await first;
ok(!state.busy && state.rows.join(',') === 'left,right', 'preloaded members are available');
ok(!needsGroupRefresh(state, state.loadedAt!), 'opening a fresh group reuses members');
ok(needsGroupRefresh(state, state.loadedAt! + 30_000), 'stale membership is refreshed');

let finishOld!: (rows: string[]) => void;
const old = selectGroup(state, 'group-b', () => new Promise<string[]>((resolve) => { finishOld = resolve; }));
await selectGroup(state, 'group-c', async () => ['new']);
finishOld(['old']);
await old;
ok(state.rows.join(',') === 'new' && !state.busy, 'late response cannot replace current group');

await refreshGroup(state, 'group-c', async () => { throw new Error('offline'); });
ok(!!state.error && needsGroupRefresh(state), 'failed preload is retryable');
selectGroup(state, '', async () => { throw new Error('unexpected scan'); });
ok(state.rows.length === 0 && !state.busy && !state.error, 'local output clears cached group');
console.log('group mixer preload checks passed');
