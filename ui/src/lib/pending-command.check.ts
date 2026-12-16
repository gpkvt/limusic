import { holdCounter } from './hold.ts';
import { withPending } from './pending-command.ts';

function equalEvents(actual: boolean[], expected: boolean[], message: string): void {
	if (JSON.stringify(actual) !== JSON.stringify(expected)) {
		throw new Error(`FAIL: ${message}: ${JSON.stringify(actual)}`);
	}
}

async function rejects(promise: Promise<unknown>, message: string): Promise<void> {
	try {
		await promise;
	} catch (error) {
		if (error instanceof Error && error.message === message) return;
		throw error;
	}
	throw new Error(`FAIL: expected rejection: ${message}`);
}

const events: boolean[] = [];
const hold = holdCounter((active) => events.push(active));
let finish!: () => void;
const first = withPending(hold, () => new Promise<void>((resolve) => { finish = resolve; }));
equalEvents(events, [true], 'pending is synchronous, before IPC completion');
const second = withPending(hold, async () => { throw new Error('speaker unavailable'); });
await rejects(second, 'speaker unavailable');
equalEvents(events, [true], 'another action is still outstanding');
finish();
await first;
equalEvents(events, [true, false], 'pending clears after completion');
await rejects(withPending(hold, () => { throw new Error('synchronous failure'); }), 'synchronous failure');
equalEvents(events, [true, false, true, false], 'pending clears after synchronous failure');
console.log('pending remote command feedback ok');
