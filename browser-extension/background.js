const api = globalThis.browser ?? globalThis.chrome;
const host = "net.skyarse.downloads_triage";
const memoryPending = new Map();
const memoryPageMeta = new Map();
const pendingPrefix = "pending:";
const metaPrefix = "meta:";
const maxStoredTabs = 100;
const trackingParams = new Set(["fbclid", "gclid", "yclid", "mc_cid", "mc_eid"]);
const multiPartSuffixes = new Set([
    "co.uk", "org.uk", "ac.uk", "gov.uk",
    "com.au", "net.au", "org.au",
    "co.jp", "ne.jp", "or.jp",
    "com.br", "com.cn", "com.tw", "com.ua", "com.tr", "com.mx",
    "org.ru", "net.ru", "pp.ru", "spb.ru", "msk.ru",
    "github.io", "gitlab.io", "pages.dev", "netlify.app", "vercel.app",
    "amazonaws.com", "cloudfront.net", "googleusercontent.com",
]);
const messages = {
    en: {
        title: "Downloads Triage",
        notSaved: "Download source was not saved.",
        enableIntegration: "Enable browser integration in Downloads Triage settings.",
    },
    ru: {
        title: "Загрузки на разбор",
        notSaved: "Источник загрузки не сохранён.",
        enableIntegration: "Включите интеграцию в настройках «Загрузок на разбор».",
    },
};

function t(key) {
    const raw = (api.i18n?.getUILanguage?.() || globalThis.navigator?.language || "en").toLowerCase();
    const lang = raw.startsWith("ru") ? "ru" : "en";
    return messages[lang][key] ?? messages.en[key];
}

function isTrackingParam(name) {
    const lower = name.toLowerCase();
    return lower.startsWith("utm_") || trackingParams.has(lower);
}

function webAddress(value, cleanPage = false) {
    if (typeof value !== "string" || value.length > 16384 || !/^https?:\/\//i.test(value)) {
        return "";
    }
    try {
        const url = new URL(value);
        if (url.username || url.password) return "";
        if (cleanPage) {
            url.hash = "";
            for (const key of [...url.searchParams.keys()]) {
                if (isTrackingParam(key)) url.searchParams.delete(key);
            }
        }
        return url.href;
    } catch {
        return "";
    }
}

function extractBlobOrigin(value) {
    if (typeof value !== "string" || value.length > 16384 || !/^blob:/i.test(value)) {
        return "";
    }
    try {
        const inner = new URL(value.slice(5));
        if (!["http:", "https:"].includes(inner.protocol) || inner.username || inner.password) {
            return "";
        }
        return inner.origin && inner.origin !== "null" ? inner.origin : "";
    } catch {
        return "";
    }
}

function isOriginOnly(address) {
    try {
        const url = new URL(address);
        return url.pathname === "/" && !url.search;
    } catch {
        return false;
    }
}

function siteKey(hostname) {
    const normalized = (hostname || "").toLowerCase().replace(/\.$/, "");
    if (!normalized || normalized === "localhost" || /^[0-9.]+$/.test(normalized) || normalized.includes(":")) {
        return "";
    }
    const parts = normalized.split(".").filter(Boolean);
    if (parts.length < 2) return "";
    const lastTwo = parts.slice(-2).join(".");
    if (multiPartSuffixes.has(lastTwo)) {
        return parts.length >= 3 ? parts.slice(-3).join(".") : "";
    }
    return lastTwo;
}

function sameSite(leftHost, rightHost) {
    const left = siteKey(leftHost);
    return Boolean(left && left === siteKey(rightHost));
}

function pickMatchingTab(tabs, predicate, excludeUrl) {
    let best = null;
    for (const tab of tabs) {
        if (!tab?.url || tab.url === excludeUrl) continue;
        let parsed;
        try {
            parsed = new URL(tab.url);
        } catch {
            continue;
        }
        if (!predicate(parsed)) continue;
        const specific = !isOriginOnly(parsed.href);
        if (
            !best
            || (specific && !best.specific)
            || (specific === best.specific && (
                tab.lastAccessed > best.lastAccessed
                || (tab.lastAccessed === best.lastAccessed && tab.active && !best.active)
            ))
        ) {
            best = { url: tab.url, specific, lastAccessed: tab.lastAccessed || 0, active: Boolean(tab.active) };
        }
    }
    return best ? best.url : "";
}

