const api = globalThis.browser ?? globalThis.chrome;
const host = "net.skyarse.downloads_triage";
const summary = document.getElementById("summary");
const message = document.getElementById("message");
const list = document.getElementById("files");
const trackingParams = new Set(["fbclid", "gclid", "yclid", "mc_cid", "mc_eid"]);
const messages = {
    en: {
        title: "Downloads Triage",
        checking: "Checking downloads…",
        badReply: "The app returned an unexpected response.",
        requestFailed: "The app could not complete the request.",
        repairHint: "Click \"Repair browser connection\" in Downloads Triage settings.",
        connectTitle: "Could not reach Downloads Triage",
        browserPrefix: "Browser: ",
        listTitle: "Could not load downloads",
        unavailable: "File unavailable",
        downloaded: "Already downloaded",
        none: "No recorded downloads from this page yet",
        showInDolphin: "Show in Dolphin",
        showInDolphinLabel: "Show in Dolphin: ",
        openWebPage: "Open a web page",
    },
    ru: {
        title: "Загрузки на разбор",
        checking: "Ищем загрузки…",
        badReply: "Приложение вернуло непонятный ответ.",
        requestFailed: "Приложение не смогло выполнить запрос.",
        repairHint: "В настройках приложения нажмите «Восстановить связь с браузером».",
        connectTitle: "Не удалось связаться с «Загрузками на разбор»",
        browserPrefix: "Браузер: ",
        listTitle: "Не удалось получить список загрузок",
        unavailable: "Файл недоступен",
        downloaded: "Уже скачано",
        none: "С этой страницы загрузок пока нет",
        showInDolphin: "Показать в Dolphin",
        showInDolphinLabel: "Показать в Dolphin: ",
        openWebPage: "Откройте веб-страницу",
    },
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

function showMessage(text = "") {
    message.textContent = text;
    message.hidden = !text;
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

function describeError(error, title) {
    const detail = error?.message;
    if (error instanceof ConnectionError) {
        const hint = t("repairHint");
        if (title) summary.textContent = t("connectTitle");
        showMessage(detail ? hint + " " + t("browserPrefix") + detail : hint);
    } else {
        if (title) summary.textContent = t("listTitle");
        showMessage(detail || t("requestFailed"));
    }
}

function markUnavailable(button) {
    const label = document.createElement("span");
    label.className = "unavailable";
    label.textContent = t("unavailable");
    button.replaceWith(label);
}

function render(page, files) {
    summary.textContent = files.length ? t("downloaded") : t("none");
    list.hidden = !files.length;
    for (const file of files) {
        const row = document.createElement("li");
        const name = document.createElement("span");
        name.className = "file-name";
        name.textContent = file.name;
        row.append(name);

        const button = document.createElement("button");
        button.type = "button";
        button.textContent = t("showInDolphin");
        button.setAttribute("aria-label", t("showInDolphinLabel") + file.name);
        row.append(button);
        if (!file.available) {
            markUnavailable(button);
        } else {
            button.addEventListener("click", async () => {
                button.disabled = true;
                showMessage();
                try {
                    const result = await request({ action: "show_download", page, id: file.id });
                    if (!result.available) markUnavailable(button);
                } catch (error) {
                    describeError(error, false);
                } finally {
                    button.disabled = false;
                }
            });
        }
        list.append(row);
    }
}

async function load(page) {
    const query = { action: "list_downloads", page };
    let result = await request(query);
    if (result.legacy_urls.length) {
        const wanted = new Set(result.legacy_urls);
        const downloads = await api.downloads.search({ state: "complete" });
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
    render(page, result.files);
}

async function start() {
    if (document.documentElement) document.documentElement.lang = currentLanguage();
    if (typeof document.title === "string") document.title = t("title");
    summary.textContent = t("checking");
    try {
        const [tab] = await api.tabs.query({ active: true, currentWindow: true });
        const page = webAddress(tab?.url, true);
        if (!page) {
            summary.textContent = t("openWebPage");
            return;
        }
        await load(page);
    } catch (error) {
        describeError(error, true);
    }
}

start();
