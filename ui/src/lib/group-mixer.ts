// Shared across device picker instances. Keep discovery independent of popup visibility.
export interface GroupMixerState<T> {
	target: string;
	epoch: number;
	rows: T[];
	busy: boolean;
	error: string;
	loadedAt: number | null;
	draft: Record<string, number>;
	queued: Record<string, number>;
	writing: { id: string; value: number } | null;
}

export function groupMixerState<T>(): GroupMixerState<T> {
	return { target: '', epoch: 0, rows: [], busy: false, error: '', loadedAt: null, draft: {}, queued: {}, writing: null };
}

export async function refreshGroup<T>(
	state: GroupMixerState<T>, target: string, read: () => Promise<T[]>
): Promise<void> {
	if (!target || target !== state.target || state.busy || state.writing || Object.keys(state.draft).length) return;
	const epoch = ++state.epoch;
	state.busy = true;
	state.error = '';
	try {
		const rows = await read();
		if (epoch !== state.epoch) return;
		state.rows = rows;
		state.loadedAt = Date.now();
	} catch (error) {
		if (epoch === state.epoch) {
			state.error = String(error);
			state.loadedAt = null;
		}
	} finally {
		if (epoch === state.epoch) state.busy = false;
	}
}

export function selectGroup<T>(
	state: GroupMixerState<T>, target: string, read: () => Promise<T[]>
): Promise<void> | undefined {
	if (state.target === target) return;
	state.epoch++;
	state.target = target;
	state.rows = [];
	state.busy = false;
	state.error = '';
	state.loadedAt = null;
	state.draft = {};
	state.queued = {};
	state.writing = null;
	if (target) return refreshGroup(state, target, read);
}

// Reopening can reuse a recent startup scan; stale membership is refreshed.
export function needsGroupRefresh<T>(state: GroupMixerState<T>, now = Date.now()): boolean {
	return !state.busy && !state.writing && !Object.keys(state.draft).length
		&& (state.loadedAt === null || now - state.loadedAt >= 120_000);
}

type VolumeRow = { id: string; volume: number | null };

export function shownVolume<T extends VolumeRow>(state: GroupMixerState<T>, member: T): number | null {
	return state.draft[member.id] ?? state.queued[member.id]
		?? (state.writing?.id === member.id ? state.writing.value : member.volume);
}

export function previewVolume<T extends VolumeRow>(
	state: GroupMixerState<T>, target: string, id: string, value: number
): void {
	if (!target || target !== state.target || state.busy) return;
	if (!state.rows.some((row) => row.id === id && row.volume !== null)) return;
	state.draft[id] = value;
}

// The speakers share fixed UDP reply ports, so serialize writes globally. Each
// speaker retains only its newest committed value, even while a write is slow.
export async function commitVolume<T extends VolumeRow>(
	state: GroupMixerState<T>, target: string, id: string, value: number,
	write: (id: string, value: number) => Promise<number>
): Promise<void> {
	if (!target || target !== state.target || state.busy) return;
	if (!state.rows.some((row) => row.id === id && row.volume !== null)) return;
	delete state.draft[id];
	state.queued[id] = value;
	if (state.writing) return;
	const epoch = state.epoch;
	state.error = '';
	while (epoch === state.epoch) {
		const next = Object.entries(state.queued)[0];
		if (!next) break;
		const [member, desired] = next;
		delete state.queued[member];
		state.writing = { id: member, value: desired };
		try {
			const actual = await write(member, desired);
			if (epoch !== state.epoch) return;
			state.rows = state.rows.map((row) => row.id === member ? { ...row, volume: actual } : row);
		} catch (error) {
			if (epoch !== state.epoch) return;
			state.error = String(error);
			// A lost acknowledgment may mean the write did happen. Do not
			// suppress a later explicit request on the basis of stale readback.
			state.loadedAt = null;
		}
	}
	if (epoch === state.epoch) state.writing = null;
}
