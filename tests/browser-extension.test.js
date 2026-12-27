const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { readFileSync } = require("node:fs");
const { test } = require("node:test");
const { runInNewContext } = require("node:vm");

const background = readFileSync("browser-extension/background.js", "utf8");

function browserI18n(locale) {
    const language = locale.startsWith("ru") ? "ru" : "en";
    const messages = JSON.parse(readFileSync(`browser-extension/_locales/${language}/messages.json`, "utf8"));
    return {
        getUILanguage: () => locale,
        getMessage: key => messages[key]?.message || "",
    };
}

function start(browser, item, sendNativeMessage, tabsInput = [], locale = "en-US", sessionStore = null) {
    let onChanged;
    let onCreated;
    let onMessage;
    const badges = [];
    const getTabs = typeof tabsInput === "function"
        ? tabsInput
        : () => (Array.isArray(tabsInput) ? tabsInput : (tabsInput ? [tabsInput] : []));
    const api = {
        i18n: browserI18n(locale),
        downloads: {
            onCreated: { addListener: callback => { onCreated = callback; } },
            onChanged: { addListener: callback => { onChanged = callback; } },
            search: async ({ id }) => id === 7 ? [item] : [],
        },
        tabs: {
            query: async () => getTabs(),
        },
        runtime: {
            sendNativeMessage,
            onMessage: { addListener: callback => { onMessage = callback; } },
        },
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
    const context = { [browser]: api, URL };
    runInNewContext(background, context);
    return { handler: onChanged, onCreated, onMessage, badges, extractVideoId: context.extractDownloadVideoId };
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

    const iframeTabs = [
        { url: "http://192.168.1.113:7681/", title: "Utaru", active: true, lastAccessed: 600 },
        {
            url: "https://v14.vost.pw/tip/tv/4056-tensei-shitara-ken-deshita-ii.html",
            title: "О моём перерождении в меч (второй сезон) [1-11 из 12]",
            active: false,
            lastAccessed: 500,
        },
    ];
    const iframeRun = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/_133337474.mp4",
        url: "https://d2.vost.pw/133337474.mp4",
        referrer: "https://v14.vost.pw/frame5.php?play=133337474",
        fileSize: 149000000,
    }, async (_, payload) => {
        sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, iframeTabs);
    iframeRun.onMessage({
        type: "page_meta",
        url: "https://v14.vost.pw/tip/tv/4056-tensei-shitara-ken-deshita-ii.html",
        title: "О моём перерождении в меч (второй сезон)",
        episode: "7 серия",
        episodesById: {
            "133337474": "6 серия",
            "133337475": "7 серия",
        },
    }, { tab: { incognito: false } });
    await iframeRun.onCreated({ id: 7, incognito: false });
    await iframeRun.handler({ id: 7, state: { current: "complete" } });
    assert.equal(
        sent[3].page,
        "https://v14.vost.pw/tip/tv/4056-tensei-shitara-ken-deshita-ii.html"
    );
    assert.equal(
        sent[3].title,
        "О моём перерождении в меч — 2 сезон 06 серия"
    );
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
    for (const manifest of [firefox, chromium]) {
        assert.equal(manifest.name, "__MSG_extName__");
        assert.equal(manifest.action.default_title, manifest.name);
    }
    for (const lang of ["en", "ru"]) {
        const desktop = JSON.parse(readFileSync(`locales/${lang}.json`, "utf8"));
        assert.equal(desktop["app.name"], "SortBox");
        assert.ok(desktop["settings.origins_rename_hint"].includes(" — 2 сезон 06 серия.mp4"));
        assert.equal(browserI18n(lang).getMessage("extName"), desktop["app.name"]);
    }
    assert.equal(firefox.version, chromium.version);
    assert.equal(
        firefox.browser_specific_settings.gecko.update_url,
        "https://github.com/skyarse/Disassembly-downloads/releases/latest/download/updates.json"
    );
    assert.deepEqual(firefox.permissions, ["downloads", "nativeMessaging", "storage", "tabs"]);
    assert.deepEqual(chromium.permissions, ["downloads", "nativeMessaging", "storage", "tabs"]);
    assert.deepEqual(firefox.host_permissions, ["https://*.animevost.org/*", "https://*.vost.pw/*"]);
    assert.deepEqual(chromium.host_permissions, ["https://*.animevost.org/*", "https://*.vost.pw/*"]);
    assert.equal(firefox.icons["128"], "icons/icon.svg");
    assert.equal(chromium.icons["128"], "icons/icon-128.png");
    assert.ok(bridge.includes("animevost.js"));
    assert.ok(bridge.includes("icons/icon.svg"));
    assert.ok(bridge.includes("icons/icon-128.png"));
    assert.equal(chromium.action.default_popup, "popup.html");
    assert.equal(firefox.default_locale, "en");
    assert.equal(chromium.default_locale, "en");
    assert.deepEqual(Object.keys(enMessages).sort(), Object.keys(ruMessages).sort());
});

const popup = readFileSync("browser-extension/popup.js", "utf8");

function element() {
    return {
        children: [],
        hidden: false,
        textContent: "",
        value: "",
        append(child) {
            child.replaceWith = replacement => {
                this.children[this.children.indexOf(child)] = replacement;
            };
            this.children.push(child);
        },
        replaceChildren() {
            this.children.length = 0;
        },
        addEventListener(name, listener) { this[name] = listener; },
        setAttribute() {},
    };
}