function resolvePage(item, file, tabs) {
    const referrer = webAddress(item.referrer, true);
    if (referrer) {
        if (!isOriginOnly(referrer) && tabs.some(tab => tab.url === referrer)) {
            return referrer;
        }
        try {
            const refUrl = new URL(referrer);
            const matched = pickMatchingTab(
                tabs,
                url => url.origin === refUrl.origin && !isOriginOnly(url.href),
                file,
            ) || pickMatchingTab(
                tabs,
                url => sameSite(url.hostname, refUrl.hostname) && !isOriginOnly(url.href),
                file,
            );
            if (matched) return matched;
        } catch {}
        return referrer;
    }
    const blobOrigin = extractBlobOrigin(item.url) || extractBlobOrigin(item.finalUrl);
    if (blobOrigin) {
        try {
            const blobUrl = new URL(blobOrigin);
            return (
                pickMatchingTab(tabs, url => url.origin === blobOrigin, file)
                || pickMatchingTab(tabs, url => sameSite(url.hostname, blobUrl.hostname), file)
                || (blobOrigin + "/")
            );
        } catch {
            return "";
        }
    }
    if (file) {
        try {
            const fileUrl = new URL(file);
            return (
                pickMatchingTab(tabs, url => url.origin === fileUrl.origin, file)
                || pickMatchingTab(tabs, url => sameSite(url.hostname, fileUrl.hostname), file)
                || ""
            );
        } catch {
            return "";
        }
    }
    return "";
}

async function snapshotTabs() {
    if (!api.tabs?.query) return [];
    try {
        const raw = await api.tabs.query({});
        if (!Array.isArray(raw)) return [];
        const byUrl = new Map();
        for (const tab of raw) {
            if (!tab || tab.incognito) continue;
            const url = webAddress(tab.url, true);
            if (!url) continue;
            const entry = {
                url,
                title: typeof tab.title === "string" ? tab.title.trim().slice(0, 256) : "",
                active: Boolean(tab.active),
                lastAccessed: Number.isFinite(tab.lastAccessed) ? tab.lastAccessed : 0,
            };
            const existing = byUrl.get(url);
            if (!existing || entry.lastAccessed > existing.lastAccessed || (entry.active && !existing.active)) {
                byUrl.set(url, entry);
            }
        }
        return [...byUrl.values()]
            .sort((a, b) => (b.lastAccessed - a.lastAccessed) || (Number(b.active) - Number(a.active)))
            .slice(0, maxStoredTabs);
    } catch {
        return [];
    }
}

function mergeTabs(primary, secondary) {
    const merged = new Map();
    for (const tab of [...secondary, ...primary]) {
        if (!tab?.url) continue;
        const existing = merged.get(tab.url);
        if (!existing || tab.lastAccessed >= existing.lastAccessed) {
            merged.set(tab.url, tab);
        }
    }
    return [...merged.values()];
}

async function storePending(id, tabs) {
    if (!tabs.length) return;
    const key = pendingPrefix + id;
    if (api.storage?.session?.set) {
        try {
            await api.storage.session.set({ [key]: tabs });
            return;
        } catch {}
    }
    if (memoryPending.size >= 200) {
        const oldest = memoryPending.keys().next().value;
        if (oldest !== undefined) memoryPending.delete(oldest);
    }
    memoryPending.set(id, tabs);
}

async function takePending(id) {
    const key = pendingPrefix + id;
    let saved = memoryPending.get(id) || [];
    memoryPending.delete(id);
    if (api.storage?.session?.get) {
        try {
            const data = await api.storage.session.get(key);
            if (Array.isArray(data?.[key]) && data[key].length) {
                saved = data[key];
            }
            if (api.storage.session.remove) {
                await api.storage.session.remove(key);
            }
        } catch {}
    }
    return saved;
}

async function dropPending(id) {
    memoryPending.delete(id);
    if (api.storage?.session?.remove) {
        try {
            await api.storage.session.remove(pendingPrefix + id);
        } catch {}
    }
}

function sanitizeEpisodesById(raw) {
    if (!raw || typeof raw !== "object") return {};
    const out = {};
    let count = 0;
    for (const [key, val] of Object.entries(raw)) {
        if (count >= 200) break;
        if (/^\d{5,}$/.test(key) && typeof val === "string") {
            const clean = val.trim().slice(0, 64);
            if (clean) {
                out[key] = clean;
                count++;
            }
        }
    }
    return out;
}

