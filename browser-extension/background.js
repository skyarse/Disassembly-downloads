const api = globalThis.browser ?? globalThis.chrome;
const host = "net.skyarse.downloads_triage";
const pendingPages = new Map();
const trackingParams = new Set(["fbclid", "gclid", "yclid", "mc_cid", "mc_eid"]);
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

function isOriginOnly(address) {
    try {
        const url = new URL(address);
        return url.pathname === "/" && !url.search;
    } catch {
        return false;
    }
}

function resolvePage(referrer, capturedPage) {
    if (!referrer) return capturedPage;
    if (!capturedPage || !isOriginOnly(referrer)) return referrer;
    try {
        const refUrl = new URL(referrer);
        const tabUrl = new URL(capturedPage);
        if (tabUrl.origin === refUrl.origin && (tabUrl.pathname !== "/" || tabUrl.search)) {
            return capturedPage;
        }
    } catch {}
    return referrer;
}

async function captureActivePage() {
    if (!api.tabs?.query) return "";
    try {
        let tabs = await api.tabs.query({ active: true, lastFocusedWindow: true });
        if (!tabs?.length) tabs = await api.tabs.query({ active: true, currentWindow: true });
        const tab = tabs?.[0];
        if (!tab || tab.incognito) return "";
        return webAddress(tab.url, true);
    } catch {
        return "";
    }
}

function rememberPending(id, page) {
    if (!page) return;
    if (pendingPages.size >= 500) {
        const oldest = pendingPages.keys().next().value;
        if (oldest !== undefined) pendingPages.delete(oldest);
    }
    pendingPages.set(id, page);
}

async function status(error = "") {
    await api.action.setBadgeText({ text: error ? "!" : "" });
    await api.action.setTitle({ title: error || t("title") });
}

if (api.downloads.onCreated) {
    api.downloads.onCreated.addListener(async item => {
        if (!item || item.incognito || typeof item.id !== "number") return;
        const page = await captureActivePage();
        rememberPending(item.id, page);
    });
}

api.downloads.onChanged.addListener(async delta => {
    if (delta.state?.current === "interrupted") {
        pendingPages.delete(delta.id);
        return;
    }
    if (delta.state?.current !== "complete") return;
    const capturedPage = pendingPages.get(delta.id) || "";
    pendingPages.delete(delta.id);
    try {
        const [item] = await api.downloads.search({ id: delta.id });
        if (!item || item.incognito || !item.filename?.startsWith("/")) return;

        const file = webAddress(item.url) || webAddress(item.finalUrl);
        const referrer = webAddress(item.referrer, true);
        const resolved = resolvePage(referrer, capturedPage);
        const page = resolved === file ? "" : resolved;
        if (page || file) {
            const response = await api.runtime.sendNativeMessage(host, {
                path: item.filename,
                page,
                file,
                size: Number.isSafeInteger(item.fileSize) && item.fileSize >= 0
                    ? item.fileSize
                    : null,
            });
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
