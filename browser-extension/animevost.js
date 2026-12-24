(() => {
    const api = globalThis.browser ?? globalThis.chrome;
    if (!api?.runtime?.sendMessage) return;

    const EPISODE_RE = /(?:^|[^\p{L}\p{N}_])(?:\d+\s*(?:серия|серии|эпизод|ova|ова|спешл|special|фильм)|(?:серия|эпизод|ova|ова|спешл|special)\s*\d+)(?=$|[^\p{L}\p{N}_])/iu;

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

    function decodeUnicodeEscapes(text) {
        return String(text || "").replace(/\\u([0-9a-fA-F]{4})/g, (_, hex) =>
            String.fromCharCode(parseInt(hex, 16))
        );
    }

    function cleanTitle(raw) {
        return String(raw || "")
            .replace(/\s*\[\d+\s*[-–—]\s*\d+\s*из\s*\d+\+?\].*$/i, "")
            .replace(/\s*\[\d+\s*из\s*\d+\+?\].*$/i, "")
            .replace(/\s*[-|—–]\s*смотреть\s+онлайн.*$/i, "")
            .replace(/\s*[-|—–]\s*animevost.*$/i, "")
            .replace(/\s+/g, " ")
            .trim();
    }

    function extractSeasonNumber(raw) {
        const text = String(raw || "");
        const lower = text.toLowerCase();
        const ruWord = lower.match(/\b(первый|второй|третий|четв[её]ртый|пятый|шестой|седьмой|восьмой|девятый|десятый|\d{1,2}-?й)\s+сезон\b/u)
            || lower.match(/(?:^|[^\p{L}\p{N}])(первый|второй|третий|четв[её]ртый|пятый|шестой|седьмой|восьмой|девятый|десятый|\d{1,2}-?й)\s+сезон(?=$|[^\p{L}\p{N}])/u);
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

    function stripSeasonSuffix(title) {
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
        const bare = stripSeasonSuffix(segment)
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
        const stripped = stripSeasonSuffix(display);
        const noLatinTail = stripped.replace(
            /^([А-Яа-яЁё][^A-Za-z]*?[А-Яа-яЁё0-9»)"'])\s+(?:[A-Za-z][A-Za-z0-9'’!.:-]*\s+){1,}[A-Za-z][A-Za-z0-9'’!.:-]*$/u,
            "$1"
        ).trim();
        return noLatinTail || stripped || display;
    }

    function extractTitleAndSeason() {
        const heading = document.querySelector(".shortstoryHead h1") || document.querySelector("h1");
        const raw = heading?.textContent || document.title || "";
        const cleaned = cleanTitle(raw);
        if (!cleaned) return { title: "", season: 0 };
        let season = extractSeasonNumber(cleaned);
        const title = stripForeignTitle(cleaned);
        if (!season) {
            const leftNum = title.match(/\s([2-9])$/);
            if (leftNum) season = parseInt(leftNum[1], 10);
        }
        return { title, season };
    }

    function extractEpisodeText(element) {
        if (!element) return "";
        const text = String(element.textContent || "").replace(/\s+/g, " ").trim();
        if (!text || text.length > 48) return "";
        return EPISODE_RE.test(text) ? text : "";
    }

    function extractNumericId(text) {
        const match = String(text || "").match(/(?:^|[^\d])(\d{5,})(?=$|[^\d])/);
        return match ? match[1] : "";
    }

    function collectEpisodesById() {
        const map = {};
        let count = 0;
        const add = (id, label) => {
            if (!id || !label || map[id] || count >= 200) return;
            map[id] = label;
            count++;
        };

        for (const el of document.querySelectorAll("#items div, #items span, #items a, .epizode, [onclick]")) {
            const label = extractEpisodeText(el);
            if (!label) continue;
            const sources = [
                el.getAttribute?.("onclick") || "",
                el.id || "",
                el.getAttribute?.("data-id") || "",
                el.getAttribute?.("href") || "",
            ];
            for (const src of sources) {
                const id = extractNumericId(src);
                if (id) {
                    add(id, label);
                    break;
                }
            }
        }

        const scriptPattern = /["']([^"']{1,64})["']\s*:\s*["']?(\d{5,})["']?/g;
        for (const script of document.querySelectorAll("script:not([src])")) {
            const rawText = script.textContent || "";
            if (!rawText) continue;
            const text = rawText.includes("\\u") ? decodeUnicodeEscapes(rawText) : rawText;
            const lower = text.toLowerCase();
            if (
                !lower.includes("серия")
                && !lower.includes("серии")
                && !lower.includes("эпизод")
                && !lower.includes("ova")
                && !lower.includes("ова")
                && !lower.includes("спешл")
                && !lower.includes("фильм")
            ) {
                continue;
            }
            scriptPattern.lastIndex = 0;
            let match;
            while ((match = scriptPattern.exec(text)) !== null) {
                const label = match[1].replace(/\s+/g, " ").trim();
                if (EPISODE_RE.test(label)) {
                    add(match[2], label);
                }
            }
        }
        return map;
    }

    function collectFrameDownloadIds() {
        const ids = new Set();
        const qualityPrefix = "(?:(?:240|360|480|540|720|1080|1440|2160)p?[_-]|(?:sd|hd|fhd|uhd)[_-])?";
        const urlRe = new RegExp(
            `\\/[_-]?${qualityPrefix}(\\d{5,})(?:\\.(?:mp4|mkv|webm|avi|m3u8)|[?#]|$)`,
            "gi"
        );
        const fileRe = new RegExp(
            `^[_-]?${qualityPrefix}(\\d{5,})(?:\\s*\\(\\d+\\))?(?:\\.(?:mp4|mkv|webm|avi|m3u8))?$`,
            "i"
        );
        const addFrom = value => {
            const text = String(value || "");
            urlRe.lastIndex = 0;
            let m;
            while ((m = urlRe.exec(text)) !== null) {
                ids.add(m[1]);
            }
        };
        const addFilename = value => {
            const base = String(value || "").split("/").pop() || "";
            const m = base.match(fileRe);
            if (m) ids.add(m[1]);
        };
        for (const el of document.querySelectorAll("a[href], a[download], source[src], video[src]")) {
            addFrom(el.getAttribute?.("href") || el.getAttribute?.("src") || "");
            addFilename(el.getAttribute?.("download") || "");
        }
        for (const script of document.querySelectorAll("script:not([src])")) {
            const text = script.textContent || "";
            if (text.includes(".mp4") || text.includes("720") || text.includes("480") || text.includes("WEBSEEDS")) {
                addFrom(text);
            }
            const idMatch = text.match(/\bID\s*=\s*["']?(\d{5,})["']?/);
            if (idMatch) ids.add(idMatch[1]);
        }
        return [...ids].slice(0, 40);
    }

    function detectActiveEpisode(episodesById) {
        for (const frame of document.querySelectorAll("iframe[src]")) {
            const src = frame.getAttribute("src") || "";
            const match = src.match(/[?&]play=(\d{5,})(?:[&#]|$)/);
            if (match && episodesById[match[1]]) {
                return episodesById[match[1]];
            }
        }
        const activeSelectors = [
            "#items .epizode.active",
            "#items .active",
            ".epizode.active",
            ".epizode.selected",
            ".epizode.current",
            "[class*='epizode'][class*='active']",
            "[class*='episode'][class*='active']",
        ];
        for (const selector of activeSelectors) {
            const el = document.querySelector(selector);
            const ep = extractEpisodeText(el);
            if (ep) return ep;
        }
        const leafButtons = [...document.querySelectorAll("#items .epizode, .epizode")]
            .filter(el => extractEpisodeText(el));
        const buttons = leafButtons.length >= 2
            ? leafButtons
            : [...document.querySelectorAll("#items div, #items span, #items a")]
                .filter(el => el.children?.length === 0 && extractEpisodeText(el));
        if (buttons.length >= 2) {
            const styles = buttons.map(el => ({
                el,
                ep: extractEpisodeText(el),
                bg: globalThis.getComputedStyle ? getComputedStyle(el).backgroundColor : "",
            })).filter(item => item.ep && item.bg && item.bg !== "rgba(0, 0, 0, 0)" && item.bg !== "transparent");
            if (styles.length >= 2) {
                const counts = new Map();
                for (const item of styles) {
                    counts.set(item.bg, (counts.get(item.bg) || 0) + 1);
                }
                const unique = styles.find(item => counts.get(item.bg) === 1);
                if (unique) return unique.ep;
            }
        }
        return "";
    }

    let isTopFrame = true;
    try {
        isTopFrame = globalThis.top === globalThis.self;
    } catch {
        isTopFrame = false;
    }

    let lastSent = "";

    function reportFrame(extraId = "") {
        const href = String(globalThis.location?.href || "");
        const playMatch = href.match(/[?&]play=(\d{5,})(?:[&#]|$)/);
        const playId = playMatch ? playMatch[1] : "";
        const downloadIds = collectFrameDownloadIds();
        if (extraId && !downloadIds.includes(extraId)) downloadIds.unshift(extraId);
        if (!playId && !downloadIds.length) return;
        const signature = JSON.stringify(["frame", playId, downloadIds]);
        if (signature === lastSent) return;
        lastSent = signature;
        try {
            api.runtime.sendMessage({
                type: "frame_media",
                playId,
                downloadIds,
            });
        } catch {}
    }

    function report(explicitEpisode = "") {
        if (!isTopFrame) {
            reportFrame();
            return;
        }
        const { title, season } = extractTitleAndSeason();
        const episodesById = collectEpisodesById();
        const episode = explicitEpisode || detectActiveEpisode(episodesById);
        const downloadIds = collectFrameDownloadIds();
        if (!title && !episode && !Object.keys(episodesById).length) return;
        const url = String(globalThis.location?.href || "");
        const signature = JSON.stringify([url, title, season, episode, episodesById, downloadIds]);
        if (signature === lastSent) return;
        lastSent = signature;
        try {
            api.runtime.sendMessage({
                type: "page_meta",
                url,
                title,
                season,
                episode,
                episodesById,
                downloadIds,
            });
        } catch {}
    }

    document.addEventListener("click", event => {
        if (!isTopFrame) {
            const link = event.target?.closest?.("a[href]");
            const href = link?.getAttribute?.("href") || "";
            const downloadName = link?.getAttribute?.("download") || "";
            const id = /^blob:/i.test(href)
                ? extractNumericId(downloadName)
                : (extractNumericId(href) || extractNumericId(downloadName));
            reportFrame(id);
            return;
        }
        const target = event.target?.closest?.(".epizode, #items div, #items span, #items a, button, a");
        const ep = extractEpisodeText(target);
        if (ep) {
            report(ep);
        } else {
            setTimeout(() => report(), 200);
        }
    }, true);

    if (typeof MutationObserver === "function" && document.body) {
        let scheduled = false;
        const observer = new MutationObserver(() => {
            if (scheduled) return;
            scheduled = true;
            setTimeout(() => {
                scheduled = false;
                report();
            }, 250);
        });
        observer.observe(document.body, {
            childList: true,
            subtree: true,
            attributes: true,
            attributeFilter: ["src", "href", "download", "class", "style"],
        });
    }

    report();
    setTimeout(() => report(), 800);
    setTimeout(() => report(), 2000);
})();
