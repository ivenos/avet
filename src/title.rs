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
    ("commentary", "Commentary"),
    ("description", "Audio Description"),
    ("descriptive", "Audio Description"),
];

const NEGATIONS: &[&str] = &["non", "no", "not"];

pub fn flags(kind: Kind, disposition: Disposition, title: Option<&str>) -> String {
    let words: Vec<String> = title
        .unwrap_or_default()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let named = |flag: &str| {
        FLAG_WORDS.iter().any(|(word, f)| {
            *f == flag
                && words.iter().enumerate().any(|(i, w)| {
                    w == word && (i == 0 || !NEGATIONS.contains(&words[i - 1].as_str()))
                })
        })
    };
    let audio = [
        ("Commentary", disposition.comment),
        ("Audio Description", disposition.visual_impaired),
    ];
    let subtitles = [
        ("Forced", disposition.forced),
        ("SDH", disposition.hearing_impaired),
        ("Commentary", disposition.comment),
    ];
    let candidates: &[(&str, bool)] = match kind {
        Kind::Audio => &audio,
        Kind::Subtitles => &subtitles,
    };
    candidates
        .iter()
        .filter(|(flag, set)| *set || named(flag))
        .map(|(flag, _)| *flag)
        .collect::<Vec<_>>()
        .join(", ")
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
mod tests;
