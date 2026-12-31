use crate::audio::{channel_names, codec_display, strip_codec_marker};

pub const AUDIO_PLACEHOLDERS: &[&str] = &[
    "format",
    "channels",
    "codec",
    "codec_channels",
    "flags",
    "title",
];
pub const SUBTITLE_PLACEHOLDERS: &[&str] = &["format", "flags", "title"];
pub const DEFAULT_AUDIO: &str = "{format} {channels} ({codec} {codec_channels}, {flags})";
pub const DEFAULT_SUBTITLES: &str = "{format} ({flags})";

pub const AUDIO_FORMATS: &[&str] = &[
    "Dolby Digital",
    "Dolby Digital Plus",
    "Dolby Digital Plus Atmos",
    "Dolby TrueHD",
    "Dolby TrueHD Atmos",
    "DTS",
    "DTS-ES",
    "DTS 96/24",
    "DTS-HD High Resolution",
    "DTS-HD Master Audio",
    "DTS:X",
    "DTS:X IMAX",
    "DTS Express",
    "AAC",
    "HE-AAC",
    "HE-AACv2",
    "xHE-AAC",
    "FLAC",
    "Opus",
    "MP3",
    "MP2",
    "Vorbis",
    "ALAC",
    "WavPack",
    "PCM",
];

/// ffprobe's and avet's own short names, which earlier encodes left in titles, and common release ones.
const FORMAT_ALIASES: &[(&str, &str)] = &[
    ("AC3", "Dolby Digital"),
    ("AC-3", "Dolby Digital"),
    ("DD", "Dolby Digital"),
    ("E-AC-3", "Dolby Digital Plus"),
    ("EAC3", "Dolby Digital Plus"),
    ("DD+", "Dolby Digital Plus"),
    ("DDP", "Dolby Digital Plus"),
    ("E-AC-3 Atmos", "Dolby Digital Plus Atmos"),
    ("DD+ Atmos", "Dolby Digital Plus Atmos"),
    ("DDP Atmos", "Dolby Digital Plus Atmos"),
    ("TrueHD", "Dolby TrueHD"),
    ("TrueHD Atmos", "Dolby TrueHD Atmos"),
    ("DTS-HD HRA", "DTS-HD High Resolution"),
    ("DTS-HD MA", "DTS-HD Master Audio"),
    ("DTS-HD MA + DTS:X", "DTS:X"),
    ("DTS-HD MA + DTS:X IMAX", "DTS:X IMAX"),
    ("LPCM", "PCM"),
];

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Audio,
    Subtitles,
}

#[derive(Clone, Copy, Default)]
pub struct Disposition {
    pub forced: bool,
    pub hearing_impaired: bool,
    pub comment: bool,
    pub visual_impaired: bool,
}

enum Token<'t> {
    Char(char),
    Placeholder(&'t str),
}

fn parse<'t>(template: &'t str, known: &[&str]) -> Result<Vec<Token<'t>>, String> {
    let mut tokens = Vec::new();
    let mut rest = template;
    while let Some(c) = rest.chars().next() {
        match c {
            '{' => {
                let end = rest
                    .find('}')
                    .ok_or_else(|| "has a \"{\" without a closing \"}\"".to_string())?;
                let name = &rest[1..end];
                if !known.contains(&name) {
                    let list: Vec<String> = known.iter().map(|k| format!("{{{k}}}")).collect();
                    return Err(format!(
                        "has an unknown placeholder {{{name}}}; it takes {}",
                        list.join(", ")
                    ));
                }
                tokens.push(Token::Placeholder(name));
                rest = &rest[end + 1..];
            }
            '}' => return Err("has a \"}\" without an opening \"{\"".into()),
            c => {
                tokens.push(Token::Char(c));
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    Ok(tokens)
}

pub fn check(template: &str, known: &[&str]) -> Result<(), String> {
    parse(template, known).map(|_| ())
}

enum Node {
    Text(char),
    Separator,
    Group(Vec<Node>),
}

pub fn expand(template: &str, values: &[(&str, &str)]) -> String {
    let known: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
    let Ok(tokens) = parse(template, &known) else {
        return tidy(template);
    };
    let mut stack: Vec<Vec<Node>> = vec![Vec::new()];
    for token in tokens {
        match token {
            Token::Char('(') => stack.push(Vec::new()),
            Token::Char(')') if stack.len() > 1 => {
                let group = stack.pop().unwrap_or_default();
                stack.last_mut().unwrap().push(Node::Group(group));
            }
            Token::Char(',') if stack.len() > 1 => stack.last_mut().unwrap().push(Node::Separator),
            Token::Char(c) => stack.last_mut().unwrap().push(Node::Text(c)),
            Token::Placeholder(name) => {
                let value = values.iter().find(|(n, _)| *n == name).map_or("", |v| v.1);
                stack
                    .last_mut()
                    .unwrap()
                    .extend(value.chars().map(Node::Text));
            }
        }
    }
    while stack.len() > 1 {
        let open = stack.pop().unwrap_or_default();
        let parent = stack.last_mut().unwrap();
        parent.push(Node::Text('('));
        parent.extend(open.into_iter().map(|n| match n {
            Node::Separator => Node::Text(','),
            n => n,
        }));
    }
    let top = &stack[0];
    let text = tidy(&render(top));
    let only_groups = top
        .iter()
        .all(|n| matches!(n, Node::Group(_) | Node::Text(' ')));
    let filled = top
        .iter()
        .filter(|n| matches!(n, Node::Group(_)) && !render(std::slice::from_ref(n)).is_empty())
        .count();
    match text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        Some(inner) if only_groups && filled == 1 => inner.to_string(),
        _ => text,
    }
}

fn render(nodes: &[Node]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            Node::Text(c) => out.push(*c),
            Node::Separator => out.push(','),
            Node::Group(inner) => {
                let items: Vec<String> = inner
                    .split(|n| matches!(n, Node::Separator))
                    .map(|item| tidy(&render(item)))
                    .filter(|item| !item.chars().all(|c| c == ' ' || c == ','))
                    .collect();
                if items.is_empty() {
                    out.truncate(out.trim_end_matches(' ').len());
                } else {
                    out.push('(');
                    out.push_str(&items.join(", "));
                    out.push(')');
                }
            }
        }
    }
    out
}

