use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

pub fn video(path: &Path) -> bool {
    let extension = path.extension().and_then(|value| value.to_str());
    extension.is_some_and(|extension| {
        ["mkv", "mp4", "avi", "mov", "webm", "m4v", "ts", "mpg"]
            .iter()
            .any(|value| extension.eq_ignore_ascii_case(value))
    })
}

pub fn is_media_or_subtitle(path: &Path) -> bool {
    video(path) || subtitle_stem(path).is_some()
}

fn format_season_number(n: u32) -> Option<String> {
    (1..=99).contains(&n).then(|| format!("{n:02}"))
}

fn natural_season(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let ordinals: &[(&str, u32)] = &[
        ("первый", 1),
        ("1й", 1),
        ("1st", 1),
        ("второй", 2),
        ("2й", 2),
        ("2nd", 2),
        ("третий", 3),
        ("3й", 3),
        ("3rd", 3),
        ("четвертый", 4),
        ("четвёртый", 4),
        ("4й", 4),
        ("4th", 4),
        ("пятый", 5),
        ("5й", 5),
        ("5th", 5),
        ("шестой", 6),
        ("6й", 6),
        ("6th", 6),
        ("седьмой", 7),
        ("7й", 7),
        ("7th", 7),
        ("восьмой", 8),
        ("8й", 8),
        ("8th", 8),
        ("девятый", 9),
        ("9й", 9),
        ("9th", 9),
        ("десятый", 10),
        ("10й", 10),
        ("10th", 10),
    ];
    for (idx, &token) in tokens.iter().enumerate() {
        if token == "сезон" || token == "season" {
            if idx > 0 {
                let prev = tokens[idx - 1];
                if let Ok(n) = prev.parse::<u32>() {
                    if let Some(formatted) = format_season_number(n) {
                        return Some(formatted);
                    }
                }
                if let Some(&(_, n)) = ordinals.iter().find(|&&(word, _)| word == prev) {
                    return format_season_number(n);
                }
                if idx >= 2 && matches!(prev, "й" | "st" | "nd" | "rd" | "th") {
                    if let Ok(n) = tokens[idx - 2].parse::<u32>() {
                        if let Some(formatted) = format_season_number(n) {
                            return Some(formatted);
                        }
                    }
                }
            }
            if let Some(next) = tokens.get(idx + 1) {
                let next_is_episode = tokens
                    .get(idx + 2)
                    .is_some_and(|after| matches!(*after, "серия" | "серии" | "эпизод"));
                if !next_is_episode {
                    if let Ok(n) = next.parse::<u32>() {
                        if let Some(formatted) = format_season_number(n) {
                            return Some(formatted);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn season(path: &Path) -> Option<String> {
    let name = path.file_stem()?.to_str()?;
    let bytes = name.as_bytes();
    for i in 0..bytes.len() {
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        if bytes[i].eq_ignore_ascii_case(&b's') {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() && j - (i + 1) < 2 {
                j += 1;
            }
            let s_len = j - (i + 1);
            if s_len == 0 || j >= bytes.len() || !bytes[j].eq_ignore_ascii_case(&b'e') {
                continue;
            }
            let e_start = j + 1;
            let mut k = e_start;
            while k < bytes.len() && bytes[k].is_ascii_digit() {
                k += 1;
            }
            if k > e_start && (k == bytes.len() || !bytes[k].is_ascii_alphanumeric()) {
                let raw = &name[i + 1..j];
                return Some(if raw.len() == 1 {
                    format!("0{raw}")
                } else {
                    raw.to_owned()
                });
            }
        }
        if bytes[i].is_ascii_digit() {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() && j - i < 2 {
                j += 1;
            }
            if j < bytes.len() && bytes[j].eq_ignore_ascii_case(&b'x') {
                let e_start = j + 1;
                let mut k = e_start;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                if k - e_start >= 2 && (k == bytes.len() || !bytes[k].is_ascii_alphanumeric()) {
                    let raw = &name[i..j];
                    return Some(if raw.len() == 1 {
                        format!("0{raw}")
                    } else {
                        raw.to_owned()
                    });
                }
            }
        }
    }
    natural_season(name)
}

fn subtitle_stem(path: &Path) -> Option<String> {
    let extensions = ["srt", "ass", "ssa", "vtt", "sub", "idx", "sup"];
    let extension = path.extension()?.to_str()?;
    let path = if ["part", "crdownload", "partial", "tmp", "download", "aria2"]
        .iter()
        .any(|value| extension.eq_ignore_ascii_case(value))
    {
        Path::new(path.file_stem()?)
    } else {
        path
    };
    let extension = path.extension()?.to_str()?;
    if !extensions
        .iter()
        .any(|value| extension.eq_ignore_ascii_case(value))
    {
        return None;
    }
    Some(path.file_stem()?.to_str()?.to_lowercase())
}

fn subtitle_suffix(value: &str) -> bool {
    [
        "ru",
        "ru-ru",
        "rus",
        "en",
        "en-us",
        "en-gb",
        "eng",
        "ja",
        "jpn",
        "uk",
        "ukr",
        "zh",
        "zh-hans",
        "zh-hant",
        "zho",
        "chi",
        "ko",
        "kor",
        "es",
        "spa",
        "de",
        "deu",
        "fr",
        "fra",
        "it",
        "ita",
        "pt",
        "por",
        "pt-br",
        "pl",
        "pol",
        "tr",
        "tur",
        "cc",
        "full",
        "dub",
        "forced",
        "default",
        "sdh",
        "signs",
        "songs",
        "commentary",
    ]
    .contains(&value)
}

#[derive(Default)]
pub struct Subtitles {
    pub files: HashMap<PathBuf, Vec<PathBuf>>,
    pub ambiguous: HashSet<PathBuf>,
}

pub fn subtitles(paths: &[PathBuf]) -> Subtitles {
    let mut by_name = HashMap::<String, Vec<&PathBuf>>::new();
    for path in paths.iter().filter(|path| video(path)) {
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            by_name.entry(stem.to_lowercase()).or_default().push(path);
        }
    }
    let mut groups = Subtitles::default();
    for path in paths {
        let Some(stem) = subtitle_stem(path) else {
            continue;
        };
        let mut base = stem.as_str();
        loop {
            if let Some(videos) = by_name.get(base) {
                if videos.len() == 1 {
                    groups
                        .files
                        .entry(videos[0].clone())
                        .or_default()
                        .push(path.clone());
                } else {
                    groups
                        .ambiguous
                        .extend(videos.iter().map(|video| (*video).clone()));
                    groups.ambiguous.insert(path.clone());
                }
                break;
            }
            match base.rsplit_once('.') {
                Some((prefix, suffix)) if subtitle_suffix(suffix) => base = prefix,
                _ => break,
            }
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_episode_tokens_and_unambiguous_subtitle_names() {
        assert_eq!(
            season(Path::new("[Release] Название.S02E03.1080p.mkv")).as_deref(),
            Some("02")
        );
        assert_eq!(season(Path::new("Show.S1E2.mkv")).as_deref(), Some("01"));
        assert_eq!(season(Path::new("Show.2x05.mkv")).as_deref(), Some("02"));
        assert_eq!(
            season(Path::new("О моём перерождении в меч (второй сезон).mp4")).as_deref(),
            Some("02")
        );
        assert_eq!(
            season(Path::new("Аниме — 3-й сезон 5 серия.mp4")).as_deref(),
            Some("03")
        );
        assert_eq!(
            season(Path::new("Title Season 4 Episode 1.mkv")).as_deref(),
            Some("04")
        );
        assert_eq!(
            season(Path::new("Title — S02E06.mp4")).as_deref(),
            Some("02")
        );
        assert_eq!(
            season(Path::new("Вечная воля — 4 сезон 01 серия.mp4")).as_deref(),
            Some("04")
        );
        assert_eq!(season(Path::new("Show.S02E03abc.mkv")), None);
        assert_eq!(season(Path::new("DS02E03.png")), None);
        let paths = [
            "Title.mkv",
            "Title.ru.ass",
            "Title.en.forced.srt.part",
            "Title.ru.mp4",
            "Titlex.srt",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
        let groups = subtitles(&paths);
        assert_eq!(
            groups.files[Path::new("Title.mkv")],
            [PathBuf::from("Title.en.forced.srt.part")]
        );
        assert_eq!(
            groups.files[Path::new("Title.ru.mp4")],
            [PathBuf::from("Title.ru.ass")]
        );
    }
}
