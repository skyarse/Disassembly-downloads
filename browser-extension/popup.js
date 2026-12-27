const api = globalThis.browser ?? globalThis.chrome;
const appName = api.i18n.getMessage("extName");
const host = "net.skyarse.downloads_triage";
const summary = document.getElementById("summary");
const openAppButton = document.getElementById("open-app");
const filterInput = document.getElementById("filter");
const statusBar = document.getElementById("status-bar");
const message = document.getElementById("message");
const retryButton = document.getElementById("retry");
const permissionBar = document.getElementById("permission-bar");
const grantSiteButton = document.getElementById("grant-site");
const pageSection = document.getElementById("page-section");
const pageHeading = document.getElementById("page-heading");
const list = document.getElementById("files");
const recentSection = document.getElementById("recent-section");
const recentHeading = document.getElementById("recent-heading");
const recentList = document.getElementById("recent");
const footer = document.getElementById("footer");
const restoreButton = document.getElementById("restore-hidden");
const trackingParams = new Set(["fbclid", "gclid", "yclid", "mc_cid", "mc_eid"]);
const animevostHostRe = /(?:^|\.)(?:animevost\.org|vost\.pw)$/i;
const cacheKey = "popup_cache_v1";
const messages = {
    en: {
        checking: "Checking downloads…",
        verifying: "Checking files that may have changed…",
        waiting: `${appName} is taking longer than usual. You can wait or retry.`,
        badReply: "The app returned an unexpected response.",
        requestFailed: "The app could not complete the request.",
        repairHint: `Click "Repair browser connection" in ${appName} settings.`,
        connectTitle: `Could not reach ${appName}`,
        browserPrefix: "Browser: ",
        listTitle: "Could not load downloads",
        fromThisPage: "From this page",
        recentDownloads: "Recent downloads",
        none: "No recorded downloads yet",
        noMatches: "No matching downloads",
        filterPlaceholder: "Filter by file, folder, or site…",
        showInDolphin: "In Dolphin",
        shownInDolphin: "Opened ✓",
        showInDolphinLabel: "Show in Dolphin: ",
        openSource: "Open source page",
        openApp: "Open app",
        hideFromList: "Hide from list",
        restoreHidden: "Show hidden",
        retry: "Retry",
        grantSite: "Allow episode detection on this site",
        removedGone: "File was deleted or moved outside watched folders.",
    },
    ru: {
        checking: "Ищем загрузки…",
        verifying: "Проверяем файлы, которые могли измениться…",
        waiting: `${appName} долго отвечает. Можно подождать или повторить запрос.`,
        badReply: "Приложение вернуло непонятный ответ.",
        requestFailed: "Приложение не смогло выполнить запрос.",
        repairHint: "В настройках приложения нажмите «Восстановить связь с браузером».",
        connectTitle: `Не удалось связаться с ${appName}`,
        browserPrefix: "Браузер: ",
        listTitle: "Не удалось получить список загрузок",
        fromThisPage: "С этой страницы",
        recentDownloads: "Недавние загрузки",
        none: "Сохранённых загрузок пока нет",
        noMatches: "Ничего не найдено",
        filterPlaceholder: "Поиск по файлу, папке или сайту…",
        showInDolphin: "В Dolphin",
        shownInDolphin: "Открыто ✓",
        showInDolphinLabel: "Показать в Dolphin: ",
        openSource: "Открыть страницу загрузки",
        openApp: "Открыть",
        hideFromList: "Скрыть из списка",
        restoreHidden: "Вернуть скрытые",
        retry: "Повторить",
        grantSite: "Разрешить определение серий на этом сайте",
        removedGone: "Файл был удалён или перенесён вне отслеживаемых папок.",
    },
};

const state = {
    page: "",
    pageFiles: [],
    recentFiles: [],
    hiddenCount: 0,
    query: "",
    connected: false,
};

