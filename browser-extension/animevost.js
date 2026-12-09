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

    function detectActiveEpisode() {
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
        const episode = explicitEpisode || detectActiveEpisode();
        if (!title && !episode) return;
        const signature = `${title}\0${episode}`;
        if (signature === lastSent) return;
        lastSent = signature;
        try {
            api.runtime.sendMessage({
                type: "page_meta",
                url: location.href,
                title,
                episode,
            });
        } catch {}
    }

    document.addEventListener("click", event => {
        const target = event.target?.closest?.(".epizode, #items div, #items span, #items a, button, a");
        const ep = extractEpisodeText(target);
        if (ep) {
            report(ep);
        } else {
            setTimeout(() => report(), 150);
        }
    }, true);

    report();
    setTimeout(() => report(), 800);
})();
