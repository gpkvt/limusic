// Evaluated only in the user-initiated Last.fm account setup window.
(function importPair(location, document) {
    // No examination of login forms, cookies, browser storage, or other origins.
    if (location.protocol !== "https:" ||
        !["www.last.fm", "last.fm"].includes(location.hostname) ||
        (location.port && location.port !== "443") ||
        location.username || location.password ||
        !/^\/(?:[a-z]{2}(?:-[a-z]{2})?\/)?api\/accounts?(?:\/[^?#]*)?$/i.test(location.pathname)) return null;
    const body = document.body;
    if (!body) return null;
    const text = body.innerText;
    if (typeof text !== "string" || text.length > 128000) return null;
    const keys = [...text.matchAll(/(?:^|\n)[ \t]*API key[ \t]*:?[ \t]*(?:\r?\n[ \t]*)?([a-f0-9]{32})[ \t]*(?=\r?\n|$)/gi)];
    const secrets = [...text.matchAll(/(?:^|\n)[ \t]*(?:Shared secret|API secret)[ \t]*:?[ \t]*(?:\r?\n[ \t]*)?([a-f0-9]{32})[ \t]*(?=\r?\n|$)/gi)];
    const id = "limusic-confirm-api-import";
    let button = document.getElementById(id);
    if (keys.length !== 1 || secrets.length !== 1) {
        if (button) button.remove();
        return null;
    }
    const key = keys[0][1], secret = secrets[0][1];
    // The confirmation belongs to the exact pair the user saw, even on a SPA update.
    if (button && (!button.limusicMatches || !button.limusicMatches(key, secret))) {
        button.remove();
        button = null;
    }
    // Require a genuine user click on this document. Do not select among several accounts.
    if (!button) {
        button = document.createElement("button");
        button.id = id;
        button.type = "button";
        button.textContent = "Use this API account for Limusic";
        button.style.cssText = "position:fixed;top:12px;right:12px;z-index:2147483647;padding:12px 18px;background:#b90000;color:white;border:2px solid white;border-radius:6px;cursor:pointer;font:16px sans-serif";
        let approved = false;
        button.limusicMatches = (currentKey, currentSecret) => key === currentKey && secret === currentSecret;
        button.limusicApproved = () => approved;
        button.addEventListener("click", event => {
            if (event.isTrusted) approved = true;
        });
        body.appendChild(button);
        return null;
    }
    if (!button.limusicApproved || !button.limusicApproved()) return null;
    return { key, secret };
})(window.location, document)
