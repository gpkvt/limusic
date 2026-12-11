// A deterministic local illustration, not an album image or an online lookup.
// Only numeric hues and XML-escaped text are inserted into the SVG.
export function generatedDlnaCover(id: string, title: string): string {
	let hash = 2166136261;
	for (const ch of id) hash = Math.imul(hash ^ ch.charCodeAt(0), 16777619) >>> 0;
	const hue = hash % 360;
	const words = Array.from(title.trim().replace(/[\u0000-\u001f\u007f-\u009f\ud800-\udfff]/g, ' '));
	const name = words.slice(0, 27).join('').trim() + (words.length > 27 ? '…' : '');
	const label = (name || 'Playlist').replace(/[&<>"']/g, ch =>
		({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&apos;' })[ch]!);
	const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="400" height="400" viewBox="0 0 400 400">
<defs><linearGradient id="g" x2="1" y2="1"><stop stop-color="hsl(${hue},55%,28%)"/><stop offset="1" stop-color="hsl(${(hue+45)%360},65%,15%)"/></linearGradient></defs>
<rect width="400" height="400" fill="url(#g)"/><circle cx="285" cy="145" r="115" fill="none" stroke="#fff" stroke-opacity=".15" stroke-width="2"/><circle cx="285" cy="145" r="82" fill="none" stroke="#fff" stroke-opacity=".15" stroke-width="2"/><circle cx="285" cy="145" r="49" fill="#fff" fill-opacity=".09"/>
<path d="M170 100v128a33 25 0 1 1-15-21v-97l100-24v112a33 25 0 1 1-15-21v-75z" fill="#fff" fill-opacity=".88"/>
<text x="24" y="338" font-family="sans-serif" font-weight="600" font-size="21" fill="white">${label}</text><text x="24" y="366" font-family="sans-serif" font-size="13" letter-spacing="3" fill="#fff" fill-opacity=".7">PLAYLIST</text></svg>`;
	return 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg);
}
