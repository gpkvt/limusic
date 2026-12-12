import { strict as assert } from 'node:assert';
import { holdCounter } from './hold.ts';
import { withPending } from './pending-command.ts';

const events: boolean[] = [];
const hold = holdCounter((active) => events.push(active));
let finish!: () => void;
const first = withPending(hold, () => new Promise<void>((resolve) => { finish = resolve; }));
assert.deepEqual(events, [true], 'pending is synchronous, before IPC completion');
const second = withPending(hold, async () => { throw new Error('speaker unavailable'); });
await assert.rejects(second, /speaker unavailable/);
assert.deepEqual(events, [true], 'another action is still outstanding');
finish();
await first;
assert.deepEqual(events, [true, false]);
await assert.rejects(withPending(hold, () => { throw new Error('synchronous failure'); }));
assert.deepEqual(events, [true, false, true, false]);
console.log('pending remote command feedback ok');