function startPopup(url, sendNativeMessage, downloads = [], globalName = "browser", locale = "en-US", sessionStore = null, timers = { setTimeout, clearTimeout }) {
    const elements = {
        summary: element(),
        "open-app": element(),
        filter: element(),
        "status-bar": element(),
        message: element(),
        retry: element(),
        "permission-bar": element(),
        "grant-site": element(),
        "page-section": element(),
        "page-heading": element(),
        files: element(),
        "recent-section": element(),
        "recent-heading": element(),
        recent: element(),
        footer: element(),
        "restore-hidden": element(),
    };
    const openedTabs = [];
    const api = {
        i18n: browserI18n(locale),
        tabs: {
            query: async () => [{ url }],
            create: async opts => { openedTabs.push(opts.url); },
        },
        runtime: { sendNativeMessage },
        downloads: { search: async ({ limit = 1000 }) => limit ? downloads.slice(0, limit) : downloads },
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
    const document = {
        documentElement: { lang: "" },
        title: "",
        getElementById: id => elements[id],
        createElement: element,
    };
    const ready = runInNewContext(popup, { URL, TextEncoder, [globalName]: api, document, ...timers });
    return {
        ready,
        ...elements,
        openAppButton: elements["open-app"],
        statusBar: elements["status-bar"],
        retryButton: elements.retry,
        permissionBar: elements["permission-bar"],
        grantSiteButton: elements["grant-site"],
        pageSection: elements["page-section"],
        pageHeading: elements["page-heading"],
        recentSection: elements["recent-section"],
        recentHeading: elements["recent-heading"],
        restoreButton: elements["restore-hidden"],
        openedTabs,
        document,
    };
}

async function openPopup(...args) {
    const ui = startPopup(...args);
    await ui.ready;
    return ui;
}

test("popup recovers from a stalled host on a local XPI tab and ignores late replies", async () => {
    const timers = new Map();
    const clock = {
        setTimeout(callback, delay) {
            timers.set(callback, delay);
            return callback;
        },
        clearTimeout(callback) { timers.delete(callback); },
    };
    let finish;
    let calls = 0;
    const ui = startPopup("file:///tmp/SortBox.xpi", async (_, request) => {
        if (request.action === "open_app") return { ok: false, message: "Launch failed" };
        assert.equal(request.page, "");
        if (++calls === 1) return new Promise(resolve => { finish = resolve; });
        return { ok: true, recent: [{ id: 2, name: "new.zip" }] };
    }, [], "browser", "ru", null, clock);
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual([...timers.values()], [5000]);
    [...timers.keys()][0]();
    assert.match(ui.message.textContent, /долго отвечает/);
    assert.equal(ui.retryButton.hidden, false);
    assert.equal(ui.retryButton.disabled, false);
    assert.equal(ui.openAppButton.hidden, false);
    await ui.openAppButton.click();
    assert.equal(ui.message.textContent, "Launch failed");
    assert.equal(ui.retryButton.hidden, false);
    await ui.retryButton.click();
    assert.equal(ui.message.hidden, true);
    finish({ ok: true, recent: [{ id: 1, name: "stale.zip" }] });
    await ui.ready;
    assert.equal(ui.recent.children[0].children[0].children[0].textContent, "new.zip");
    assert.equal(timers.size, 0);
});

test("popup shows verified rows before slow checks finish and keeps them on failure", async () => {
    const first = { id: 1, name: "first.mp4" };
    for (const ok of [true, false]) {
        let finish;
        const ui = startPopup("https://site.test/docs", async (_, request) => {
            if (request.preview) return { ok: true, pending: true, recent: [first] };
            return new Promise(resolve => { finish = resolve; });
        });
        await new Promise(resolve => setImmediate(resolve));
        assert.equal(ui.recent.children.length, 1);
        assert.match(ui.message.textContent, /Checking files/);
        finish({ ok, message: "Disk unavailable", recent: [first, { id: 2, name: "second.mp4" }] });
        await ui.ready;
        assert.equal(ui.recent.children.length, ok ? 2 : 1);
        assert.equal(ui.retryButton.hidden, ok);
        assert.equal(ui.message.hidden, ok);
    }
});

test("popup falls back to the original list request for desktop 0.3.8", async () => {
    const requests = [];
    const ui = await openPopup("about:newtab", async (_, request) => {
        requests.push({ ...request });
        if (request.preview) return {
            ok: false, message: "data did not match any variant of untagged enum Request",
        };
        return { ok: true, recent: [{ id: 1, name: "known.zip" }] };
    });
    assert.equal(ui.recent.children.length, 1);
    assert.deepEqual(requests, [
        { action: "list_downloads", page: "", preview: true },
        { action: "list_downloads", page: "" },
    ]);
});

test("popup shows live page and recent moved downloads in Firefox and Chromium (en and ru)", async () => {
    const tabUrl = "https://site.test/version?build=2&utm_source=news#stable";
    const page = "https://site.test/version?build=2";
    const cases = [
        {
            globalName: "browser",
            locale: "en-US",
            title: "SortBox",
            pageHeading: "From this page",
            recentHeading: "Recent downloads",
            show: "In Dolphin",
        },
        {
            globalName: "chrome",
            locale: "ru-RU",
            title: "SortBox",
            pageHeading: "С этой страницы",
            recentHeading: "Недавние загрузки",
            show: "В Dolphin",
        },
    ];
    for (const item of cases) {
        const requests = [];
        let hidden = false;
        const ui = await openPopup(tabUrl, async (host, request) => {
            assert.equal(host, "net.skyarse.downloads_triage");
            requests.push({ ...request });
            if (request.action === "show_download") return { ok: true, available: false };
            if (request.action === "forget_download" || request.action === "restore_hidden") {
                hidden = request.action === "forget_download";
                return { ok: true };
            }
            return {
                ok: true,
                legacy_urls: [],
                hidden_count: hidden ? 2 : 0,
                files: [
                    { id: 1, name: "available.zip", folder: "Archives", page, available: true },
                    { id: 2, name: "deleted.zip", folder: "Archives", page, available: false },
                ],
                recent: hidden ? [] : [
                    { id: 1, name: "available.zip", folder: "Archives", page, available: true },
                    {
                        id: 3,
                        name: "episode.mp4",
                        folder: "Видео",
                        page: "https://v14.vost.pw/tip/tv/4056.html",
                        available: true,
                    },
                ],
            };
        }, [], item.globalName, item.locale);
        assert.equal(ui.summary.textContent, item.title);
        assert.equal(ui.pageHeading.textContent, item.pageHeading);
        assert.equal(ui.recentHeading.textContent, item.recentHeading);
        assert.equal(ui.files.children.length, 1);
        assert.equal(ui.recent.children.length, 1);
        const pageRow = ui.files.children[0];
        const recentRow = ui.recent.children[0];
        assert.equal(pageRow.children[0].children[0].textContent, "available.zip");
        assert.equal(pageRow.children[0].children[1].textContent, "Archives");
        assert.equal(pageRow.children[1].children[0].textContent, item.show);
        assert.equal(recentRow.children[0].children[1].textContent, "Видео");
        assert.equal(recentRow.children[1].children.length, 3);
        recentRow.children[1].children[1].click();
        assert.deepEqual(ui.openedTabs, ["https://v14.vost.pw/tip/tv/4056.html"]);
        await recentRow.children[1].children[2].click();
        assert.equal(ui.recent.children.length, 0);
        assert.equal(ui.footer.hidden, false);
        assert.match(ui.restoreButton.textContent, /\(2\)$/);
        await ui.restoreButton.click();
        assert.equal(ui.recent.children.length, 1);
        assert.equal(ui.footer.hidden, true);
        await pageRow.children[1].children[0].click();
        assert.equal(ui.files.children.length, 0);
        assert.equal(ui.pageSection.hidden, true);
        assert.deepEqual(requests, [
            { action: "list_downloads", page, preview: true },
            { action: "forget_download", id: 3 },
            { action: "list_downloads", page, preview: true },
            { action: "restore_hidden" },
            { action: "list_downloads", page, preview: true },
            { action: "show_download", page, id: 1 },
        ]);
    }
});

test("popup lists recent moved downloads even from about:newtab", async () => {
    const requests = [];
    const ui = await openPopup("about:newtab", async (_, request) => {
        requests.push({ ...request });
        if (request.action === "show_download") return { ok: true, available: true };
        return {
            ok: true,
            legacy_urls: [],
            files: [],
            recent: [
                {
                    id: 9,
                    name: "133337474.mp4",
                    folder: "Видео",
                    page: "https://v14.vost.pw/tip/tv/4056.html",
                    available: true,
                },
            ],
        };
    }, [], "browser", "ru-RU");
    assert.equal(ui.pageSection.hidden, true);
    assert.equal(ui.recentSection.hidden, false);
    assert.equal(ui.recent.children.length, 1);
    await ui.recent.children[0].children[1].children[0].click();
    assert.deepEqual(requests, [
        { action: "list_downloads", page: "", preview: true },
        { action: "show_download", page: "", id: 9 },
    ]);
});

test("popup uses browser history for legacy paths and separates host failures", async () => {
    const page = "https://site.test/legacy";
    const direct = "https://files.test/file.zip";
    const ui = await openPopup(page, async (_, request) => {
        if (request.legacy_before === 2) return { ok: true, legacy_urls: [direct] };
        if (!request.candidates) return {
            ok: true, files: [], recent: [], legacy_urls: ["https://files.test/missing.zip"], legacy_before: 2,
        };
        assert.deepEqual(JSON.parse(JSON.stringify(request.candidates)), [
            { path: "/mnt/old/file.zip", url: direct },
        ]);
        return {
            ok: true,
            files: [{ id: 7, name: "file.zip", folder: "old", page, available: true }],
            recent: [],
            legacy_urls: [],
        };
    }, [
        ...Array.from({ length: 1000 }, (_, i) => ({
            filename: `/mnt/unrelated/${i}.zip`, url: `https://other.test/${i}.zip`,
        })),
        { filename: "/mnt/old/file.zip", url: direct },
        { filename: "/mnt/private/file.zip", url: direct, incognito: true },
        { filename: "/mnt/unrelated/file.zip", url: "https://other.test/file.zip" },
    ]);
    assert.equal(ui.summary.textContent, "SortBox");
    assert.equal(ui.files.children[0].children[0].children[0].textContent, "file.zip");

    const failed = await openPopup(page, async () => { throw new Error("host missing"); });
    assert.equal(failed.summary.textContent, "Could not reach SortBox");
    assert.equal(failed.files.children.length, 0);
    assert.match(failed.message.textContent, /host missing/);

    const rejected = await openPopup(page, async () => ({
        ok: false,
        message: "Download origins disabled",
    }));
    assert.equal(rejected.summary.textContent, "Could not load downloads");
    assert.equal(rejected.message.textContent, "Download origins disabled");
});

test("animevost content script parses Cyrillic episodes, unicode escapes, seasons, and iframe HD links", () => {
    const animevost = readFileSync("browser-extension/animevost.js", "utf8");
    const sent = [];
    const makeEl = (text, attrs = {}, id = "") => ({
        textContent: text,
        id,
        children: [],
        getAttribute: name => attrs[name] ?? null,
    });
    const fakeDocument = {
        title: "Fallback title",
        body: null,
        addEventListener() {},
        querySelector(sel) {
            if (sel === ".shortstoryHead h1") {
                return makeEl("О моём перерождении в меч (второй сезон) / Tensei shitara Ken deshita II [1-11 из 12]");
            }
            if (sel === "h1") {
                return makeEl("Site Navbar Logo");
            }
            return null;
        },
        querySelectorAll(sel) {
            if (sel.includes(".epizode")) {
                return [
                    makeEl("1 серия", { onclick: "ajax2(1070765499, 1)" }, "ep_1070765499"),
                    makeEl("6 серия", {}, "p133337474"),
                    makeEl("1 спешл", { "data-id": "99887766" }),
                ];
            }
            if (sel === "script:not([src])") {
                return [
                    makeEl('var data = {"2 \\u0441\\u0435\\u0440\\u0438\\u044f":"1070765500", "7 серия": 133337475};'),
                ];
            }
            if (sel === "iframe[src]") {
                return [makeEl("", { src: "https://v14.vost.pw/frame5.php?play=133337474" })];
            }
            return [];
        },
    };
    const topObj = {};
    runInNewContext(animevost, {
        top: topObj,
        self: topObj,
        browser: { runtime: { sendMessage: msg => sent.push(msg) } },
        document: fakeDocument,
        location: { href: "https://v14.vost.pw/tip/tv/4056-tensei.html" },
        setTimeout: () => {},
    });
    assert.equal(sent.length, 1);
    assert.equal(sent[0].title, "О моём перерождении в меч");
    assert.equal(sent[0].season, 2);
    assert.equal(sent[0].episode, "6 серия");
    assert.equal(sent[0].episodesById["1070765499"], "1 серия");
    assert.equal(sent[0].episodesById["1070765500"], "2 серия");
    assert.equal(sent[0].episodesById["133337474"], "6 серия");
    assert.equal(sent[0].episodesById["133337475"], "7 серия");
    assert.equal(sent[0].episodesById["99887766"], "1 спешл");

    const enSeasonSent = [];
    runInNewContext(animevost, {
        top: topObj,
        self: topObj,
        browser: { runtime: { sendMessage: msg => enSeasonSent.push(msg) } },
        document: {
            ...fakeDocument,
            querySelector: sel => sel === ".shortstoryHead h1"
                ? makeEl("Клинок, рассекающий демонов / Kimetsu no Yaiba Season 3 [1-11 из 11]")
                : null,
        },
        location: { href: "https://v14.vost.pw/tip/tv/999-kny.html" },
        setTimeout: () => {},
    });
    assert.equal(enSeasonSent[0].title, "Клинок, рассекающий демонов");
    assert.equal(enSeasonSent[0].season, 3);

    const cyrillicSlashSent = [];
    runInNewContext(animevost, {
        top: topObj,
        self: topObj,
        browser: { runtime: { sendMessage: msg => cyrillicSlashSent.push(msg) } },
        document: {
            ...fakeDocument,
            querySelector: sel => sel === ".shortstoryHead h1"
                ? makeEl("Фейт / Ночь схватки [1-24 из 24]")
                : null,
        },
        location: { href: "https://v14.vost.pw/tip/tv/1-fate.html" },
        setTimeout: () => {},
    });
    assert.equal(cyrillicSlashSent[0].title, "Фейт / Ночь схватки");
    assert.equal(cyrillicSlashSent[0].season, 0);

    // Strip Latin title even when season sits after slash, without spaces around slash, or without slash
    for (const rawHeading of [
        "Вечная воля / Yi Nian Yong Heng: Wanjie Ji (четвёртый сезон) [1-52 из 52]",
        "Вечная воля/Yi Nian Yong Heng: Wanjie Ji (4 сезон) [1-52 из 52]",
        "Вечная воля Yi Nian Yong Heng: Wanjie Ji (4-й сезон) [1-52 из 52]",
    ]) {
        const stripped = [];
        runInNewContext(animevost, {
            top: topObj,
            self: topObj,
            browser: { runtime: { sendMessage: msg => stripped.push(msg) } },
            document: {
                ...fakeDocument,
                querySelector: sel => sel === ".shortstoryHead h1" ? makeEl(rawHeading) : null,
            },
            location: { href: "https://v14.vost.pw/tip/tv/999-will.html" },
            setTimeout: () => {},
        });
        assert.equal(stripped[0].title, "Вечная воля", `failed on: ${rawHeading}`);
        assert.equal(stripped[0].season, 4, `season failed on: ${rawHeading}`);
    }

    // Keep colon subtitles and multi-slash Russian halves while stripping trailing Latin halves
    for (const [rawHeading, expectedTitle] of [
        ["Фейт / Ночь схватки / Fate / stay night [1-24 из 24]", "Фейт / Ночь схватки"],
        ["Невероятные приключения ДжоДжо: Stone Ocean [1-12 из 12]", "Невероятные приключения ДжоДжо: Stone Ocean"],
    ]) {
        const checked = [];
        runInNewContext(animevost, {
            top: topObj,
            self: topObj,
            browser: { runtime: { sendMessage: msg => checked.push(msg) } },
            document: {
                ...fakeDocument,
                querySelector: sel => sel === ".shortstoryHead h1" ? makeEl(rawHeading) : null,
            },
            location: { href: "https://v14.vost.pw/tip/tv/2-sub.html" },
            setTimeout: () => {},
        });
        assert.equal(checked[0].title, expectedTitle);
    }

    // Iframe (frame5.php) sends playId + 720p download link numeric IDs, plus WebTorrent blob/download attributes
    const frameSent = [];
    let frameClick = null;
    runInNewContext(animevost, {
        top: {},
        self: {},
        browser: { runtime: { sendMessage: msg => frameSent.push(msg) } },
        document: {
            body: null,
            addEventListener(type, fn) {
                if (type === "click") frameClick = fn;
            },
            querySelectorAll: sel => sel.includes("a[href]")
                ? [
                    makeEl("С сервера", { href: "https://hd.miskuzi.link/720/999888777.mp4?d=1" }),
                    makeEl("Сохранить", {
                        href: "blob:https://v14.vost.pw/12345678-90ab-cdef-1234-567890abcdef",
                        download: "_720_888777666.mp4",
                    }),
                ]
                : (sel === "script:not([src])" ? [makeEl("var ID = 133337474;")] : []),
        },
        location: { href: "https://v14.vost.pw/frame5.php?play=133337474" },
        setTimeout: () => {},
    });
    assert.equal(frameSent.length, 1);
    assert.equal(frameSent[0].type, "frame_media");
    assert.equal(frameSent[0].playId, "133337474");
    assert.deepEqual(
        JSON.parse(JSON.stringify(frameSent[0].downloadIds)),
        ["999888777", "888777666", "133337474"],
    );
    // Clicking a WebTorrent blob link extracts the download filename ID, never UUID digits
    frameClick({
        target: {
            closest: () => makeEl("Сохранить", {
                href: "blob:https://v14.vost.pw/98765432-10ab-cdef-1234-567890abcdef",
                download: "777666555.mp4",
            }),
        },
    });
    assert.equal(frameSent.length, 2);
    assert.equal(frameSent[1].downloadIds[0], "777666555");
    assert.ok(!frameSent[1].downloadIds.includes("98765432"));
    frameClick({
        target: {
            closest: () => makeEl("Обложка", { href: "https://cdn.example/123451234.mp4.jpg?d=1" }),
        },
    });
    assert.ok(!frameSent.at(-1).downloadIds.includes("123451234"));
});

function frameMedia(attributes, script = "") {
    const animevost = readFileSync("browser-extension/animevost.js", "utf8");
    const messages = [];
    const link = { getAttribute: name => attributes[name] || "" };
    runInNewContext(animevost, {
        top: {}, self: {},
        browser: { runtime: { sendMessage: message => messages.push(message) } },
        document: {
            addEventListener() {},
            querySelectorAll(selector) {
                if (selector.includes("a[href]")) return [link];
                if (selector === "script:not([src])") return [{ textContent: script }];
                return [];
            },
        },
        location: { href: "https://v14.vost.pw/frame5.php?play=100000" },
        setTimeout() {},
    });
    return messages[0];
}

test("frame and background agree on repeated quality prefixes and copy suffixes", () => {
    const { extractVideoId } = start("browser");
    for (const [filename, id] of [
        ...["mp4", "mkv", "webm", "avi", "MOV", "m4v", "ts", "mpg", "flv", "wmv", "m3u8"]
            .map(ext => [`_hd_720_822595566.${ext}`, "822595566"]),
        ["_720_822595566 (2).mp4", "822595566"],
        ["--FHD__1080p-822595566.mp4", "822595566"],
        ["_720_movie.mp4", ""],
        ["2026_123456.mp4", ""],
        ["_hd_720_822595566.jpg", ""],
        ["822595566.mp4.jpg", ""],
    ]) {
        assert.equal(extractVideoId({ filename }), id, filename);
        assert.deepEqual([...frameMedia({ download: filename }).downloadIds], id ? [id] : [], filename);
    }
    for (const [url, id] of [
        ["https://cdn.example/_hd_720_822595566.mp4?d=1", "822595566"],
        ["https://cdn.example/720/_hd_720_822595566.mov?d=1#fragment", "822595566"],
        ["https://cdn.example/822595566.mp4.jpg?d=1", ""],
        ["https://cdn.example/822595566.mp4x", ""],
        ["https://cdn.example/poster.jpg?target=/822595566.mp4", ""],
    ]) {
        assert.equal(extractVideoId({ url }), id, url);
        const expected = id ? [id] : [];
        assert.deepEqual([...frameMedia({ href: url }).downloadIds], expected, url);
        assert.deepEqual([...frameMedia({}, `const files = ["video HD","${url}"];`).downloadIds], expected, url);
    }
    assert.deepEqual([...frameMedia({ href: "https://cdn.example/822595566.mp4", download: "822595566.jpg" }).downloadIds], []);
    assert.equal(extractVideoId({
        filename: "/downloads/822595566.jpg",
        referrer: "https://v14.vost.pw/frame5.php?play=822595566",
        url: "https://cdn.example/822595566.mp4",
    }), "");
});

test("a MOV download keeps the episode reported by its frame when the player advances", async () => {
    const page = "https://v14.vost.pw/tip/tv/4056.html";
    const download = "_hd_720_822595566.mov";
    const sent = [];
    const run = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/" + download,
        url: "blob:https://v14.vost.pw/00000000-1111-2222-3333-444444444444",
    }, async (_, payload) => {
        sent.push(payload);
        return { ok: true };
    }, [{ url: page, title: "Сериал", active: true, lastAccessed: 100 }]);
    const send = message => new Promise(resolve =>
        run.onMessage(message, { tab: { url: page, incognito: false } }, resolve));
    await send({
        type: "page_meta", url: page, title: "Сериал", season: 2,
        episodesById: { "100000": "6 серия", "200000": "7 серия" },
    });
    await send(frameMedia({ download }));
    await run.onCreated({ id: 7, incognito: false });
    await send({ type: "frame_media", playId: "200000", downloadIds: ["822595567"] });
    await run.handler({ id: 7, state: { current: "complete" } });
    assert.equal(sent[0].title, "Сериал — 2 сезон 06 серия");
});

