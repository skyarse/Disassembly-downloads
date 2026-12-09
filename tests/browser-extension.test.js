const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { readFileSync } = require("node:fs");
const { test } = require("node:test");
const { runInNewContext } = require("node:vm");

const background = readFileSync("browser-extension/background.js", "utf8");

function start(browser, item, sendNativeMessage, tabsInput = [], locale = "en-US", sessionStore = null) {
    let onChanged;
    let onCreated;
    const badges = [];
    const getTabs = typeof tabsInput === "function"
        ? tabsInput
        : () => (Array.isArray(tabsInput) ? tabsInput : (tabsInput ? [tabsInput] : []));
    const api = {
        i18n: { getUILanguage: () => locale },
        downloads: {
            onCreated: { addListener: callback => { onCreated = callback; } },
            onChanged: { addListener: callback => { onChanged = callback; } },
            search: async ({ id }) => id === 7 ? [item] : [],
        },
        tabs: {
            query: async () => getTabs(),
        },
        runtime: { sendNativeMessage },
        action: {
            setBadgeText: async ({ text }) => { badges.push(text); },
            setTitle: async () => {},
        },
    };
    if (sessionStore) {
        api.storage = {
            session: {
                set: async values => { Object.assign(sessionStore, values); },
                get: async key => ({ [key]: sessionStore[key] }),
                remove: async key => { delete sessionStore[key]; },
            },
        };
    }
    runInNewContext(background, { [browser]: api, URL });
    return { handler: onChanged, onCreated, badges };
}

test("sends the original page, download URL and destination only after completion", async () => {
    const sent = [];
    const { handler, badges } = start("browser", {
        filename: "/run/media/user/Drive/Новая папка/f.zip",
        url: "https://files.test/download",
        finalUrl: "https://cdn.test/temporary",
        referrer: "https://site.test/releases/v1?utm_source=feed#files",
        fileSize: 27,
    }, async (host, payload) => {
        sent.push([host, JSON.parse(JSON.stringify(payload))]);
        return { ok: true };
    });
    await handler({ id: 7, state: { current: "interrupted" } });
    assert.deepEqual(sent, []);
    await handler({ id: 7, state: { current: "complete" } });
    assert.deepEqual(sent, [["net.skyarse.downloads_triage", {
        path: "/run/media/user/Drive/Новая папка/f.zip",
        page: "https://site.test/releases/v1",
        file: "https://files.test/download",
        size: 27,
    }]]);
    assert.deepEqual(badges, [""]);
});

