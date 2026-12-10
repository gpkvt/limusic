// Fixture-only tests of the exact Rust-embedded JS. No real account or credentials.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const script = readFileSync(new URL('../../../src-tauri/src/lastfm_key_import.js', import.meta.url), 'utf8');
const key = 'a'.repeat(32);
const secret = 'b'.repeat(32);
const location = {
    protocol: 'https:', hostname: 'www.last.fm', port: '',
    username: '', password: '', pathname: '/api/accounts'
};
const sample = `Application name\tLimusic\nAPI key\t${key}\nShared secret\t${secret}\nRegistered to\tExample`;

function fixture(text, url = location) {
    let button = null;
    let click = null;
    const document = {
        body: { innerText: text, appendChild(element) { button = element; } },
        getElementById() { return button; },
        createElement() {
            return {
                style: {},
                remove() { button = null; click = null; },
                addEventListener(_type, callback) { click = callback; }
            };
        }
    };
    return {
        run() { return runInNewContext(script, { window: { location: url }, document }); },
        click(trusted) { click?.({ isTrusted: trusted }); },
        hasButton() { return !!button; },
        replaceText(next) { document.body.innerText = next; }
    };
}
let f = fixture(sample);
assert.equal(f.run(), null);
assert.ok(f.hasButton());
f.click(false);
assert.equal(f.run(), null);
f.click(true);
assert.equal(f.run().key, key);
assert.equal(f.run().secret, secret);

f = fixture(`API key:\n${key}\nAPI secret:\n${secret}`);
f.run();
f.click(true);
assert.equal(f.run().secret, secret);

// Do not apply a click on one account to a different account shown later.
f.replaceText(`API key: ${'c'.repeat(32)}\nShared secret: ${secret}`);
assert.equal(f.run(), null);
assert.ok(f.hasButton());
f.click(true);
assert.equal(f.run().key, 'c'.repeat(32));

for (const url of [
    { ...location, hostname: 'www.last.fm.example.org' },
    { ...location, pathname: '/login' },
    { ...location, pathname: '/api/auth' },
    { ...location, protocol: 'http:' },
    { ...location, port: '444' },
    { ...location, username: 'test' }
]) {
    f = fixture(sample, url);
    assert.equal(f.run(), null);
    assert.equal(f.hasButton(), false);
}
for (const text of [
    `API key: ${key}`,
    sample + '\nAPI key: ' + key,
    sample + '\nShared secret: ' + secret,
    `API key: ${key}0\nShared secret: ${secret}`,
    `API key: ${key}\nShared secret: invalid`
]) {
    f = fixture(text);
    assert.equal(f.run(), null);
    assert.equal(f.hasButton(), false);
}
console.log('Last.fm browser credential import: fixture checks passed');
