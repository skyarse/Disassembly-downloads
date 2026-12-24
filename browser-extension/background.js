const api = globalThis.browser ?? globalThis.chrome;
const host = "net.skyarse.downloads_triage";
const memoryPending = new Map();
const memoryPageMeta = new Map();
const pendingWrites = new Map();
const finishedIds = new Set();
const pendingPrefix = "pending:";
const metaPrefix = "meta:";
const lastErrorKey = "last_error";
const maxStoredTabs = 100;
const maxSessionEntries = 100;
const trackingParams = new Set(["fbclid", "gclid", "yclid", "mc_cid", "mc_eid"]);
const videoExtensions = new Set(["mp4", "mkv", "webm", "avi", "mov", "m4v", "ts", "flv", "wmv"]);
const multiPartSuffixes = new Set([
    "co.uk", "org.uk", "ac.uk", "gov.uk",
    "com.au", "net.au", "org.au",
    "co.jp", "ne.jp", "or.jp",
    "com.br", "com.cn", "com.tw", "com.ua", "com.tr", "com.mx",
    "org.ru", "net.ru", "pp.ru", "spb.ru", "msk.ru",
    "github.io", "gitlab.io", "pages.dev", "netlify.app", "vercel.app",
    "amazonaws.com", "cloudfront.net", "googleusercontent.com",
]);
const RU_ORDINALS = {
    "первый": 1, "1-й": 1, "1й": 1,
    "второй": 2, "2-й": 2, "2й": 2,
    "третий": 3, "3-й": 3, "3й": 3,
    "четвертый": 4, "четвёртый": 4, "4-й": 4, "4й": 4,
    "пятый": 5, "5-й": 5, "5й": 5,
    "шестой": 6, "6-й": 6, "6й": 6,
    "седьмой": 7, "7-й": 7, "7й": 7,
    "восьмой": 8, "8-й": 8, "8й": 8,
    "девятый": 9, "9-й": 9, "9й": 9,
    "десятый": 10, "10-й": 10, "10й": 10,
};
const ROMAN = { II: 2, III: 3, IV: 4, V: 5, VI: 6, VII: 7, VIII: 8, IX: 9, X: 10 };
const messages = {
    en: {
        title: "Sortbox",
        notSaved: "Download source was not saved.",
        enableIntegration: "Enable browser integration in Sortbox settings.",
    },
    ru: {
        title: "Sortbox",
        notSaved: "Источник загрузки не сохранён.",
        enableIntegration: "Включите интеграцию в настройках Sortbox.",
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

function isEmbeddedReferrer(url) {
    const path = url.pathname.toLowerCase();
    return (
        /(?:^|\/)(?:frame\d*|iframe\d*|embed|player|widget)(?:[./_-]|$)/.test(path)
        || url.searchParams.has("play")
    );
}

function isVideoFilename(filename) {
    const base = String(filename || "").split("/").pop() || "";
    const dot = base.lastIndexOf(".");
    if (dot <= 0) return false;
    return videoExtensions.has(base.slice(dot + 1).toLowerCase());
}

function cleanTabTitle(raw) {
    return String(raw || "")
        .replace(/\s*\[\d+\s*[-–—]\s*\d+\s*из\s*\d+\+?\].*$/i, "")
        .replace(/\s*\[\d+\s*из\s*\d+\+?\].*$/i, "")
        .replace(/\s*[-|—–]\s*смотреть\s+онлайн.*$/i, "")
        .replace(/\s*[-|—–]\s*animevost.*$/i, "")
        .replace(/\s+/g, " ")
        .trim();
}

function extractSeasonFromTitle(raw) {
    const text = String(raw || "");
    const lower = text.toLowerCase();
    const ruWord = lower.match(/(?:^|[^\p{L}\p{N}])(первый|второй|третий|четв[её]ртый|пятый|шестой|седьмой|восьмой|девятый|десятый|\d{1,2}-?й)\s+сезон(?=$|[^\p{L}\p{N}])/u);
    if (ruWord && RU_ORDINALS[ruWord[1]]) return RU_ORDINALS[ruWord[1]];
    const ruNum = lower.match(/(?:^|[^\p{L}\p{N}])(\d{1,2})\s+сезон(?=$|[^\p{L}\p{N}])/u)
        || lower.match(/(?:^|[^\p{L}\p{N}])сезон\s*(\d{1,2})(?=$|[^\p{L}\p{N}])/u);
    if (ruNum) {
        const n = parseInt(ruNum[1], 10);
        if (n >= 1 && n <= 99) return n;
    }
    const enSeason = lower.match(/\bseason\s*(\d{1,2})\b/i)
        || lower.match(/\b(\d{1,2})(?:st|nd|rd|th)\s+season\b/i)
        || lower.match(/(?:^|[^\p{L}\p{N}])(?:tv|тв)[-\s]?(\d{1,2})(?=$|[^\p{L}\p{N}])/u);
    if (enSeason) {
        const n = parseInt(enSeason[1], 10);
        if (n >= 1 && n <= 99) return n;
    }
    const roman = text.match(/(?:^|[\s:(])(II|III|IV|V|VI|VII|VIII|IX|X)(?:\s*\)|$)/);
    if (roman && ROMAN[roman[1]]) return ROMAN[roman[1]];
    return 0;
}

function stripSeasonFromTitle(title) {
    return String(title || "")
        .replace(/\s*\(\s*(?:первый|второй|третий|четв[её]ртый|пятый|шестой|седьмой|восьмой|девятый|десятый|\d{1,2}(?:-?й)?)\s+сезон\s*\)/giu, "")
        .replace(/\s*\[\s*(?:тв|tv)[-\s]?\d{1,2}\s*\]/giu, "")
        .replace(/\s*\(\s*(?:тв|tv)[-\s]?\d{1,2}\s*\)/giu, "")
        .replace(/\s*\(\s*(?:season\s*\d{1,2}|\d{1,2}(?:st|nd|rd|th)\s+season)\s*\)/gi, "")
        .replace(/(?:\s+[-–—:]?)?\s+(?:первый|второй|третий|четв[её]ртый|пятый|шестой|седьмой|восьмой|девятый|десятый|\d{1,2}(?:-?й)?)\s+сезон\s*$/iu, "")
        .replace(/(?:\s+[-–—:]?)?\s+(?:season\s*\d{1,2}|\d{1,2}(?:st|nd|rd|th)\s+season)\s*$/i, "")
        .replace(/\s+/g, " ")
        .trim();
}

function isLatinSegment(segment) {
    const bare = stripSeasonFromTitle(segment)
        .replace(/\s*\(\s*(?:фильм|спешл|ова|ova)\s*\d*\s*\)/giu, "")
        .trim();
    return /[A-Za-z]/.test(bare) && !/[А-Яа-яЁё]/.test(bare);
}

function stripForeignTitle(cleaned) {
    const parts = cleaned.split(/\s*\/\s*/).map(part => part.trim()).filter(Boolean);
    let display = cleaned;
    if (parts.length >= 2 && /[А-Яа-яЁё]/.test(parts[0])) {
        const kept = [parts[0]];
        for (let i = 1; i < parts.length; i++) {
            if (isLatinSegment(parts[i])) break;
            kept.push(parts[i]);
        }
        display = kept.join(" / ");
    }
    const stripped = stripSeasonFromTitle(display);
    const noLatinTail = stripped.replace(
        /^([А-Яа-яЁё][^A-Za-z]*?[А-Яа-яЁё0-9»)"'])\s+(?:[A-Za-z][A-Za-z0-9'’!.:-]*\s+){1,}[A-Za-z][A-Za-z0-9'’!.:-]*$/u,
        "$1"
    ).trim();
    return noLatinTail || stripped || display;
}

function parseEpisodeNumber(episodeLabel) {
    const label = String(episodeLabel || "").trim();
    if (!label) return null;
    if (/(?:ova|ова|спешл|special|фильм|movie)/i.test(label)) return null;
    const match = label.match(/^(\d{1,4})\s*(?:серия|серии|эпизод|episode|ep\.?)$/i)
        || label.match(/^(?:серия|эпизод|episode|ep\.?)\s*(\d{1,4})$/i);
    if (!match) return null;
    const num = parseInt(match[1], 10);
    return Number.isFinite(num) && num >= 0 && num <= 9999 ? num : null;
}

function formatSeriesTitle(rawTitle, explicitSeason, episodeLabel) {
    const title = String(rawTitle || "").trim();
    if (!title) return "";
    if (!episodeLabel) return stripForeignTitle(title);
    const epNum = parseEpisodeNumber(episodeLabel);
    if (epNum !== null) {
        const seasonNum = (Number.isInteger(explicitSeason) && explicitSeason > 0)
            ? explicitSeason
            : (extractSeasonFromTitle(title) || 1);
        const base = stripForeignTitle(title);
        const e = String(epNum).padStart(2, "0");
        return `${base} — ${seasonNum} сезон ${e} серия`;
    }
    return `${stripForeignTitle(title)} — ${episodeLabel}`;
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
            if (isOriginOnly(referrer) || isEmbeddedReferrer(refUrl)) {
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
            }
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

async function pruneSessionPrefix(prefix) {
    if (!api.storage?.session?.get || !api.storage?.session?.remove) return;
    try {
        const all = await api.storage.session.get(null);
        if (!all || typeof all !== "object") return;
        const matching = Object.entries(all)
            .filter(([key]) => key.startsWith(prefix))
            .map(([key, value]) => ({
                key,
                ts: typeof value?.ts === "number" ? value.ts : 0,
            }));
        if (matching.length <= maxSessionEntries) return;
        matching.sort((a, b) => a.ts - b.ts);
        const stale = matching.slice(0, matching.length - maxSessionEntries).map(entry => entry.key);
        if (stale.length) {
            await api.storage.session.remove(stale);
        }
    } catch {}
}

async function storePending(id, tabs) {
    if (!tabs.length || finishedIds.has(id)) return;
    const key = pendingPrefix + id;
    if (api.storage?.session?.set) {
        try {
            await api.storage.session.set({ [key]: { ts: Date.now(), tabs } });
            await pruneSessionPrefix(pendingPrefix);
            return;
        } catch {}
    }
    if (memoryPending.size >= maxSessionEntries) {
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
            const raw = data?.[key];
            const tabs = Array.isArray(raw) ? raw : (Array.isArray(raw?.tabs) ? raw.tabs : []);
            if (tabs.length) saved = tabs;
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

function markFinished(id) {
    if (finishedIds.size >= 500) {
        const oldest = finishedIds.values().next().value;
        if (oldest !== undefined) finishedIds.delete(oldest);
    }
    finishedIds.add(id);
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

function sanitizeIdMap(raw) {
    if (!raw || typeof raw !== "object") return {};
    const out = {};
    let count = 0;
    for (const [key, val] of Object.entries(raw)) {
        if (count >= 200) break;
        if (/^\d{5,}$/.test(key) && typeof val === "string" && /^\d{5,}$/.test(val)) {
            out[key] = val;
            count++;
        }
    }
    return out;
}

function extractDownloadVideoId(item) {
    if (typeof item?.referrer === "string") {
        const match = item.referrer.match(/[?&]play=(\d{5,})(?:[&#]|$)/);
        if (match) return match[1];
    }
    if (typeof item?.filename === "string") {
        const base = item.filename.split("/").pop() || "";
        const match = base.match(
            /^[_-]?(?:(?:240|360|480|540|720|1080|1440|2160)p?[_-]|(?:sd|hd|fhd|uhd)[_-])?(\d{5,})(?:\s*\(\d+\))?(?:\.[^.]+)?$/i
        );
        if (match) return match[1];
    }
    for (const candidate of [item?.url, item?.finalUrl]) {
        if (typeof candidate === "string") {
            const match = candidate.match(
                /\/[_-]?(?:(?:240|360|480|540|720|1080|1440|2160)p?[_-]|(?:sd|hd|fhd|uhd)[_-])?(\d{5,})(?:\.[a-z0-9]+)?(?:[?#]|$)/i
            );
            if (match) return match[1];
        }
    }
    return "";
}

function hasSpecificPageReferrer(item) {
    const referrer = webAddress(item?.referrer, true);
    if (!referrer || isOriginOnly(referrer)) return false;
    try {
        return !isEmbeddedReferrer(new URL(referrer));
    } catch {
        return false;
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

async function saveMetaEntry(cleanUrl, entry) {
    if (memoryPageMeta.size >= maxSessionEntries) {
        const oldest = memoryPageMeta.keys().next().value;
        if (oldest !== undefined) memoryPageMeta.delete(oldest);
    }
    memoryPageMeta.set(cleanUrl, entry);
    if (api.storage?.session?.set) {
        try {
            await api.storage.session.set({ [metaPrefix + cleanUrl]: entry });
            await pruneSessionPrefix(metaPrefix);
        } catch {}
    }
}

async function storePageMeta(pageUrl, title, season, episode, episodesById, downloadIds) {
    const cleanUrl = webAddress(pageUrl, true);
    if (!cleanUrl) return;
    const existing = (await readPageMeta(cleanUrl)) || {};
    const mergedEpisodes = {
        ...sanitizeEpisodesById(existing.episodesById),
        ...sanitizeEpisodesById(episodesById),
    };
    const mergedIdToPlay = sanitizeIdMap(existing.idToPlay);
    const activePlayId = existing.activePlayId || "";
    if (Array.isArray(downloadIds) && activePlayId) {
        for (const dlId of downloadIds) {
            if (typeof dlId === "string" && /^\d{5,}$/.test(dlId)) {
                mergedIdToPlay[dlId] = activePlayId;
            }
        }
    }
    const cleanSeason = Number.isInteger(season) && season > 0 && season <= 99
        ? season
        : (existing.season || 0);
    const entry = {
        ts: Date.now(),
        title: typeof title === "string" && title.trim()
            ? title.trim().slice(0, 200)
            : (existing.title || ""),
        season: cleanSeason,
        episode: typeof episode === "string" && episode.trim()
            ? episode.trim().slice(0, 64)
            : (existing.episode || ""),
        episodesById: mergedEpisodes,
        idToPlay: mergedIdToPlay,
        activePlayId,
    };
    if (!entry.title && !entry.episode && !Object.keys(entry.episodesById).length) return;
    await saveMetaEntry(cleanUrl, entry);
}

async function storeFrameMedia(pageUrl, playId, downloadIds) {
    const cleanUrl = webAddress(pageUrl, true);
    if (!cleanUrl) return;
    const existing = (await readPageMeta(cleanUrl)) || {};
    const validPlay = typeof playId === "string" && /^\d{5,}$/.test(playId)
        ? playId
        : (existing.activePlayId || "");
    const mergedIdToPlay = sanitizeIdMap(existing.idToPlay);
    if (validPlay && Array.isArray(downloadIds)) {
        for (const dlId of downloadIds) {
            if (typeof dlId === "string" && /^\d{5,}$/.test(dlId)) {
                mergedIdToPlay[dlId] = validPlay;
            }
        }
    }
    const entry = {
        ts: Date.now(),
        title: existing.title || "",
        season: existing.season || 0,
        episode: existing.episode || "",
        episodesById: sanitizeEpisodesById(existing.episodesById),
        idToPlay: mergedIdToPlay,
        activePlayId: validPlay,
    };
    await saveMetaEntry(cleanUrl, entry);
}

async function findPageByVideoId(videoId, tabs) {
    if (!videoId) return "";
    for (const tab of tabs) {
        const meta = await readPageMeta(tab.url);
        if (!meta) continue;
        if (meta.episodesById?.[videoId] || meta.idToPlay?.[videoId] || meta.activePlayId === videoId) {
            return tab.url;
        }
    }
    return "";
}

async function resolveTitle(page, item, tabs) {
    if (!page) return "";
    const meta = await readPageMeta(page);
    const videoId = extractDownloadVideoId(item);
    const isVideo = isVideoFilename(item?.filename);
    const mappedPlayId = (videoId && meta?.idToPlay?.[videoId]) || "";
    const matchedEpisode =
        (videoId && meta?.episodesById?.[videoId])
        || (mappedPlayId && meta?.episodesById?.[mappedPlayId])
        || (isVideo && meta?.activePlayId && meta?.episodesById?.[meta.activePlayId])
        || (isVideo ? meta?.episode || "" : "");
    if (meta?.title) {
        return formatSeriesTitle(meta.title, meta.season, matchedEpisode);
    }
    const matchedTab = tabs.find(tab => tab.url === page && tab.title);
    if (!matchedTab) return "";
    const cleaned = cleanTabTitle(matchedTab.title);
    let season = extractSeasonFromTitle(cleaned);
    const base = stripForeignTitle(cleaned);
    if (!season) {
        const leftNum = base.match(/\s([2-9])$/);
        if (leftNum) season = parseInt(leftNum[1], 10);
    }
    if (base && matchedEpisode) {
        return formatSeriesTitle(base, season, matchedEpisode);
    }
    return base || cleaned || matchedTab.title;
}

let lastBackgroundError = "";

async function status(error = "") {
    lastBackgroundError = error || "";
    if (api.storage?.session?.set) {
        try {
            if (error) {
                await api.storage.session.set({ [lastErrorKey]: error });
            } else if (api.storage?.session?.remove) {
                await api.storage.session.remove(lastErrorKey);
            }
        } catch {}
    }
    if (error && api.action?.setBadgeBackgroundColor) {
        try {
            await api.action.setBadgeBackgroundColor({ color: "#b6483c" });
        } catch {}
    }
    await api.action.setBadgeText({ text: error ? "!" : "" });
    await api.action.setTitle({ title: error || t("title") });
}

if (api.runtime?.onMessage?.addListener) {
    api.runtime.onMessage.addListener((message, sender, sendResponse) => {
        const respond = promise => {
            promise.then(
                result => { try { sendResponse?.(result); } catch {} },
                () => { try { sendResponse?.({ ok: false }); } catch {} },
            );
            return true;
        };
        if (message?.type === "clear_badge") {
            return respond(status().then(() => ({ ok: true })));
        }
        if (message?.type === "get_last_error") {
            return respond((async () => {
                let err = lastBackgroundError;
                if (!err && api.storage?.session?.get) {
                    try {
                        const data = await api.storage.session.get(lastErrorKey);
                        if (typeof data?.[lastErrorKey] === "string") err = data[lastErrorKey];
                    } catch {}
                }
                return { ok: true, error: err };
            })());
        }
        if (sender?.tab?.incognito) return false;
        if (message?.type === "frame_media") {
            const pageUrl = sender?.tab?.url || "";
            return respond(
                storeFrameMedia(pageUrl, message.playId, message.downloadIds)
                    .then(() => ({ ok: true }))
            );
        }
        if (message?.type !== "page_meta") return false;
        const pageUrl = message.url || sender?.tab?.url || "";
        return respond(
            storePageMeta(
                pageUrl,
                message.title,
                message.season,
                message.episode,
                message.episodesById,
                message.downloadIds,
            ).then(() => ({ ok: true }))
        );
    });
}

if (api.downloads.onCreated) {
    api.downloads.onCreated.addListener(item => {
        if (!item || item.incognito || typeof item.id !== "number") return;
        finishedIds.delete(item.id);
        const work = (async () => {
            const tabs = await snapshotTabs();
            if (!finishedIds.has(item.id)) {
                await storePending(item.id, tabs);
            }
        })();
        pendingWrites.set(item.id, work);
        work.finally(() => {
            if (pendingWrites.get(item.id) === work) {
                pendingWrites.delete(item.id);
            }
        });
        return work;
    });
}

if (api.downloads.onErased) {
    api.downloads.onErased.addListener(id => {
        markFinished(id);
        return dropPending(id);
    });
}

api.downloads.onChanged.addListener(async delta => {
    if (delta.state?.current === "interrupted") {
        markFinished(delta.id);
        const inflight = pendingWrites.get(delta.id);
        if (inflight) await inflight;
        await dropPending(delta.id);
        return;
    }
    if (delta.state?.current !== "complete") return;
    const inflight = pendingWrites.get(delta.id);
    if (inflight) await inflight;
    markFinished(delta.id);
    const savedTabs = await takePending(delta.id);
    try {
        const [item] = await api.downloads.search({ id: delta.id });
        if (!item || item.incognito || !item.filename?.startsWith("/")) return;

        const currentTabs = await snapshotTabs();
        const tabs = mergeTabs(savedTabs, currentTabs);
        const file = webAddress(item.url) || webAddress(item.finalUrl);
        const videoId = extractDownloadVideoId(item);
        let resolved = "";
        if (videoId && !hasSpecificPageReferrer(item)) {
            resolved = await findPageByVideoId(videoId, tabs);
        }
        if (!resolved) {
            resolved = resolvePage(item, file, tabs);
        }
        if ((!resolved || resolved === file) && videoId) {
            const metaPage = await findPageByVideoId(videoId, tabs);
            if (metaPage) resolved = metaPage;
        }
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
    } catch (error) {
        const detail = error?.message ? `${t("enableIntegration")} (${error.message})` : t("enableIntegration");
        await status(detail);
    }
});