test("matches background source tab by origin even after switching tabs and across MV3 restarts", async () => {
    const sent = [];
    const sessionStore = {};
    const item = {
        id: 7,
        filename: "/home/user/Downloads/app.AppImage",
        url: "https://objects.githubusercontent.com/release/app.AppImage",
        referrer: "https://github.com/",
        fileSize: 100,
    };
    const first = start("chrome", item, async () => ({ ok: true }), [
        { url: "http://192.168.1.113:7681/", active: true, lastAccessed: 300 },
        {
            url: "https://github.com/skyarse/Disassembly-downloads/releases/tag/v0.1.5?utm_medium=social#assets",
            active: false,
            lastAccessed: 200,
        },
    ], "en-US", sessionStore);
    await first.onCreated({ id: 7, incognito: false });
    const restarted = start("chrome", item, async (_, payload) => {
        sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, [
        { url: "http://192.168.1.113:7681/", active: true, lastAccessed: 400 },
    ], "en-US", sessionStore);
    await restarted.handler({ id: 7, state: { current: "complete" } });
    assert.equal(
        sent[0].page,
        "https://github.com/skyarse/Disassembly-downloads/releases/tag/v0.1.5"
    );
    assert.deepEqual(sessionStore, {});
});

test("resolves blob and same-site downloads without attaching unrelated active tabs", async () => {
    const sent = [];
    const openTabs = [
        { url: "http://192.168.1.113:7681/", active: true, lastAccessed: 500 },
        { url: "https://v2.vost.pw/tip/tv/3485-sword.html", active: false, lastAccessed: 400 },
    ];
    const blobRun = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/133337474.mp4",
        url: "blob:https://v2.vost.pw/550e8400-e29b-41d4-a716-446655440000",
        referrer: "",
        fileSize: 149000000,
    }, async (_, payload) => {
        sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, openTabs);
    await blobRun.onCreated({ id: 7, incognito: false });
    await blobRun.handler({ id: 7, state: { current: "complete" } });
    assert.deepEqual(sent[0], {
        path: "/home/user/Downloads/133337474.mp4",
        page: "https://v2.vost.pw/tip/tv/3485-sword.html",
        file: "",
        size: 149000000,
    });

    const sameSiteRun = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/ep2.mp4",
        url: "https://d2.vost.pw/133337474.mp4",
        referrer: "",
        fileSize: 149000000,
    }, async (_, payload) => {
        sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, openTabs);
    await sameSiteRun.onCreated({ id: 7, incognito: false });
    await sameSiteRun.handler({ id: 7, state: { current: "complete" } });
    assert.equal(sent[1].page, "https://v2.vost.pw/tip/tv/3485-sword.html");
    assert.equal(sent[1].file, "https://d2.vost.pw/133337474.mp4");

    const unrelatedRun = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/random.bin",
        url: "https://unrelated-cdn.example/random.bin",
        referrer: "",
        fileSize: 42,
    }, async (_, payload) => {
        sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, openTabs);
    await unrelatedRun.onCreated({ id: 7, incognito: false });
    await unrelatedRun.handler({ id: 7, state: { current: "complete" } });
    assert.equal(sent[2].page, "");
    assert.equal(sent[2].file, "https://unrelated-cdn.example/random.bin");
});

test("ignores private downloads and reports an unavailable bridge", async () => {
    const item = {
        filename: "/download.bin",
        url: "https://files.test/file.bin",
        incognito: true,
        fileSize: -1,
    };
    let sent = 0;
    const { handler, badges } = start("chrome", item, async (_, payload) => {
        sent++;
        assert.equal(payload.page, "");
        assert.equal(payload.size, null);
        throw new Error("Native host unavailable");
    });
    const complete = { id: 7, state: { current: "complete" } };
    await handler(complete);
    assert.equal(sent, 0);
    item.incognito = false;
    await handler(complete);
    assert.deepEqual(badges, ["!"]);
});

test("browser manifests agree with the native messaging allowlist and locale catalogs", () => {
    const firefox = JSON.parse(readFileSync("browser-extension/firefox.json", "utf8"));
    const chromium = JSON.parse(readFileSync("browser-extension/chromium.json", "utf8"));
    const enMessages = JSON.parse(readFileSync("browser-extension/_locales/en/messages.json", "utf8"));
    const ruMessages = JSON.parse(readFileSync("browser-extension/_locales/ru/messages.json", "utf8"));
    const bridge = readFileSync("src/browser_bridge.rs", "utf8");
    const chromiumId = createHash("sha256").update(Buffer.from(chromium.key, "base64"))
        .digest("hex").slice(0, 32).replace(/./g, digit => String.fromCharCode(97 + parseInt(digit, 16)));
    assert.ok(bridge.includes('"' + chromiumId + '"'));
    assert.ok(bridge.includes('"' + firefox.browser_specific_settings.gecko.id + '"'));
    assert.deepEqual(firefox.permissions, ["downloads", "nativeMessaging", "storage", "tabs"]);
    assert.deepEqual(chromium.permissions, ["downloads", "nativeMessaging", "storage", "tabs"]);
    assert.equal(chromium.action.default_popup, "popup.html");
    assert.equal(firefox.default_locale, "en");
    assert.equal(chromium.default_locale, "en");
    assert.deepEqual(Object.keys(enMessages).sort(), Object.keys(ruMessages).sort());
});