test("background maps frame5 HD download IDs to Russian season/episode format and supports Chrome MV3 sendResponse", async () => {
    const sent = [];
    const pageUrl = "https://v14.vost.pw/tip/tv/4056-tensei.html";
    const run = start("chrome", {
        id: 7,
        filename: "/home/user/Downloads/_999888777.mp4",
        url: "https://cdn-unrelated.example/_999888777.mp4",
        referrer: "",
        fileSize: 200000000,
    }, async (_, payload) => {
        sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, [
        { url: pageUrl, title: "О моём перерождении в меч", active: true, lastAccessed: 500 },
    ]);

    const metaReply = await new Promise(resolve => {
        const keepOpen = run.onMessage({
            type: "page_meta",
            url: pageUrl,
            title: "О моём перерождении в меч",
            season: 2,
            episode: "7 серия",
            episodesById: { "133337474": "6 серия", "133337475": "7 серия" },
        }, { tab: { url: pageUrl, incognito: false } }, resolve);
        assert.equal(keepOpen, true);
    });
    assert.deepEqual(JSON.parse(JSON.stringify(metaReply)), { ok: true });

    const frameReply = await new Promise(resolve => {
        const keepOpen = run.onMessage({
            type: "frame_media",
            playId: "133337474",
            downloadIds: ["999888777"],
        }, { tab: { url: pageUrl, incognito: false } }, resolve);
        assert.equal(keepOpen, true);
    });
    assert.deepEqual(JSON.parse(JSON.stringify(frameReply)), { ok: true });

    await run.onCreated({ id: 7, incognito: false });
    await run.handler({ id: 7, state: { current: "complete" } });
    assert.equal(sent[0].page, pageUrl);
    assert.equal(sent[0].title, "О моём перерождении в меч — 2 сезон 06 серия");

    // Season 1 defaults cleanly to "1 сезон 03 серия", and Latin tail is stripped even if passed in raw title
    const s1Sent = [];
    const s1Url = "https://animevost.org/tip/tv/100-show.html";
    const s1Run = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/555444333.mp4",
        url: "https://d2.vost.pw/555444333.mp4",
        referrer: "https://animevost.org/frame5.php?play=555444333",
        fileSize: 100000,
    }, async (_, payload) => {
        s1Sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, [{ url: s1Url, title: "Новое аниме / New Anime", active: true, lastAccessed: 100 }]);
    await new Promise(resolve => s1Run.onMessage({
        type: "page_meta",
        url: s1Url,
        title: "Новое аниме / New Anime",
        season: 0,
        episode: "3 серия",
        episodesById: { "555444333": "3 серия" },
    }, { tab: { url: s1Url, incognito: false } }, resolve));
    await s1Run.onCreated({ id: 7, incognito: false });
    await s1Run.handler({ id: 7, state: { current: "complete" } });
    assert.equal(s1Sent[0].title, "Новое аниме — 1 сезон 03 серия");

    // Season 4, episode 1 strips Latin tail cleanly: "Вечная воля — 4 сезон 01 серия"
    const s4Sent = [];
    const s4Url = "https://v14.vost.pw/tip/tv/999-will.html";
    const s4Run = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/777666555.mp4",
        url: "https://d2.vost.pw/777666555.mp4",
        referrer: "https://v14.vost.pw/frame5.php?play=777666555",
        fileSize: 100000,
    }, async (_, payload) => {
        s4Sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, [{
        url: s4Url,
        title: "Вечная воля / Yi Nian Yong Heng: Wanjie Ji (4 сезон) [1-52 из 52]",
        active: true,
        lastAccessed: 100,
    }]);
    await new Promise(resolve => s4Run.onMessage({
        type: "page_meta",
        url: s4Url,
        title: "Вечная воля Yi Nian Yong Heng: Wanjie Ji",
        season: 4,
        episode: "1 серия",
        episodesById: { "777666555": "1 серия" },
    }, { tab: { url: s4Url, incognito: false } }, resolve));
    await s4Run.onCreated({ id: 7, incognito: false });
    await s4Run.handler({ id: 7, state: { current: "complete" } });
    assert.equal(s4Sent[0].title, "Вечная воля — 4 сезон 01 серия");

    // Quality-prefixed filename (_720_...) and WebTorrent blob: download match the owning tab even after tab switch
    const p2pSent = [];
    const ownerTab = "https://v14.vost.pw/tip/tv/3934-knight.html";
    const otherTab = "https://v14.vost.pw/tip/tv/4048-witch.html";
    const p2pRun = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/_hd_720_822595566.mp4",
        url: "blob:https://v14.vost.pw/00000000-1111-2222-3333-444444444444",
        referrer: "",
        fileSize: 302448871,
    }, async (_, payload) => {
        p2pSent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, [
        { url: ownerTab, title: "Рыцарь", active: false, lastAccessed: 100 },
        { url: otherTab, title: "Ведьма", active: true, lastAccessed: 900 },
    ]);
    await new Promise(resolve => p2pRun.onMessage({
        type: "page_meta",
        url: ownerTab,
        title: "Рыцарь",
        season: 1,
        episode: "27 серия",
        episodesById: { "822595566": "26 серия", "822595567": "27 серия" },
    }, { tab: { url: ownerTab, incognito: false } }, resolve));
    await new Promise(resolve => p2pRun.onMessage({
        type: "page_meta",
        url: otherTab,
        title: "Ведьма",
        season: 1,
        episode: "12 серия",
        episodesById: { "1072173240": "12 серия" },
    }, { tab: { url: otherTab, incognito: false } }, resolve));
    await p2pRun.onCreated({ id: 7, incognito: false });
    await p2pRun.handler({ id: 7, state: { current: "complete" } });
    assert.equal(p2pSent[0].page, ownerTab);
    assert.equal(p2pSent[0].title, "Рыцарь — 1 сезон 26 серия");

    // Server fallback ("С сервера") with embedded referrer and _720_ filename also matches the owning tab
    const srvSent = [];
    const srvRun = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/_720_1301427092.mp4",
        url: "https://cdn.example/720/1301427092.mp4?d=1",
        referrer: "https://v14.vost.pw/frame5.php?play=1301427092",
        fileSize: 303006330,
    }, async (_, payload) => {
        srvSent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, [
        { url: ownerTab, title: "Рыцарь", active: false, lastAccessed: 100 },
        { url: otherTab, title: "Ведьма", active: true, lastAccessed: 900 },
    ]);
    await new Promise(resolve => srvRun.onMessage({
        type: "page_meta",
        url: ownerTab,
        title: "Рыцарь",
        season: 1,
        episode: "26 серия",
        episodesById: { "1301427092": "26 серия" },
    }, { tab: { url: ownerTab, incognito: false } }, resolve));
    await srvRun.onCreated({ id: 7, incognito: false });
    await srvRun.handler({ id: 7, state: { current: "complete" } });
    assert.equal(srvSent[0].page, ownerTab);
    assert.equal(srvSent[0].title, "Рыцарь — 1 сезон 26 серия");
});