function extractDownloadVideoId(item) {
    if (typeof item?.referrer === "string") {
        const match = item.referrer.match(/[?&]play=(\d{5,})\b/);
        if (match) return match[1];
    }
    if (typeof item?.filename === "string") {
        const base = item.filename.split("/").pop() || "";
        const match = base.match(/^[_-]?(\d{5,})(?:\s*\(\d+\))?(?:\.[^.]+)?$/);
        if (match) return match[1];
    }
    for (const candidate of [item?.url, item?.finalUrl]) {
        if (typeof candidate === "string") {
            const match = candidate.match(/\/[_-]?(\d{5,})(?:\.[a-z0-9]+)?(?:[?#]|$)/i);
            if (match) return match[1];
        }
    }
    return "";
}

async function storePageMeta(pageUrl, title, episode, episodesById) {
    const cleanUrl = webAddress(pageUrl, true);
    if (!cleanUrl) return;
    const entry = {
        title: typeof title === "string" ? title.trim().slice(0, 200) : "",
        episode: typeof episode === "string" ? episode.trim().slice(0, 64) : "",
        episodesById: sanitizeEpisodesById(episodesById),
    };
    if (!entry.title && !entry.episode && !Object.keys(entry.episodesById).length) return;
    if (memoryPageMeta.size >= 200) {
        const oldest = memoryPageMeta.keys().next().value;
        if (oldest !== undefined) memoryPageMeta.delete(oldest);
    }
    memoryPageMeta.set(cleanUrl, entry);
    if (api.storage?.session?.set) {
        try {
            await api.storage.session.set({ [metaPrefix + cleanUrl]: entry });
        } catch {}
    }
}

async function readPageMeta(pageUrl) {
    if (!pageUrl) return null;
    const cached = memoryPageMeta.get(pageUrl);
    if (cached) return cached;
    if (api.storage?.session?.get) {
        try {
            const key = metaPrefix + pageUrl;
            const data = await api.storage.session.get(key);
            if (data?.[key]) return data[key];
        } catch {}
    }
    return null;
}

async function resolveTitle(page, item, tabs) {
    if (!page) return "";
    const meta = await readPageMeta(page);
    const videoId = extractDownloadVideoId(item);
    const matchedEpisode = (videoId && meta?.episodesById?.[videoId]) || meta?.episode || "";
    if (meta?.title && matchedEpisode) {
        return `${meta.title} — ${matchedEpisode}`;
    }
    if (meta?.title) return meta.title;
    const matchedTab = tabs.find(tab => tab.url === page && tab.title);
    if (matchedTab && matchedEpisode) {
        return `${matchedTab.title} — ${matchedEpisode}`;
    }
    return matchedTab ? matchedTab.title : "";
}

async function status(error = "") {
    await api.action.setBadgeText({ text: error ? "!" : "" });
    await api.action.setTitle({ title: error || t("title") });
}

if (api.runtime?.onMessage?.addListener) {
    api.runtime.onMessage.addListener((message, sender) => {
        if (message?.type !== "page_meta" || sender?.tab?.incognito) return;
        const pageUrl = message.url || sender?.tab?.url || "";
        storePageMeta(pageUrl, message.title, message.episode, message.episodesById);
    });
}

if (api.downloads.onCreated) {
    api.downloads.onCreated.addListener(async item => {
        if (!item || item.incognito || typeof item.id !== "number") return;
        const tabs = await snapshotTabs();
        await storePending(item.id, tabs);
    });
}

api.downloads.onChanged.addListener(async delta => {
    if (delta.state?.current === "interrupted") {
        await dropPending(delta.id);
        return;
    }
    if (delta.state?.current !== "complete") return;
    const savedTabs = await takePending(delta.id);
    try {
        const [item] = await api.downloads.search({ id: delta.id });
        if (!item || item.incognito || !item.filename?.startsWith("/")) return;

        const currentTabs = await snapshotTabs();
        const tabs = mergeTabs(savedTabs, currentTabs);
        const file = webAddress(item.url) || webAddress(item.finalUrl);
        const resolved = resolvePage(item, file, tabs);
        const page = resolved === file ? "" : resolved;
        if (page || file) {
            const title = await resolveTitle(page, item, tabs);
            const payload = {
                path: item.filename,
                page,
                file,
                size: Number.isSafeInteger(item.fileSize) && item.fileSize >= 0
                    ? item.fileSize
                    : null,
            };
            if (title) payload.title = title;
            const response = await api.runtime.sendNativeMessage(host, payload);
            if (!response?.ok) {
                await status(response?.message || t("notSaved"));
                return;
            }
            await status();
        }
    } catch {
        await status(t("enableIntegration"));
    }
});