function currentLanguage() {
    const raw = (api.i18n?.getUILanguage?.() || globalThis.navigator?.language || "en").toLowerCase();
    return raw.startsWith("ru") ? "ru" : "en";
}

function t(key) {
    const lang = currentLanguage();
    return messages[lang][key] ?? messages.en[key];
}

function isTrackingParam(name) {
    const lower = name.toLowerCase();
    return lower.startsWith("utm_") || trackingParams.has(lower);
}

function showMessage(text = "", showRetry = false) {
    message.textContent = text;
    message.hidden = !text;
    if (retryButton) {
        retryButton.hidden = !showRetry;
        retryButton.textContent = t("retry");
    }
    if (statusBar) {
        statusBar.hidden = !text && !showRetry;
    }
}

function webAddress(value, cleanPage = false) {
    if (typeof value !== "string" || value.length > 16384) return "";
    try {
        const url = new URL(value);
        if (!["http:", "https:"].includes(url.protocol) || url.username || url.password) {
            return "";
        }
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

class ConnectionError extends Error {}

async function request(input) {
    let reply;
    try {
        reply = await api.runtime.sendNativeMessage(host, input);
    } catch (error) {
        throw new ConnectionError(error?.message || "");
    }
    if (!reply || typeof reply.ok !== "boolean") {
        throw new ConnectionError(t("badReply"));
    }
    if (!reply.ok) throw new Error(reply.message || t("requestFailed"));
    return reply;
}

function describeError(error, title, offerRetry = title) {
    const detail = error?.message;
    if (title) {
        state.connected = false;
        state.pageFiles = [];
        state.recentFiles = [];
        state.hiddenCount = 0;
        renderState();
    }
    if (error instanceof ConnectionError) {
        const hint = t("repairHint");
        if (title) summary.textContent = t("connectTitle");
        showMessage(detail ? hint + " " + t("browserPrefix") + detail : hint, offerRetry);
    } else {
        if (title) summary.textContent = t("listTitle");
        showMessage(detail || t("requestFailed"), offerRetry);
    }
}

async function readPopupCache() {
    if (!api.storage?.session?.get) return null;
    try {
        const data = await api.storage.session.get(cacheKey);
        const entry = data?.[cacheKey];
        return entry && typeof entry === "object" ? entry : null;
    } catch {
        return null;
    }
}

function writePopupCache() {
    if (!api.storage?.session?.set) return;
    try {
        Promise.resolve(api.storage.session.set({
            [cacheKey]: {
                page: state.page,
                pageFiles: state.pageFiles,
                recentFiles: state.recentFiles,
                hiddenCount: state.hiddenCount,
            },
        })).catch(() => {});
    } catch {}
}

function clearList(container) {
    if (typeof container.replaceChildren === "function") {
        container.replaceChildren();
    } else if (Array.isArray(container.children)) {
        container.children.length = 0;
    }
}

function matchesQuery(file, needle) {
    if (!needle) return true;
    const name = (file.name || "").toLowerCase();
    const folder = (file.folder || "").toLowerCase();
    const page = (file.page || "").toLowerCase();
    return name.includes(needle) || folder.includes(needle) || page.includes(needle);
}

function removeFileById(id) {
    state.pageFiles = state.pageFiles.filter(item => item.id !== id);
    state.recentFiles = state.recentFiles.filter(item => item.id !== id);
    renderState();
    writePopupCache();
}

function createRow(file, showSourceButton) {
    const row = document.createElement("li");
    const meta = document.createElement("div");
    meta.className = "file-meta";

    const name = document.createElement("span");
    name.className = "file-name";
    name.textContent = file.name;
    meta.append(name);

    if (file.folder) {
        const folder = document.createElement("span");
        folder.className = "file-folder";
        folder.textContent = file.folder;
        meta.append(folder);
    }
    row.append(meta);

    const actions = document.createElement("div");
    actions.className = "actions";

    const button = document.createElement("button");
    button.type = "button";
    button.textContent = t("showInDolphin");
    button.setAttribute("aria-label", t("showInDolphinLabel") + file.name);
    button.addEventListener("click", async () => {
        button.disabled = true;
        showMessage();
        try {
            const result = await request({
                action: "show_download",
                page: state.page,
                id: file.id,
            });
            if (!result.available) {
                showMessage(t("removedGone"));
                removeFileById(file.id);
                return;
            }
            button.textContent = t("shownInDolphin");
            if (typeof setTimeout === "function") {
                setTimeout(() => { button.textContent = t("showInDolphin"); }, 900);
            }
        } catch (error) {
            describeError(error, false);
        } finally {
            button.disabled = false;
        }
    });
    actions.append(button);

    const sourceUrl = showSourceButton ? webAddress(file.page, true) : "";
    if (sourceUrl && sourceUrl !== state.page && api.tabs?.create) {
        const sourceBtn = document.createElement("button");
        sourceBtn.type = "button";
        sourceBtn.className = "source-btn";
        sourceBtn.textContent = "↗";
        sourceBtn.title = t("openSource");
        sourceBtn.setAttribute("aria-label", t("openSource") + ": " + file.name);
        sourceBtn.addEventListener("click", () => {
            api.tabs.create({ url: sourceUrl });
        });
        actions.append(sourceBtn);
    }

    const forgetBtn = document.createElement("button");
    forgetBtn.type = "button";
    forgetBtn.className = "forget-btn";
    forgetBtn.textContent = "×";
    forgetBtn.title = t("hideFromList");
    forgetBtn.setAttribute("aria-label", t("hideFromList") + ": " + file.name);
    forgetBtn.addEventListener("click", async () => {
        forgetBtn.disabled = true;
        showMessage();
        try {
            await request({ action: "forget_download", id: file.id });
            await load(state.page);
        } catch (error) {
            describeError(error, false);
            forgetBtn.disabled = false;
        }
    });
    actions.append(forgetBtn);

    row.append(actions);
    return row;
}

function renderState() {
    clearList(list);
    clearList(recentList);

    const pageIds = new Set(state.pageFiles.map(file => file.id));
    const uniqueRecent = state.recentFiles.filter(file => !pageIds.has(file.id));
    const totalCount = state.pageFiles.length + uniqueRecent.length;

    if (totalCount === 0 && state.query) {
        state.query = "";
        if (filterInput) filterInput.value = "";
    }

    if (openAppButton) {
        openAppButton.hidden = !state.connected;
        openAppButton.textContent = t("openApp");
    }

    if (filterInput) {
        const showFilter = totalCount >= 5 || state.query.trim().length > 0;
        const wasHidden = filterInput.hidden;
        filterInput.hidden = !showFilter;
        filterInput.placeholder = t("filterPlaceholder");
        filterInput.setAttribute("aria-label", t("filterPlaceholder"));
        if (showFilter && wasHidden && typeof filterInput.focus === "function") {
            filterInput.focus();
        }
    }

    const needle = state.query.trim().toLowerCase();
    const visiblePage = state.pageFiles.filter(file => matchesQuery(file, needle));
    const visibleRecent = uniqueRecent.filter(file => matchesQuery(file, needle));

    for (const file of visiblePage) {
        list.append(createRow(file, false));
    }
    for (const file of visibleRecent) {
        recentList.append(createRow(file, true));
    }

    pageHeading.textContent = t("fromThisPage");
    recentHeading.textContent = t("recentDownloads");
    pageSection.hidden = !visiblePage.length;
    recentSection.hidden = !visibleRecent.length;

    if (totalCount === 0) {
        summary.textContent = t("none");
    } else if (!visiblePage.length && !visibleRecent.length) {
        summary.textContent = t("noMatches");
    } else {
        summary.textContent = appName;
    }

    if (footer && restoreButton) {
        footer.hidden = state.hiddenCount <= 0;
        restoreButton.textContent = `${t("restoreHidden")} (${state.hiddenCount})`;
    }
}

async function checkSitePermission(page) {
    if (!permissionBar || !grantSiteButton || !page || !api.permissions?.contains || !api.permissions?.request) {
        return;
    }
    try {
        const parsed = new URL(page);
        if (!animevostHostRe.test(parsed.hostname)) return;
        const originPattern = `${parsed.origin}/*`;
        const granted = await api.permissions.contains({ origins: [originPattern] });
        if (granted) {
            permissionBar.hidden = true;
            return;
        }
        grantSiteButton.textContent = t("grantSite");
        permissionBar.hidden = false;
        grantSiteButton.onclick = async () => {
            try {
                const ok = await api.permissions.request({ origins: [originPattern] });
                if (ok) permissionBar.hidden = true;
            } catch {}
        };
    } catch {}
}

function applyResult(page, result) {
    state.connected = true;
    state.page = page;
    state.pageFiles = (result.files || []).filter(file => file.available !== false)
        .map(file => file.page ? file : { ...file, page });
    state.recentFiles = (result.recent || []).filter(file => file.available !== false);
    state.hiddenCount = Number.isInteger(result.hidden_count) && result.hidden_count > 0
        ? result.hidden_count
        : 0;
    renderState();
    writePopupCache();
}

async function syncBackgroundStatus(sequence) {
    if (!api.runtime?.sendMessage) return;
    try {
        const [reply] = await Promise.all([
            Promise.resolve(api.runtime.sendMessage({ type: "get_last_error" })).catch(() => null),
            Promise.resolve(api.runtime.sendMessage({ type: "clear_badge" })).catch(() => null),
        ]);
        if (reply?.error && sequence === loadSequence) {
            showMessage(reply.error, false);
        }
    } catch {}
}

async function getDownloads(page, showPartial) {
    const query = { action: "list_downloads", page };
    let result;
    try {
        result = await request({ ...query, preview: true });
    } catch (error) {
        // Desktop versions through 0.3.8 reject unknown request fields.
        if (error.message !== "data did not match any variant of untagged enum Request") throw error;
        result = await request(query);
    }
    if (result.pending) {
        if (!showPartial(result)) return result;
        result = await request(query);
    }
    const hasLegacy = Boolean(page && result.legacy_urls?.length);
    if (hasLegacy) {
        if (!showPartial(result)) return result;
        const wanted = new Set(result.legacy_urls);
        let cursor = result.legacy_before;
        while (Number.isSafeInteger(cursor) && cursor > 0) {
            const older = await request({ ...query, legacy_before: cursor });
            for (const url of older.legacy_urls || []) wanted.add(url);
            if (!(older.legacy_before < cursor)) break;
            cursor = older.legacy_before;
        }
        const downloads = await api.downloads.search({ state: "complete", limit: 0 });
        const candidates = [];
        for (const item of downloads) {
            if (item.incognito || !item.filename?.startsWith("/")) continue;
            const url = webAddress(item.url) || webAddress(item.finalUrl);
            if (wanted.has(url)) candidates.push({ path: item.filename, url });
            if (wanted.has("") && webAddress(item.referrer, true) === page) {
                candidates.push({ path: item.filename, url: "" });
            }
        }
        const encode = new TextEncoder();
        const budget = 250000 - encode.encode(JSON.stringify(query)).length;
        let batch = [];
        let length = 0;
        for (const candidate of candidates) {
            const size = encode.encode(JSON.stringify(candidate)).length + 1;
            if (size > budget) continue;
            if (length + size > budget) {
                result = await request({ ...query, candidates: batch });
                batch = [];
                length = 0;
            }
            batch.push(candidate);
            length += size;
        }
        if (batch.length) result = await request({ ...query, candidates: batch });
    }
    return result;
}

let loadSequence = 0;
async function load(page) {
    // A cached row can be hidden while the initial list is still loading.
    const sequence = ++loadSequence;
    showMessage();
    let partial = false;
    let waiting = false;
    const timer = setTimeout(() => {
        if (sequence !== loadSequence) return;
        waiting = true;
        if (!state.connected) summary.textContent = appName;
        openAppButton.textContent = t("openApp");
        openAppButton.hidden = false;
        retryButton.disabled = false;
        showMessage(t("waiting"), true);
    }, 5000);
    try {
        const result = await getDownloads(page, preview => {
            if (sequence !== loadSequence) return false;
            partial = true;
            applyResult(page, preview);
            if (!state.pageFiles.length && !state.recentFiles.length) summary.textContent = appName;
            if (!waiting) showMessage(t(preview.pending ? "verifying" : "checking"));
            return true;
        });
        if (sequence !== loadSequence) return;
        if (partial || waiting) showMessage();
        applyResult(page, result);
    } catch (error) {
        if (sequence !== loadSequence) return;
        if (partial) {
            showMessage(error.message || t("listTitle"), true);
            return;
        }
        throw error;
    } finally {
        clearTimeout(timer);
    }
    void syncBackgroundStatus(sequence);
    void checkSitePermission(page);
}

async function initialValue(promise, fallback) {
    let timer;
    try {
        return await Promise.race([
            promise,
            new Promise(resolve => { timer = setTimeout(() => resolve(fallback), 1500); }),
        ]);
    } catch {
        return fallback;
    } finally {
        clearTimeout(timer);
    }
}

async function start() {
    if (document.documentElement) document.documentElement.lang = currentLanguage();
    if (typeof document.title === "string") document.title = appName;
    summary.textContent = t("checking");
    if (filterInput) {
        filterInput.addEventListener("input", () => {
            state.query = filterInput.value || "";
            renderState();
        });
    }
    if (openAppButton) {
        openAppButton.addEventListener("click", async () => {
            openAppButton.disabled = true;
            if (retryButton.hidden) showMessage();
            try {
                await request({ action: "open_app" });
            } catch (error) {
                describeError(error, false, !retryButton.hidden);
            } finally {
                openAppButton.disabled = false;
            }
        });
    }
    if (retryButton) {
        retryButton.addEventListener("click", async () => {
            retryButton.disabled = true;
            if (!state.connected) summary.textContent = t("checking");
            try {
                await load(state.page);
            } catch (error) {
                describeError(error, true);
            } finally {
                retryButton.disabled = false;
            }
        });
    }
    if (restoreButton) {
        restoreButton.addEventListener("click", async () => {
            restoreButton.disabled = true;
            showMessage();
            try {
                await request({ action: "restore_hidden" });
                await load(state.page);
            } catch (error) {
                describeError(error, false);
            } finally {
                restoreButton.disabled = false;
            }
        });
    }
    try {
        const [[tab], cached] = await Promise.all([
            initialValue(api.tabs.query({ active: true, currentWindow: true }), []),
            initialValue(readPopupCache(), null),
        ]);
        const page = webAddress(tab?.url, true);
        state.page = page;
        if (cached && (Array.isArray(cached.recentFiles) || Array.isArray(cached.pageFiles))) {
            state.connected = true;
            state.pageFiles = cached.page === page && Array.isArray(cached.pageFiles)
                ? cached.pageFiles
                : [];
            state.recentFiles = Array.isArray(cached.recentFiles) ? cached.recentFiles : [];
            state.hiddenCount = Number.isInteger(cached.hiddenCount) && cached.hiddenCount > 0
                ? cached.hiddenCount
                : 0;
            if (state.pageFiles.length || state.recentFiles.length) {
                renderState();
            }
        }
        await load(page);
    } catch (error) {
        describeError(error, true);
    }
}

start();
