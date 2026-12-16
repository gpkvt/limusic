// Shared across device picker instances. Keep discovery independent of popup visibility.
export interface GroupMixerState<T> {
	target: string;
	epoch: number;
	rows: T[];
	busy: boolean;
	error: string;
	loadedAt: number | null;
}

export function groupMixerState<T>(): GroupMixerState<T> {
	return { target: '', epoch: 0, rows: [], busy: false, error: '', loadedAt: null };
}

export async function refreshGroup<T>(
	state: GroupMixerState<T>, target: string, read: () => Promise<T[]>
): Promise<void> {
	if (!target || target !== state.target || state.busy) return;
	const epoch = ++state.epoch;
	state.busy = true;
	state.error = '';
	try {
		const rows = await read();
		if (epoch !== state.epoch) return;
		state.rows = rows;
		state.loadedAt = Date.now();
	} catch (error) {
		if (epoch === state.epoch) state.error = String(error);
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
	if (target) return refreshGroup(state, target, read);
}

// Reopening can reuse a recent startup scan; stale membership is refreshed.
export function needsGroupRefresh<T>(state: GroupMixerState<T>, now = Date.now()): boolean {
	return !state.busy && (state.loadedAt === null || !!state.error || now - state.loadedAt >= 30_000);
}