const popup = readFileSync("browser-extension/popup.js", "utf8");

function element() {
    return {
        children: [],
        append(child) {
            child.replaceWith = replacement => {
                this.children[this.children.indexOf(child)] = replacement;
            };
            this.children.push(child);
        },
        addEventListener(name, listener) { this[name] = listener; },
        setAttribute() {},
    };
}

async function openPopup(url, sendNativeMessage, downloads = [], globalName = "browser", locale = "en-US") {
    const elements = { summary: element(), message: element(), files: element() };
    const api = {
        i18n: { getUILanguage: () => locale },
        tabs: { query: async () => [{ url }] },
        runtime: { sendNativeMessage },
        downloads: { search: async () => downloads },
    };
    const document = {
        documentElement: { lang: "" },
        title: "",
        getElementById: id => elements[id],
        createElement: element,
    };
    await runInNewContext(popup, { URL, TextEncoder, [globalName]: api, document });
    return { ...elements, document };
}

test("popup uses the exact page without fragment or tracking params in Firefox and Chromium (en and ru)", async () => {
    const tabUrl = "https://site.test/version?build=2&utm_source=news#stable";
    const page = "https://site.test/version?build=2";
    const cases = [
        { globalName: "browser", locale: "en-US", summary: "Already downloaded", show: "Show in Dolphin", missing: "File unavailable" },
        { globalName: "chrome", locale: "ru-RU", summary: "Уже скачано", show: "Показать в Dolphin", missing: "Файл недоступен" },
    ];
    for (const item of cases) {
        const requests = [];
        const ui = await openPopup(tabUrl, async (host, request) => {
            assert.equal(host, "net.skyarse.downloads_triage");
            requests.push({ ...request });
            if (request.action === "show_download") return { ok: true, available: false };
            return {
                ok: true,
                legacy_urls: [],
                files: [
                    { id: 1, name: "available.zip", available: true },
                    { id: 2, name: "missing.zip", available: false },
                ],
            };
        }, [], item.globalName, item.locale);
        assert.equal(ui.summary.textContent, item.summary);
        assert.equal(ui.files.children.length, 2);
        const [first, second] = ui.files.children;
        assert.equal(second.children[1].textContent, item.missing);
        assert.equal(first.children[1].textContent, item.show);
        await first.children[1].click();
        assert.equal(first.children[1].textContent, item.missing);
        assert.deepEqual(requests, [
            { action: "list_downloads", page },
            { action: "show_download", page, id: 1 },
        ]);
    }
});

test("popup uses browser history for legacy paths and separates host failures", async () => {
    const page = "https://site.test/legacy";
    const direct = "https://files.test/file.zip";
    const ui = await openPopup(page, async (_, request) => {
        if (!request.candidates) return { ok: true, files: [], legacy_urls: [direct] };
        assert.deepEqual(JSON.parse(JSON.stringify(request.candidates)), [
            { path: "/mnt/old/file.zip", url: direct },
        ]);
        return { ok: true, files: [{ id: 7, name: "file.zip", available: true }], legacy_urls: [] };
    }, [
        { filename: "/mnt/old/file.zip", url: direct },
        { filename: "/mnt/private/file.zip", url: direct, incognito: true },
        { filename: "/mnt/unrelated/file.zip", url: "https://other.test/file.zip" },
    ]);
    assert.equal(ui.summary.textContent, "Already downloaded");
    assert.equal(ui.files.children[0].children[0].textContent, "file.zip");

    const failed = await openPopup(page, async () => { throw new Error("host missing"); });
    assert.equal(failed.summary.textContent, "Could not reach Downloads Triage");
    assert.equal(failed.files.children.length, 0);
    assert.match(failed.message.textContent, /host missing/);

    const rejected = await openPopup(page, async () => ({
        ok: false,
        message: "Download origins disabled",
    }));
    assert.equal(rejected.summary.textContent, "Could not load downloads");
    assert.equal(rejected.message.textContent, "Download origins disabled");
});
