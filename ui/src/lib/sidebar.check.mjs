// Self-check for the sidebar's `local:` filter, run by `pnpm test`:
//
//     node ui/src/lib/sidebar.check.mjs
//
// Prints "ok" and exits 0, or throws on the first broken invariant. `personal.check.ts` covers the
// rule itself (`sidebarVisible`), but that keeps passing if an upstream merge replaces
// `Sidebar.svelte` and nothing calls the rule any more. So this reads the component as text and
// checks that the rows it draws still go through it.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
// Without comments, so a commented-out filter does not count.
const source = readFileSync(join(here, 'components', 'Sidebar.svelte'), 'utf8')
	.replace(/<!--[\s\S]*?-->/g, '')
	.replace(/^\s*\/\/.*$/gm, '');

function ok(cond, what) {
	if (!cond) throw new Error(`FAIL: ${what}`);
}

const rows = source.match(/const playlists = \$derived\(([\s\S]*?)\n\t\);/)?.[1] ?? '';
ok(
	/\.filter\(\s*\(?(\w+)\)?\s*=>\s*sidebarVisible\(\1,\s*reachable\)\s*\)/.test(rows),
	'the sidebar no longer hides `local:` playlists while online'
);
ok(/\{#each playlists as /.test(source), 'the sidebar no longer draws the filtered list');
ok(!/\{#each [^}]*library\.items/.test(source), 'the sidebar draws unfiltered library rows');
// `reachable` decides when they come back. It has to start unknown (hidden) and follow the probe.
ok(
	/let reachable = \$state<boolean \| null>\(null\)/.test(source),
	'`local:` playlists would flash in the sidebar before the first network probe'
);
ok(/invoke<boolean>\('network_reachable'\)/.test(source), 'the sidebar no longer probes the network');

console.log('ok');