test("background keeps closed-tab specific referrer, avoids episode on images, and handles fast completion race", async () => {
    const sent = [];
    const sessionStore = {};
    let resolveTabs;
    const tabsReady = new Promise(resolve => { resolveTabs = resolve; });
    const item = {
        id: 7,
        filename: "/home/user/Downloads/poster.jpg",
        url: "https://v14.vost.pw/uploads/poster.jpg",
        referrer: "https://github.com/org/repo-a/releases/tag/v1.0",
        fileSize: 500,
    };
    const run = start("browser", item, async (_, payload) => {
        sent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, () => tabsReady, "en-US", sessionStore);
    const createdPromise = run.onCreated({ id: 7, incognito: false });
    const changedPromise = run.handler({ id: 7, state: { current: "complete" } });
    resolveTabs([
        { url: "https://github.com/org/repo-b/issues/99", active: true, lastAccessed: 900 },
    ]);
    await Promise.all([createdPromise, changedPromise]);
    assert.equal(sent[0].page, "https://github.com/org/repo-a/releases/tag/v1.0");
    assert.equal(sessionStore["pending:7"], undefined);

    const imgSent = [];
    const imgRun = start("browser", {
        id: 7,
        filename: "/home/user/Downloads/123456.jpg",
        url: "https://v14.vost.pw/uploads/123456.jpg",
        referrer: "https://v14.vost.pw/tip/tv/4056.html",
        fileSize: 1200,
    }, async (_, payload) => {
        imgSent.push(JSON.parse(JSON.stringify(payload)));
        return { ok: true };
    }, [
        { url: "https://v14.vost.pw/tip/tv/4056.html", title: "Аниме [1-12 из 12] | AnimeVost", active: true, lastAccessed: 500 },
    ]);
    await imgRun.onMessage({
        type: "page_meta",
        url: "https://v14.vost.pw/tip/tv/4056.html",
        title: "Аниме",
        episode: "7 серия",
        episodesById: { "123456": "7 серия" },
    }, { tab: { incognito: false } });
    await imgRun.onCreated({ id: 7, incognito: false });
    await imgRun.handler({ id: 7, state: { current: "complete" } });
    assert.equal(imgSent[0].title, "Аниме");
});

test("popup keeps filter input accessible when hiding drops total below 5 during active search", async () => {
    const recent = [1, 2, 3, 4, 5].map(id => ({
        id,
        name: id === 5 ? "special-video.mp4" : `other-${id}.zip`,
        folder: "Downloads",
        page: "https://site.test/p",
        available: true,
    }));
    const ui = await openPopup("about:newtab", async (_, request) => {
        if (request.action === "forget_download") {
            recent.splice(recent.findIndex(file => file.id === request.id), 1);
            return { ok: true };
        }
        return { ok: true, legacy_urls: [], files: [], recent, hidden_count: 0 };
    });
    assert.equal(ui.filter.hidden, false);
    ui.filter.value = "special";
    ui.filter.input();
    assert.equal(ui.recent.children.length, 1);
    await ui.recent.children[0].children[1].children[2].click();
    assert.equal(ui.recent.children.length, 0);
    assert.equal(ui.filter.hidden, false);
    ui.filter.value = "";
    ui.filter.input();
    assert.equal(ui.recent.children.length, 4);
    assert.equal(ui.filter.hidden, true);
});

test("a stale list reply cannot bring back a second hidden download", async () => {
    let releaseFirst;
    const firstPending = new Promise(resolve => { releaseFirst = resolve; });
    const files = [1, 2, 3].map(id => ({ id, name: "file" + id, available: true }));
    const hidden = new Set();
    const ui = await openPopup("about:newtab", async (_, request) => {
        if (request.action === "forget_download") {
            hidden.add(request.id);
            return { ok: true };
        }
        const reply = { ok: true, recent: files.filter(file => !hidden.has(file.id)), hidden_count: hidden.size };
        if (hidden.size === 1) await firstPending;
        return reply;
    });
    const first = ui.recent.children[0].children[1].children[1].click();
    await new Promise(resolve => setImmediate(resolve));
    await ui.recent.children[1].children[1].children[1].click();
    releaseFirst();
    await first;
    assert.equal(ui.recent.children.length, 1);
    assert.equal(ui.recent.children[0].children[0].children[0].textContent, "file3");
    assert.match(ui.restoreButton.textContent, /\(2\)$/);
});

test("popup filters by source domain, offers retry on failure, and opens the desktop app", async () => {
    let failFirst = true;
    const actions = [];
    const ui = await openPopup("about:newtab", async (_, request) => {
        actions.push(request.action);
        if (failFirst) {
            failFirst = false;
            throw new Error("socket offline");
        }
        if (request.action === "open_app") return { ok: true };
        return {
            ok: true,
            legacy_urls: [],
            files: [],
            recent: [
                { id: 1, name: "a.mp4", folder: "Video", page: "https://v14.vost.pw/tip/tv/1.html", available: true },
                { id: 2, name: "b.zip", folder: "Docs", page: "https://github.com/org/repo", available: true },
                { id: 3, name: "c.zip", folder: "Docs", page: "https://example.org/c", available: true },
                { id: 4, name: "d.zip", folder: "Docs", page: "https://example.org/d", available: true },
                { id: 5, name: "e.zip", folder: "Docs", page: "https://example.org/e", available: true },
            ],
            hidden_count: 0,
        };
    });
    assert.equal(ui.retryButton.hidden, false);
    await ui.retryButton.click();
    assert.equal(ui.retryButton.hidden, true);
    assert.equal(ui.openAppButton.hidden, false);
    ui.filter.value = "vost.pw";
    ui.filter.input();
    assert.equal(ui.recent.children.length, 1);
    await ui.openAppButton.click();
    assert.deepEqual(actions, ["list_downloads", "list_downloads", "open_app"]);
});

test("popup displays a launch failure and clears it after a successful retry", async () => {
    let running = false;
    const ui = await openPopup("about:newtab", async (_, request) => {
        if (request.action === "open_app" && !running) return { ok: false, message: "Failed to launch" };
        return { ok: true };
    });
    await ui.openAppButton.click();
    assert.equal(ui.message.textContent, "Failed to launch");
    assert.equal(ui.openAppButton.disabled, false);
    running = true;
    await ui.openAppButton.click();
    assert.equal(ui.message.hidden, true);
});

test("popup renders cached downloads immediately while refreshing from native host", async () => {
    const page = "https://v14.vost.pw/tip/tv/4056.html";
    const sessionStore = {
        popup_cache_v1: {
            page,
            pageFiles: [{ id: 1, name: "cached-ep.mp4", folder: "Видео", page, available: true }],
            recentFiles: [{ id: 1, name: "cached-ep.mp4", folder: "Видео", page, available: true }],
            hiddenCount: 0,
        },
    };
    let resolveNative;
    const nativePending = new Promise(resolve => { resolveNative = resolve; });
    const elements = {
        summary: element(),
        "open-app": element(),
        filter: element(),
        "status-bar": element(),
        message: element(),
        retry: element(),
        "permission-bar": element(),
        "grant-site": element(),
        "page-section": element(),
        "page-heading": element(),
        files: element(),
        "recent-section": element(),
        "recent-heading": element(),
        recent: element(),
        footer: element(),
        "restore-hidden": element(),
    };
    const api = {
        i18n: browserI18n("ru-RU"),
        tabs: { query: async () => [{ url: page }] },
        runtime: { sendNativeMessage: () => nativePending },
        downloads: { search: async () => [] },
        storage: {
            session: {
                set: async values => { Object.assign(sessionStore, values); },
                get: async key => ({ [key]: sessionStore[key] }),
            },
        },
    };
    const document = {
        documentElement: { lang: "" },
        title: "",
        getElementById: id => elements[id],
        createElement: element,
    };
    const running = runInNewContext(popup, { URL, TextEncoder, browser: api, document, setTimeout, clearTimeout });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(elements.files.children.length, 1);
    assert.equal(elements.files.children[0].children[0].children[0].textContent, "cached-ep.mp4");

    resolveNative({
        ok: true,
        legacy_urls: [],
        files: [{ id: 2, name: "fresh-ep.mp4", folder: "Видео", page, available: true }],
        recent: [{ id: 2, name: "fresh-ep.mp4", folder: "Видео", page, available: true }],
        hidden_count: 0,
    });
    await running;
    assert.equal(elements.files.children.length, 1);
    assert.equal(elements.files.children[0].children[0].children[0].textContent, "fresh-ep.mp4");
    assert.equal(sessionStore.popup_cache_v1.pageFiles[0].name, "fresh-ep.mp4");
});
