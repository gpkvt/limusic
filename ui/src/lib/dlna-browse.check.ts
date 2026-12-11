import { advanceBrowse } from './dlna-browse.ts';

function runChecks(advance: typeof advanceBrowse) {
  const ok = (condition: boolean, name: string) => { if (!condition) throw new Error(`FAIL: ${name}`); };
  const page = (start: number, returned: number, total: number) => ({ returned, total, entries: Array.from({length: returned}, (_, i) => ({id: String(start+i), folder: true})) });
  let seen = new Set<string>();
  let r = advance(0, page(0,25,25), null, seen);
  ok(r.next === 25, 'probe past reported 25');
  r = advance(r.next!, page(25,25,25), r.total, seen);
  ok(r.next === 50 && r.total === 50, 'append another capped page');
  r = advance(r.next!, page(50,13,13), r.total, seen);
  ok(r.next === 63, 'probe past short page');
  r = advance(r.next!, page(63,0,0), r.total, seen);
  ok(r.next === null && r.scanned === 63, 'empty page confirms end');
  seen = new Set<string>();
  r = advance(0, page(0,25,100), null, seen);
  let failed = false;
  try { advance(25, page(0,25,100), r.total, seen); } catch { failed = true; }
  ok(failed, 'repeated page fails without appending');
  failed = false;
  try { advance(25, page(25,0,100), 100, seen); } catch { failed = true; }
  ok(failed, 'premature empty page fails');
  r = advance(25, {returned: 25,total:50,entries:[]}, 50, seen);
  ok(r.next === 50, 'advance over filtered entries');
  r = advance(0, page(0,0,0), null, new Set());
  ok(r.next === null, 'empty folder');
  failed = false;
  try { advance(0, {returned: 0,total:0,entries:[{id:'unexpected',folder:true}]}, null,new Set()); } catch { failed = true; }
  ok(failed, 'malformed count');
}

runChecks(advanceBrowse);
console.log('ok');