fn tidy(text: &str) -> String {
    text.split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn audio_format(codec: &str, profile: Option<&str>) -> String {
    let profile = profile.unwrap_or_default();
    let atmos = profile.contains("Atmos");
    match codec {
        "ac3" => "Dolby Digital",
        "eac3" if atmos => "Dolby Digital Plus Atmos",
        "eac3" => "Dolby Digital Plus",
        "truehd" if atmos => "Dolby TrueHD Atmos",
        "truehd" => "Dolby TrueHD",
        "dts" => match profile {
            "DTS-ES" => "DTS-ES",
            "DTS 96/24" => "DTS 96/24",
            "DTS-HD HRA" => "DTS-HD High Resolution",
            "DTS-HD MA" => "DTS-HD Master Audio",
            "DTS-HD MA + DTS:X" => "DTS:X",
            "DTS-HD MA + DTS:X IMAX" => "DTS:X IMAX",
            "DTS Express" => "DTS Express",
            _ => "DTS",
        },
        "aac" => match profile {
            "HE-AAC" => "HE-AAC",
            "HE-AACv2" => "HE-AACv2",
            "xHE-AAC" => "xHE-AAC",
            _ => "AAC",
        },
        "flac" => "FLAC",
        "opus" => "Opus",
        "mp3" => "MP3",
        "mp2" => "MP2",
        "vorbis" => "Vorbis",
        "alac" => "ALAC",
        "wavpack" => "WavPack",
        c if c.starts_with("pcm_") => "PCM",
        other => return other.to_uppercase(),
    }
    .to_string()
}

/// By the codec written: avet converts MP4 text to SRT.
pub fn subtitle_format(codec: &str) -> String {
    match codec {
        "subrip" | "srt" | "text" | "mov_text" => "SRT",
        "ass" => "ASS",
        "ssa" => "SSA",
        "hdmv_pgs_subtitle" => "PGS",
        "dvd_subtitle" => "VobSub",
        "dvb_subtitle" => "DVB",
        "webvtt" => "WebVTT",
        "hdmv_text_subtitle" => "TextST",
        other => return other.to_uppercase(),
    }
    .to_string()
}

fn numeric(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() > 1
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn is_channels(text: &str) -> bool {
    numeric(text)
        || text
            .strip_suffix(" channels")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub fn channels(layout: Option<&str>, count: Option<u32>) -> String {
    if let Some(layout) = layout.map(str::trim).filter(|l| !l.is_empty()) {
        let base = layout.split_once('(').map_or(layout, |(base, _)| base);
        if numeric(base) {
            return base.to_string();
        }
        match base {
            "mono" => return "1.0".into(),
            "stereo" | "downmix" | "binaural" => return "2.0".into(),
            "quad" => return "4.0".into(),
            _ => {}
        }
        if let Some(names) = channel_names(layout) {
            let lfe = names.iter().filter(|n| n.starts_with("LFE")).count();
            let top = names.iter().filter(|n| n.starts_with('T')).count();
            let main = names.len() - lfe - top;
            return if top > 0 {
                format!("{main}.{lfe}.{top}")
            } else {
                format!("{main}.{lfe}")
            };
        }
    }
    match count {
        Some(1) => "1.0".into(),
        Some(2) => "2.0".into(),
        Some(n) if n > 2 => format!("{n} channels"),
        _ => String::new(),
    }
}

const FLAG_WORDS: &[(&str, &str)] = &[
    ("forced", "Forced"),
    ("sdh", "SDH"),
    ("cc", "SDH"),
    ("commentary", COMMENTARY),
    ("commentaries", COMMENTARY),
    ("kommentar", COMMENTARY),
    ("kommentare", COMMENTARY),
    ("audiokommentar", COMMENTARY),
    ("audiokommentare", COMMENTARY),
    ("kommentarspur", COMMENTARY),
    ("audiokommentarspur", COMMENTARY),
    ("regiekommentar", COMMENTARY),
    ("commentaire", COMMENTARY),
    ("commentaires", COMMENTARY),
    ("comentario", COMMENTARY),
    ("comentarios", COMMENTARY),
    ("commento", COMMENTARY),
    ("commenti", COMMENTARY),
    ("description", AUDIO_DESCRIPTION),
    ("descriptive", AUDIO_DESCRIPTION),
    ("deskription", AUDIO_DESCRIPTION),
    ("descripción", AUDIO_DESCRIPTION),
    ("descripcion", AUDIO_DESCRIPTION),
    ("descrizione", AUDIO_DESCRIPTION),
    ("audiodescription", AUDIO_DESCRIPTION),
    ("audiodeskription", AUDIO_DESCRIPTION),
    ("audiodescripción", AUDIO_DESCRIPTION),
    ("audiodescripcion", AUDIO_DESCRIPTION),
    ("audiodescrizione", AUDIO_DESCRIPTION),
];

pub const COMMENTARY: &str = "Commentary";
pub const AUDIO_DESCRIPTION: &str = "Audio Description";

/// Each with the number of words it reaches: "no director's commentary", but not "Sin City Commentary".
const NEGATIONS: &[(&str, usize)] = &[
    ("non", 1),
    ("sin", 1),
    ("no", 3),
    ("not", 3),
    ("without", 3),
    ("ohne", 3),
    ("kein", 3),
    ("keine", 3),
    ("sans", 3),
    ("senza", 3),
];

pub fn flags(kind: Kind, disposition: Disposition, title: Option<&str>) -> String {
    flag_list(kind, disposition, title).join(", ")
}

pub fn flag_list(kind: Kind, disposition: Disposition, title: Option<&str>) -> Vec<&'static str> {
    let title = title.unwrap_or_default().to_lowercase();
    let parts: Vec<Vec<&str>> = title
        .split([',', ';', ':', '.', '|', '/', '(', ')', '[', ']', '{', '}'])
        .flat_map(|part| part.split(" - "))
        .map(|part| {
            part.split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect()
        })
        .collect();
    let flag_of = |w: &str| FLAG_WORDS.iter().find(|(word, _)| *word == w);
    let negated = |words: &[&str], i: usize| {
        words.get(i + 1) == Some(&"free")
            || words[..i]
                .iter()
                .rev()
                .take_while(|w| flag_of(w).is_none())
                .zip(1..)
                .any(|(w, away)| NEGATIONS.iter().any(|(n, reach)| n == w && away <= *reach))
    };
    let named = |flag: &str| {
        parts.iter().any(|words| {
            words
                .iter()
                .enumerate()
                .any(|(i, w)| flag_of(w).is_some_and(|(_, f)| *f == flag) && !negated(words, i))
        })
    };
    let audio = [
        (COMMENTARY, disposition.comment),
        (AUDIO_DESCRIPTION, disposition.visual_impaired),
    ];
    let subtitles = [
        ("Forced", disposition.forced),
        ("SDH", disposition.hearing_impaired),
        (COMMENTARY, disposition.comment),
    ];
    let candidates: &[(&'static str, bool)] = match kind {
        Kind::Audio => &audio,
        Kind::Subtitles => &subtitles,
    };
    candidates
        .iter()
        .filter(|(flag, set)| *set || named(flag))
        .map(|(flag, _)| *flag)
        .collect()
}

pub struct Track<'a> {
    pub kind: Kind,
    pub codec: &'a str,
    pub profile: Option<&'a str>,
    pub layout: Option<&'a str>,
    pub channels: Option<u32>,
    pub title: Option<&'a str>,
    pub disposition: Disposition,
}

fn boundary(c: Option<char>) -> bool {
    c.is_none_or(|c| c.is_whitespace() || "(),[]".contains(c))
}

fn known_format(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    let mut names: Vec<(&str, &'static str)> = AUDIO_FORMATS
        .iter()
        .map(|f| (*f, *f))
        .chain(FORMAT_ALIASES.iter().copied())
        .collect();
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    names.into_iter().find_map(|(name, format)| {
        let name = name.to_lowercase();
        lower
            .match_indices(&name)
            .any(|(at, _)| {
                boundary(lower[..at].chars().next_back())
                    && boundary(lower[at + name.len()..].chars().next())
            })
            .then_some(format)
    })
}

pub(crate) fn known_channels(text: &str) -> Option<String> {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || "(),[]".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().find_map(|(i, word)| {
        if numeric(word) {
            Some((*word).to_string())
        } else if word.bytes().all(|b| b.is_ascii_digit()) && words.get(i + 1) == Some(&"channels")
        {
            Some(format!("{word} channels"))
        } else {
            None
        }
    })
}

/// For `avet retitle`: "Opus" in the last parentheses of an Opus track's title marks an earlier encode, unless the rest names the track's own format and layout in other words than avet's.
pub fn retitle(template: &str, track: &Track) -> String {
    let title = track.title.map(str::trim).unwrap_or_default();
    let flags = flags(track.kind, track.disposition, track.title);
    if track.kind == Kind::Subtitles {
        return expand(
            template,
            &[
                ("format", &subtitle_format(track.codec)),
                ("flags", &flags),
                ("title", title),
            ],
        );
    }
    let own = codec_display(track.codec);
    let written = channels(track.layout, track.channels);
    let before = strip_codec_marker(title, own);
    let source = if before == title {
        None
    } else {
        known_format(&before)
    };
    let own_format = audio_format(track.codec, track.profile);
    let own_title = format!("{own_format} {written}");
    let own_from_template = expand(
        template,
        &[
            ("format", &own_format),
            ("channels", &written),
            ("codec", ""),
            ("codec_channels", ""),
            ("flags", &flags),
            ("title", ""),
        ],
    );
    let source = source.filter(|&format| {
        (format != own_format && own_format.strip_suffix(" Atmos") != Some(format))
            || known_channels(&before).is_some_and(|c| c != written)
            || before.split(" (").next() == Some(own_title.as_str())
            || before == own_from_template
    });
    let (format, channels, codec_channels, codec, title) = match source {
        Some(format) => {
            let channels = known_channels(&before).unwrap_or_else(|| written.clone());
            let codec_channels = if written == channels {
                String::new()
            } else {
                written
            };
            (
                format.to_string(),
                channels,
                codec_channels,
                own,
                before.as_str(),
            )
        }
        None => (
            audio_format(track.codec, track.profile),
            written,
            String::new(),
            "",
            title,
        ),
    };
    expand(
        template,
        &[
            ("format", &format),
            ("channels", &channels),
            ("codec", codec),
            ("codec_channels", &codec_channels),
            ("flags", &flags),
            ("title", title),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(template: &str, format: &str, channels: &str, codec: &str) -> String {
        expand(
            template,
            &[
                ("format", format),
                ("channels", channels),
                ("codec", codec),
                ("codec_channels", ""),
                ("flags", ""),
                ("title", ""),
            ],
        )
    }

    #[test]
    fn a_template_takes_only_its_own_placeholders_in_closed_braces() {
        for good in [
            DEFAULT_AUDIO,
            "{title} ({codec})",
            "",
            "Plain text, (with) parentheses",
            "{flags}{format}",
        ] {
            assert!(check(good, AUDIO_PLACEHOLDERS).is_ok(), "{good}");
        }
        assert!(check(DEFAULT_SUBTITLES, SUBTITLE_PLACEHOLDERS).is_ok());
        for bad in ["{form}", "{format", "format}", "{}", "{{format}}", "a } b"] {
            assert!(check(bad, AUDIO_PLACEHOLDERS).is_err(), "{bad}");
        }
        let err = check("{codec}", SUBTITLE_PLACEHOLDERS).unwrap_err();
        assert!(err.contains("{codec}") && err.contains("{flags}"), "{err}");
    }

    #[test]
    fn an_empty_group_goes_with_the_space_before_it() {
        assert_eq!(
            audio(DEFAULT_AUDIO, "Dolby Digital Plus", "5.1", ""),
            "Dolby Digital Plus 5.1"
        );
        assert_eq!(
            audio(DEFAULT_AUDIO, "Dolby Digital Plus", "5.1", "Opus"),
            "Dolby Digital Plus 5.1 (Opus)"
        );
        assert_eq!(audio(DEFAULT_AUDIO, "AAC", "", "Opus"), "AAC (Opus)");
        assert_eq!(audio(DEFAULT_AUDIO, "", "", ""), "");
        assert_eq!(audio("({codec}) {format}", "FLAC", "", ""), "FLAC");
        assert_eq!(audio("{format} ( , )", "FLAC", "", ""), "FLAC");
        let mixed = |codec_channels, flags| {
            expand(
                DEFAULT_AUDIO,
                &[
                    ("format", "Dolby TrueHD"),
                    ("channels", "7.1"),
                    ("codec", "E-AC-3"),
                    ("codec_channels", codec_channels),
                    ("flags", flags),
                    ("title", ""),
                ],
            )
        };
        assert_eq!(mixed("5.1", ""), "Dolby TrueHD 7.1 (E-AC-3 5.1)");
        assert_eq!(
            mixed("5.1", "Commentary"),
            "Dolby TrueHD 7.1 (E-AC-3 5.1, Commentary)"
        );
        assert_eq!(
            mixed("", "Commentary"),
            "Dolby TrueHD 7.1 (E-AC-3, Commentary)"
        );
    }

    #[test]
    fn a_group_left_on_its_own_loses_its_parentheses() {
        let title = |title: &str, codec: &str| {
            expand("{title} ({codec})", &[("title", title), ("codec", codec)])
        };
        assert_eq!(title("", "Opus"), "Opus");
        assert_eq!(title("English", "Opus"), "English (Opus)");
        assert_eq!(expand("({codec})", &[("codec", "Opus")]), "Opus");
        assert_eq!(
            expand("({a}) ({b})", &[("a", "x"), ("b", "y")]),
            "(x) (y)",
            "two groups keep theirs"
        );
    }

    #[test]
    fn empty_items_of_a_comma_list_are_dropped() {
        let subtitle = |flags: &str| {
            expand(
                DEFAULT_SUBTITLES,
                &[("format", "SRT"), ("flags", flags), ("title", "")],
            )
        };
        assert_eq!(subtitle(""), "SRT");
        assert_eq!(subtitle("Forced"), "SRT (Forced)");
        assert_eq!(subtitle("Forced, SDH"), "SRT (Forced, SDH)");
        let list = |codec: &str, flags: &str| {
            expand(
                "{format} ({codec}, {flags})",
                &[("format", "AAC"), ("codec", codec), ("flags", flags)],
            )
        };
        assert_eq!(list("", "Commentary"), "AAC (Commentary)");
        assert_eq!(list("Opus", ""), "AAC (Opus)");
        assert_eq!(list("", ""), "AAC");
        assert_eq!(list("Opus", "Commentary"), "AAC (Opus, Commentary)");
    }

    #[test]
    fn parentheses_and_commas_in_a_value_are_text() {
        let expanded = expand(
            "{title} ({codec})",
            &[("title", "Director (2001), cut"), ("codec", "")],
        );
        assert_eq!(expanded, "Director (2001), cut");
        let expanded = expand("{title}", &[("title", "()")]);
        assert_eq!(expanded, "()");
        assert_eq!(
            expand("a ((b) ({x}))", &[("x", "")]),
            "a ((b))",
            "an inner group is resolved first"
        );
        assert_eq!(expand("a (b", &[]), "a (b");
        assert_eq!(expand("a ) b", &[]), "a ) b");
        assert_eq!(expand("  a    b  ", &[]), "a b");
    }

    #[test]
    fn the_audio_format_comes_from_codec_and_profile() {
        for (codec, profile, format) in [
            ("ac3", None, "Dolby Digital"),
            ("eac3", None, "Dolby Digital Plus"),
            (
                "eac3",
                Some("Dolby Digital Plus + Dolby Atmos"),
                "Dolby Digital Plus Atmos",
            ),
            ("truehd", None, "Dolby TrueHD"),
            (
                "truehd",
                Some("Dolby TrueHD + Dolby Atmos"),
                "Dolby TrueHD Atmos",
            ),
            ("dts", Some("DTS"), "DTS"),
            ("dts", None, "DTS"),
            ("dts", Some("DTS-ES"), "DTS-ES"),
            ("dts", Some("DTS 96/24"), "DTS 96/24"),
            ("dts", Some("DTS-HD HRA"), "DTS-HD High Resolution"),
            ("dts", Some("DTS-HD MA"), "DTS-HD Master Audio"),
            ("dts", Some("DTS-HD MA + DTS:X"), "DTS:X"),
            ("dts", Some("DTS-HD MA + DTS:X IMAX"), "DTS:X IMAX"),
            ("dts", Some("DTS Express"), "DTS Express"),
            ("aac", Some("LC"), "AAC"),
            ("aac", Some("HE-AAC"), "HE-AAC"),
            ("aac", Some("HE-AACv2"), "HE-AACv2"),
            ("flac", None, "FLAC"),
            ("opus", None, "Opus"),
            ("mp3", None, "MP3"),
            ("mp2", None, "MP2"),
            ("vorbis", None, "Vorbis"),
            ("alac", None, "ALAC"),
            ("wavpack", None, "WavPack"),
            ("pcm_s24le", None, "PCM"),
            ("pcm_bluray", None, "PCM"),
            ("ape", None, "APE"),
        ] {
            assert_eq!(audio_format(codec, profile), format, "{codec} {profile:?}");
            assert!(
                codec == "ape" || AUDIO_FORMATS.contains(&format),
                "{format} is missing from AUDIO_FORMATS"
            );
        }
    }

    #[test]
    fn the_subtitle_format_is_the_one_written() {
        for (codec, format) in [
            ("subrip", "SRT"),
            ("mov_text", "SRT"),
            ("ass", "ASS"),
            ("ssa", "SSA"),
            ("hdmv_pgs_subtitle", "PGS"),
            ("dvd_subtitle", "VobSub"),
            ("dvb_subtitle", "DVB"),
            ("webvtt", "WebVTT"),
            ("eia_608", "EIA_608"),
        ] {
            assert_eq!(subtitle_format(codec), format, "{codec}");
        }
    }

    #[test]
    fn channels_are_named_by_the_layout() {
        for (layout, count, name) in [
            (Some("mono"), Some(1), "1.0"),
            (Some("stereo"), Some(2), "2.0"),
            (Some("2.1"), Some(3), "2.1"),
            (Some("3.0"), Some(3), "3.0"),
            (Some("3.0(back)"), Some(3), "3.0"),
            (Some("4.0"), Some(4), "4.0"),
            (Some("quad"), Some(4), "4.0"),
            (Some("quad(side)"), Some(4), "4.0"),
            (Some("4.1"), Some(5), "4.1"),
            (Some("5.0"), Some(5), "5.0"),
            (Some("5.0(side)"), Some(5), "5.0"),
            (Some("5.1"), Some(6), "5.1"),
            (Some("5.1(side)"), Some(6), "5.1"),
            (Some("6.1"), Some(7), "6.1"),
            (Some("7.1"), Some(8), "7.1"),
            (Some("7.1(wide)"), Some(8), "7.1"),
            (Some("7.1(wide-side)"), Some(8), "7.1"),
            (Some("7.1.4"), Some(12), "7.1.4"),
            (Some("5.1.6"), Some(12), "5.1.6"),
            (Some("22.2"), Some(24), "22.2"),
            (Some("hexagonal"), Some(6), "6.0"),
            (Some("octagonal"), Some(8), "8.0"),
            (Some("cube"), Some(8), "4.0.4"),
            (Some("downmix"), Some(2), "2.0"),
            (Some("6 channels (FL+FR+FC+LFE+SL+SR)"), Some(6), "5.1"),
            (Some("6 channels"), Some(6), "6 channels"),
            (None, Some(1), "1.0"),
            (None, Some(2), "2.0"),
            (None, Some(6), "6 channels"),
            (Some(""), None, ""),
            (None, None, ""),
        ] {
            assert_eq!(channels(layout, count), name, "{layout:?} {count:?}");
        }
    }

    #[test]
    fn flags_come_in_a_fixed_order_from_dispositions_and_title_words() {
        let all = Disposition {
            forced: true,
            hearing_impaired: true,
            comment: true,
            visual_impaired: true,
        };
        assert_eq!(flags(Kind::Subtitles, all, None), "Forced, SDH, Commentary");
        assert_eq!(
            flags(Kind::Audio, all, None),
            "Commentary, Audio Description"
        );
        let none = Disposition::default();
        assert_eq!(flags(Kind::Subtitles, none, Some("English")), "");
        assert_eq!(
            flags(Kind::Subtitles, none, Some("English (SDH) forced")),
            "Forced, SDH"
        );
        assert_eq!(flags(Kind::Subtitles, none, Some("English [CC]")), "SDH");
        assert_eq!(
            flags(Kind::Audio, none, Some("Director's Commentary")),
            "Commentary"
        );
        assert_eq!(
            flags(Kind::Audio, none, Some("Descriptive Audio")),
            "Audio Description"
        );
        assert_eq!(flags(Kind::Audio, none, Some("Forced")), "");
        assert_eq!(flags(Kind::Subtitles, none, Some("Unforced")), "");
        for title in [
            "Audiokommentar mit dem Regisseur",
            "Commentaire du réalisateur",
            "Comentarios del director",
            "Commento del regista",
        ] {
            assert_eq!(flags(Kind::Audio, none, Some(title)), "Commentary");
        }
        for title in [
            "Deutsch (Audiodeskription)",
            "Audiodescripción",
            "Audio-Deskription",
            "Audio descripción",
            "Audio descrizione",
        ] {
            assert_eq!(flags(Kind::Audio, none, Some(title)), "Audio Description");
        }
        for title in [
            "Sin City - Commentary with Robert Rodriguez",
            "Sin City (Commentary)",
            "Sin City Commentary",
            "Track No. 2 - Commentary",
            "English, no music, commentary",
            "Non-English Commentary",
            "Unrated, sin censura, comentarios del director",
        ] {
            assert_eq!(flags(Kind::Audio, none, Some(title)), "Commentary");
        }
        for title in ["English (non-forced) SDH", "English Non-Forced, CC"] {
            assert_eq!(flags(Kind::Subtitles, none, Some(title)), "SDH");
        }
        for title in [
            "Deutsch ohne Kommentar",
            "English (no director's commentary)",
            "Without the commentary",
            "Commentary-free",
            "Film ohne den Kommentar",
        ] {
            assert_eq!(flags(Kind::Audio, none, Some(title)), "", "{title}");
        }
    }

    #[test]
    fn a_flag_word_after_non_no_or_not_is_no_flag() {
        let none = Disposition::default();
        assert_eq!(
            flags(Kind::Subtitles, none, Some("English (Non-Forced)")),
            ""
        );
        assert_eq!(flags(Kind::Subtitles, none, Some("English (no SDH)")), "");
        assert_eq!(flags(Kind::Subtitles, none, Some("Not forced")), "");
        assert_eq!(
            flags(Kind::Subtitles, none, Some("Forced, not SDH")),
            "Forced"
        );
    }

    fn opus(title: &str) -> String {
        retitle(
            DEFAULT_AUDIO,
            &Track {
                kind: Kind::Audio,
                codec: "opus",
                profile: None,
                layout: Some("5.1"),
                channels: Some(6),
                title: Some(title),
                disposition: Disposition::default(),
            },
        )
    }

    #[test]
    fn retitle_reads_an_earlier_encode_from_the_codec_at_the_end_of_the_title() {
        assert_eq!(opus("Opus"), "Opus 5.1");
        assert_eq!(opus("English"), "Opus 5.1");
        assert_eq!(opus("English (Opus)"), "Opus 5.1");
        assert_eq!(opus("(Opus)"), "Opus 5.1");
        assert_eq!(
            opus("Dolby Digital Plus 5.1 (Opus)"),
            "Dolby Digital Plus 5.1 (Opus)"
        );
        assert_eq!(
            opus("Deutsch Dolby Digital 5.1 (Opus)"),
            "Dolby Digital 5.1 (Opus)"
        );
        assert_eq!(
            opus("DTS-HD Master Audio 7.1 (Opus)"),
            "DTS-HD Master Audio 7.1 (Opus 5.1)",
            "the source layout from the title, the one written from the track"
        );
        assert_eq!(
            opus("DTS-HD Master Audio 7.1 (Opus 5.1)"),
            "DTS-HD Master Audio 7.1 (Opus 5.1)"
        );
        assert_eq!(
            opus("PCM 12 channels (Opus 5.1)"),
            "PCM 12 channels (Opus 5.1)"
        );
        assert_eq!(opus("DTS:X IMAX (Opus)"), "DTS:X IMAX 5.1 (Opus)");
        for (title, retitled) in [
            ("GER - AC3 (Opus)", "Dolby Digital 5.1 (Opus)"),
            ("Deutsch DD 5.1 (Opus)", "Dolby Digital 5.1 (Opus)"),
            ("E-AC-3 5.1 (Opus)", "Dolby Digital Plus 5.1 (Opus)"),
            ("EAC3 (Opus)", "Dolby Digital Plus 5.1 (Opus)"),
            ("German DD+ 5.1 (Opus)", "Dolby Digital Plus 5.1 (Opus)"),
            (
                "DDP Atmos 5.1 (Opus)",
                "Dolby Digital Plus Atmos 5.1 (Opus)",
            ),
            ("TrueHD 7.1 (Opus)", "Dolby TrueHD 7.1 (Opus 5.1)"),
            (
                "TrueHD Atmos 7.1 (Opus)",
                "Dolby TrueHD Atmos 7.1 (Opus 5.1)",
            ),
            (
                "DTS-HD HRA 7.1 (Opus)",
                "DTS-HD High Resolution 7.1 (Opus 5.1)",
            ),
            (
                "DTS-HD High Resolution Audio 7.1 (Opus)",
                "DTS-HD High Resolution 7.1 (Opus 5.1)",
            ),
            ("DTS-HD MA 7.1 (Opus)", "DTS-HD Master Audio 7.1 (Opus 5.1)"),
            ("DTS-HD MA + DTS:X 7.1 (Opus)", "DTS:X 7.1 (Opus 5.1)"),
            ("Dolby Digital EX 5.1 (Opus)", "Dolby Digital 5.1 (Opus)"),
            ("LPCM 2.0 (Opus)", "PCM 2.0 (Opus 5.1)"),
        ] {
            assert_eq!(opus(title), retitled, "{title}");
        }
        assert_eq!(opus("DTS-HD 5.1 (Opus)"), "Opus 5.1");
        assert_eq!(opus("ADD (Opus)"), "Opus 5.1");
        assert_eq!(opus("Dolby Digital Plus 5.1 (AAC)"), "Opus 5.1");
        assert_eq!(opus("Dolby Digital Plus 5.1 (opus)"), "Opus 5.1");
        assert_eq!(
            retitle(
                "{title} ({codec})",
                &Track {
                    kind: Kind::Audio,
                    codec: "opus",
                    profile: None,
                    layout: Some("5.1"),
                    channels: Some(6),
                    title: Some("English (Opus)"),
                    disposition: Disposition::default(),
                },
            ),
            "English (Opus)"
        );
    }

    #[test]
    fn a_flagged_track_keeps_its_source_format_when_retitled_again() {
        let commentary = |title| {
            retitle(
                DEFAULT_AUDIO,
                &Track {
                    kind: Kind::Audio,
                    codec: "opus",
                    profile: None,
                    layout: Some("5.1"),
                    channels: Some(6),
                    title: Some(title),
                    disposition: Disposition {
                        comment: true,
                        ..Default::default()
                    },
                },
            )
        };
        let first = commentary("Deutsch DD 5.1 (Opus)");
        assert_eq!(first, "Dolby Digital 5.1 (Opus, Commentary)");
        assert_eq!(commentary(&first), first);
        let mixed = commentary("Deutsch TrueHD 7.1 (Opus)");
        assert_eq!(mixed, "Dolby TrueHD 7.1 (Opus 5.1, Commentary)");
        assert_eq!(commentary(&mixed), mixed);
        assert_eq!(
            opus("Dolby Digital 5.1 (Commentary, Opus)"),
            "Dolby Digital 5.1 (Opus, Commentary)"
        );
        assert_eq!(opus("English Commentary (Opus)"), "Opus 5.1 (Commentary)");
    }

    #[test]
    fn a_codec_in_the_title_that_gives_the_track_s_own_format_and_layout_is_a_release_name() {
        let track = |codec, title| Track {
            kind: Kind::Audio,
            codec,
            profile: None,
            layout: Some("5.1(side)"),
            channels: Some(6),
            title: Some(title),
            disposition: Disposition::default(),
        };
        for (codec, title, retitled) in [
            (
                "ac3",
                "English Dolby Digital 5.1 (AC3)",
                "Dolby Digital 5.1",
            ),
            ("eac3", "Deutsch DD+ 5.1 (E-AC-3)", "Dolby Digital Plus 5.1"),
            ("eac3", "DD+ (E-AC-3)", "Dolby Digital Plus 5.1"),
            (
                "eac3",
                "Dolby Digital Plus 7.1 (E-AC-3 5.1)",
                "Dolby Digital Plus 7.1 (E-AC-3 5.1)",
            ),
            (
                "eac3",
                "Dolby TrueHD Atmos 7.1 (E-AC-3 5.1)",
                "Dolby TrueHD Atmos 7.1 (E-AC-3 5.1)",
            ),
            (
                "ac3",
                "Dolby Digital Plus 5.1 (AC3)",
                "Dolby Digital Plus 5.1 (AC3)",
            ),
        ] {
            assert_eq!(
                retitle(DEFAULT_AUDIO, &track(codec, title)),
                retitled,
                "{title}"
            );
        }
    }

    #[test]
    fn a_codec_in_the_title_of_an_atmos_track_that_names_its_format_without_atmos_is_a_release_name()
     {
        let track = Track {
            kind: Kind::Audio,
            codec: "eac3",
            profile: Some("Dolby Digital Plus + Dolby Atmos"),
            layout: Some("5.1(side)"),
            channels: Some(6),
            title: Some("English DD+ 5.1 (E-AC-3)"),
            disposition: Disposition::default(),
        };
        assert_eq!(
            retitle(DEFAULT_AUDIO, &track),
            "Dolby Digital Plus Atmos 5.1"
        );
    }

    #[test]
    fn a_track_avet_encoded_to_its_own_format_keeps_its_title_when_retitled() {
        let track = |codec, layout, channels, title, comment| Track {
            kind: Kind::Audio,
            codec,
            profile: None,
            layout: Some(layout),
            channels: Some(channels),
            title: Some(title),
            disposition: Disposition {
                comment,
                ..Default::default()
            },
        };
        for (codec, layout, channels, title, comment) in [
            ("flac", "stereo", 2, "FLAC 2.0 (FLAC)", false),
            ("opus", "stereo", 2, "Opus 2.0 (Opus)", false),
            (
                "eac3",
                "5.1(side)",
                6,
                "Dolby Digital Plus 5.1 (E-AC-3)",
                false,
            ),
            ("ac3", "5.1(side)", 6, "Dolby Digital 5.1 (AC3)", false),
            ("opus", "5.1", 6, "Opus 5.1 (Opus, Commentary)", true),
        ] {
            assert_eq!(
                retitle(
                    DEFAULT_AUDIO,
                    &track(codec, layout, channels, title, comment)
                ),
                title
            );
        }
    }

    #[test]
    fn retitle_names_a_copied_track_by_its_own_codec() {
        let track = |codec, profile, title| Track {
            kind: Kind::Audio,
            codec,
            profile,
            layout: Some("5.1(side)"),
            channels: Some(6),
            title,
            disposition: Disposition {
                comment: true,
                ..Default::default()
            },
        };
        assert_eq!(
            retitle(
                DEFAULT_AUDIO,
                &track("eac3", None, Some("Dolby Digital Plus 5.1"))
            ),
            "Dolby Digital Plus 5.1 (Commentary)"
        );
        assert_eq!(
            retitle(
                "{format} {channels} ({flags})",
                &track("dts", Some("DTS-HD MA"), None)
            ),
            "DTS-HD Master Audio 5.1 (Commentary)"
        );
        assert_eq!(
            retitle(
                "{format} {channels} ({codec} {codec_channels})",
                &track("ac3", None, Some("Dolby Digital (AC3 5.1)"))
            ),
            "Dolby Digital 5.1",
            "a release title names the layout it has, not an earlier encode"
        );
        let subtitle = Track {
            kind: Kind::Subtitles,
            codec: "subrip",
            profile: None,
            layout: None,
            channels: None,
            title: Some("English Forced"),
            disposition: Disposition {
                hearing_impaired: true,
                ..Default::default()
            },
        };
        assert_eq!(retitle(DEFAULT_SUBTITLES, &subtitle), "SRT (Forced, SDH)");
        assert_eq!(
            retitle("{title}", &subtitle),
            "English Forced",
            "{{title}} is the current title"
        );
    }

    #[test]
    fn a_track_avet_encoded_to_its_own_format_keeps_the_title_of_another_template_when_retitled() {
        for (template, title) in [
            ("{format} ({codec})", "Opus (Opus)"),
            ("{channels} {format} ({codec})", "2.0 Opus (Opus)"),
            (
                "{format} {channels} {flags} ({codec})",
                "Opus 2.0 Commentary (Opus)",
            ),
        ] {
            let track = Track {
                kind: Kind::Audio,
                codec: "opus",
                profile: None,
                layout: Some("stereo"),
                channels: Some(2),
                title: Some(title),
                disposition: Disposition {
                    comment: title.contains("Commentary"),
                    ..Default::default()
                },
            };
            assert_eq!(retitle(template, &track), title);
        }
    }
}
