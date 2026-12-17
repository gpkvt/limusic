import { groupMixerState, selectGroup, refreshGroup, needsGroupRefresh, previewVolume, shownVolume, commitVolume } from './group-mixer.ts';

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
ok(needsGroupRefresh(state, state.loadedAt! + 120_000), 'stale membership is refreshed');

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

const volumes = groupMixerState<{ id: string; volume: number | null }>();
await selectGroup(volumes, 'group-a', async () => [{ id: 'left', volume: 20 }, { id: 'right', volume: 30 }]);
const writes: [string, number][] = [];
const finishWrites: ((value: number) => void)[] = [];
const write = (id: string, value: number) => {
	writes.push([id, value]);
	return new Promise<number>((resolve) => finishWrites.push(resolve));
};
const shown = (id: string) => shownVolume(volumes, volumes.rows.find((row) => row.id === id)!);
previewVolume(volumes, 'group-a', 'left', 40);
ok(shown('left') === 40 && writes.length === 0, 'drag previews without a network write');
const writing = commitVolume(volumes, 'group-a', 'left', 40, write);
ok(shown('left') === 40 && volumes.writing?.id === 'left' && !volumes.busy, 'write does not lock the mixer');
await commitVolume(volumes, 'group-a', 'left', 50, write);
await commitVolume(volumes, 'group-a', 'left', 60, write);
await commitVolume(volumes, 'group-a', 'right', 70, write);
ok(shown('left') === 60 && shown('right') === 70 && writes.length === 1, 'latest values queue independently');
await refreshGroup(volumes, 'group-a', async () => { throw new Error('must not refresh during writes'); });
finishWrites.shift()!(40);
await Promise.resolve();
ok(shown('left') === 60 && writes[1]?.[1] === 60, 'old readback cannot snap newer intent back');
finishWrites.shift()!(59);
await Promise.resolve();
ok(shown('left') === 59 && writes[2]?.[0] === 'right', 'actual readback shown when latest write completes');
finishWrites.shift()!(70);
await writing;
ok(!volumes.writing && shown('right') === 70 && writes.length === 3, 'writes serialize and intermediate value is skipped');

await commitVolume(volumes, 'group-a', 'right', 80, async () => { throw new Error('timeout'); });
ok(shown('right') === 70 && !!volumes.error && !volumes.writing, 'failed write rolls back to confirmed readback');
const stale = commitVolume(volumes, 'group-a', 'left', 10, write);
await commitVolume(volumes, 'group-a', 'right', 15, write);
await selectGroup(volumes, 'group-b', async () => [{ id: 'left', volume: 90 }]);
finishWrites.shift()!(10);
await stale;
ok(shown('left') === 90 && !volumes.writing && writes.length === 4, 'group change discards stale response and queued writes');
console.log('group mixer volume checks passed');
