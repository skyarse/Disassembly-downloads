const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { readFileSync } = require("node:fs");
const { test } = require("node:test");
const { runInNewContext } = require("node:vm");

const background = readFileSync("browser-extension/background.js", "utf8");

function start(browser, item, sendNativeMessage, tabsInput = [], locale = "en-US", sessionStore = null) {
    let onChanged;
    let onCreated;
    let onMessage;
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
    runInNewContext(background, { [browser]: api, URL });
    return { handler: onChanged, onCreated, onMessage, badges };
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
        "О моём перерождении в меч (второй сезон) — 6 серия"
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

async function openPopup(url, sendNativeMessage, downloads = [], globalName = "browser", locale = "en-US") {
    const elements = {
        summary: element(),
        filter: element(),
        message: element(),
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
        i18n: { getUILanguage: () => locale },
        tabs: {
            query: async () => [{ url }],
            create: async opts => { openedTabs.push(opts.url); },
        },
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
    return {
        ...elements,
        pageSection: elements["page-section"],
        pageHeading: elements["page-heading"],
        recentSection: elements["recent-section"],
        recentHeading: elements["recent-heading"],
        restoreButton: elements["restore-hidden"],
        openedTabs,
        document,
    };
}

test("popup shows live page and recent moved downloads in Firefox and Chromium (en and ru)", async () => {
    const tabUrl = "https://site.test/version?build=2&utm_source=news#stable";
    const page = "https://site.test/version?build=2";
    const cases = [
        {
            globalName: "browser",
            locale: "en-US",
            title: "Downloads Triage",
            pageHeading: "From this page",
            recentHeading: "Recent downloads",
            show: "In Dolphin",
        },
        {
            globalName: "chrome",
            locale: "ru-RU",
            title: "Загрузки на разбор",
            pageHeading: "С этой страницы",
            recentHeading: "Недавние загрузки",
            show: "В Dolphin",
        },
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
                    { id: 1, name: "available.zip", folder: "Archives", page, available: true },
                    { id: 2, name: "deleted.zip", folder: "Archives", page, available: false },
                ],
                recent: [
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
        await ui.restoreButton.click();
        assert.equal(ui.recent.children.length, 1);
        await pageRow.children[1].children[0].click();
        assert.equal(ui.files.children.length, 0);
        assert.equal(ui.pageSection.hidden, true);
        assert.deepEqual(requests, [
            { action: "list_downloads", page },
            { action: "forget_download", id: 3 },
            { action: "restore_hidden" },
            { action: "list_downloads", page },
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
        { action: "list_downloads", page: "" },
        { action: "show_download", page: "", id: 9 },
    ]);
});

test("popup uses browser history for legacy paths and separates host failures", async () => {
    const page = "https://site.test/legacy";
    const direct = "https://files.test/file.zip";
    const ui = await openPopup(page, async (_, request) => {
        if (!request.candidates) return { ok: true, files: [], recent: [], legacy_urls: [direct] };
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
        { filename: "/mnt/old/file.zip", url: direct },
        { filename: "/mnt/private/file.zip", url: direct, incognito: true },
        { filename: "/mnt/unrelated/file.zip", url: "https://other.test/file.zip" },
    ]);
    assert.equal(ui.summary.textContent, "Downloads Triage");
    assert.equal(ui.files.children[0].children[0].children[0].textContent, "file.zip");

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

test("animevost content script parses Cyrillic episodes, DOM IDs, script data, and keeps Cyrillic slash titles", () => {
    const animevost = readFileSync("browser-extension/animevost.js", "utf8");
    const sent = [];
    const makeEl = (text, attrs = {}, id = "") => ({
        textContent: text,
        id,
        getAttribute: name => attrs[name] ?? null,
    });
    const fakeDocument = {
        title: "Fallback title",
        body: null,
        addEventListener() {},
        querySelector(sel) {
            if (sel === ".shortstoryHead h1, h1") {
                return makeEl("О моём перерождении в меч (второй сезон) / Tensei shitara Ken deshita II [1-11 из 12]");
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
                    makeEl('var data = {"2 серия":"1070765500", "7 серия": 133337475};'),
                ];
            }
            if (sel === "iframe[src]") {
                return [makeEl("", { src: "https://v14.vost.pw/frame5.php?play=133337474" })];
            }
            return [];
        },
    };
    runInNewContext(animevost, {
        browser: { runtime: { sendMessage: msg => sent.push(msg) } },
        document: fakeDocument,
        location: { href: "https://v14.vost.pw/tip/tv/4056-tensei.html" },
        setTimeout: () => {},
    });
    assert.equal(sent.length, 1);
    assert.equal(sent[0].title, "О моём перерождении в меч (второй сезон)");
    assert.equal(sent[0].episode, "6 серия");
    assert.equal(sent[0].episodesById["1070765499"], "1 серия");
    assert.equal(sent[0].episodesById["1070765500"], "2 серия");
    assert.equal(sent[0].episodesById["133337474"], "6 серия");
    assert.equal(sent[0].episodesById["133337475"], "7 серия");
    assert.equal(sent[0].episodesById["99887766"], "1 спешл");

    const cyrillicSlashSent = [];
    runInNewContext(animevost, {
        browser: { runtime: { sendMessage: msg => cyrillicSlashSent.push(msg) } },
        document: {
            ...fakeDocument,
            querySelector: sel => sel === ".shortstoryHead h1, h1"
                ? makeEl("Фейт / Ночь схватки [1-24 из 24]")
                : null,
        },
        location: { href: "https://v14.vost.pw/tip/tv/1-fate.html" },
        setTimeout: () => {},
    });
    assert.equal(cyrillicSlashSent[0].title, "Фейт / Ночь схватки");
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
        episodesById: { "133337474": "7 серия" },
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
        if (request.action === "forget_download") return { ok: true };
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
