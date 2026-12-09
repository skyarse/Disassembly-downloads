(() => {
    const api = globalThis.browser ?? globalThis.chrome;
    if (!api?.runtime?.sendMessage) return;

    function cleanTitle(raw) {
        return String(raw || "")
            .replace(/\s*\[\d+\s*[-–—]\s*\d+\s*из\s*\d+\+?\].*$/i, "")
            .replace(/\s*\[\d+\s*из\s*\d+\+?\].*$/i, "")
            .replace(/\s*[-|—–]\s*смотреть\s+онлайн.*$/i, "")
            .replace(/\s*[-|—–]\s*animevost.*$/i, "")
            .replace(/\s+/g, " ")
            .trim();
    }

    function extractTitle() {
        const heading = document.querySelector(".shortstoryHead h1, h1");
        const raw = heading?.textContent || document.title || "";
        const cleaned = cleanTitle(raw);
        if (!cleaned) return "";
        const slash = cleaned.indexOf(" / ");
        return slash > 2 ? cleaned.slice(0, slash).trim() : cleaned;
    }

    function extractEpisodeText(element) {
        if (!element) return "";
        const text = String(element.textContent || "").replace(/\s+/g, " ").trim();
        if (!text || text.length > 48) return "";
        if (/(?:\b\d+\s*(?:серия|серии|эпизод|ova|ова|спешл|special|фильм)\b|\b(?:серия|эпизод|ova|ова|спешл|special)\s*\d+\b)/i.test(text)) {
            return text;
        }
        return "";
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
                const match = src.match(/\b(\d{5,})\b/);
                if (match) {
                    add(match[1], label);
                    break;
                }
            }
        }

        const scriptPattern = /["']([^"']{1,48})["']\s*:\s*["'](\d{5,})["']/g;
        for (const script of document.querySelectorAll("script:not([src])")) {
            const text = script.textContent || "";
            if (!text.includes("серия") && !text.includes("OVA") && !text.includes("спешл")) {
                continue;
            }
            let match;
            while ((match = scriptPattern.exec(text)) !== null) {
                const label = match[1].replace(/\s+/g, " ").trim();
                if (/(?:\b\d+\s*(?:серия|серии|эпизод|ova|ова|спешл|special|фильм)\b|\b(?:серия|эпизод|ova|ова|спешл|special)\s*\d+\b)/i.test(label)) {
                    add(match[2], label);
                }
            }
        }
        return map;
    }

    function detectActiveEpisode(episodesById) {
        for (const frame of document.querySelectorAll("iframe[src]")) {
            const src = frame.getAttribute("src") || "";
            const match = src.match(/[?&]play=(\d{5,})\b/);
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
        const buttons = [...document.querySelectorAll("#items div, #items span, #items a, .epizode")];
        if (buttons.length >= 2) {
            const styles = buttons.map(el => ({
                el,
                ep: extractEpisodeText(el),
                bg: globalThis.getComputedStyle ? getComputedStyle(el).backgroundColor : "",
            })).filter(item => item.ep);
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

    let lastSent = "";
    function report(explicitEpisode = "") {
        const title = extractTitle();
        const episodesById = collectEpisodesById();
        const episode = explicitEpisode || detectActiveEpisode(episodesById);
        if (!title && !episode && !Object.keys(episodesById).length) return;
        const signature = JSON.stringify([title, episode, episodesById]);
        if (signature === lastSent) return;
        lastSent = signature;
        try {
            api.runtime.sendMessage({
                type: "page_meta",
                url: location.href,
                title,
                episode,
                episodesById,
            });
        } catch {}
    }

    document.addEventListener("click", event => {
        const target = event.target?.closest?.(".epizode, #items div, #items span, #items a, button, a");
        const ep = extractEpisodeText(target);
        if (ep) {
            report(ep);
        } else {
            setTimeout(() => report(), 200);
        }
    }, true);

    report();
    setTimeout(() => report(), 800);
    setTimeout(() => report(), 2000);
})();
