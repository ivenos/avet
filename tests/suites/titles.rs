//! Track titles from templates, provenance tags, avet retitle and what avet.strip leaves out.

use std::path::{Path, PathBuf};

use avet_tests::{LABEL, T, copy, docker, image, mkdirs, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

fn version() -> String {
    docker()
        .args("run --rm --label")
        .arg(LABEL)
        .arg(image())
        .arg("--version")
        .stdout()
}

fn svt(t: &T) -> String {
    let version = t.tool("SvtAv1EncApp").arg("--version").stdout();
    let line = version.lines().next().unwrap_or_default();
    line.strip_suffix(" (release)").unwrap_or(line).to_string()
}

// templates name every track and provenance tags only what avet encodes
#[rstest]
fn templates(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let version = version();
    copy(&t.fixture("sdr_flagged_tracks.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[avet]
keyint     = true
provenance = true
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "320k"
title   = "{format} {channels} ({codec}, {flags})"
[audio.codec_rules]
aac = { mode = "copy" }
[subtitles]
title = "{format} ({flags})"
"#,
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_stream_value(&out, "a:0", "stream_tags=title", "Dolby Digital 5.1 (Opus)");
    t.assert_stream_value(&out, "a:1", "stream_tags=title", "AAC 1.0 (Commentary)");
    t.assert_stream_value(&out, "s:0", "stream_tags=title", "SRT (Forced)");
    t.assert_stream_value(&out, "s:1", "stream_tags=title", "SRT (SDH)");
    t.assert_stream_value(&out, "s:2", "stream_tags=title", "SRT");
    t.assert_stream_value(
        &out,
        "v:0",
        "stream_tags=ENCODER",
        &format!("{version}, {}", svt(&t)),
    );
    t.assert_stream_value(
        &out,
        "v:0",
        "stream_tags=ENCODER_SETTINGS",
        "crf=50 / preset=12 / chroma-sample-position=1 / input-depth=8 / keyint=5s / crop=none / scale=none",
    );
    t.assert_stream_value(
        &out,
        "v:0",
        "stream_tags=SOURCE",
        "H.264 Constrained Baseline 8 bit, 640x360, 24 fps, SDR / test.mkv",
    );
    t.assert_stream_value(&out, "v:0", "stream_tags=QUALITY", "-");
    let opus = t.stream_value(&out, "a:0", "stream_tags=ENCODER");
    if !opus.starts_with(&format!("{version}, libopus 1.")) {
        t.fail(format!(
            "templates and provenance: the Opus track's ENCODER is {opus}"
        ));
    }
    t.assert_stream_value(
        &out,
        "a:0",
        "stream_tags=ENCODER_SETTINGS",
        "320 kb/s / 5.1",
    );
    t.assert_stream_value(
        &out,
        "a:0",
        "stream_tags=SOURCE",
        "AC3 5.1, 448 kb/s, 48 kHz / test.mkv",
    );
    t.assert_stream_value(&out, "a:1", "stream_tags=ENCODER", "-");
    t.assert_stream_value(&out, "a:1", "stream_tags=SOURCE", "-");
    t.assert_stream_value(&out, "s:0", "stream_tags=ENCODER", "-");
}

// copy mode names the tracks it copies, and a template that comes out empty removes the title
#[rstest]
fn copy_mode(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("sdr_flagged_tracks.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"[avet]
video      = "copy"
provenance = true
[audio]
title = "{format} {channels} ({codec})"
[subtitles]
title = "{flags}"
"#,
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_stream_value(&out, "a:0", "stream_tags=title", "Dolby Digital 5.1");
    t.assert_stream_value(&out, "a:1", "stream_tags=title", "AAC 1.0");
    t.assert_stream_value(&out, "s:0", "stream_tags=title", "Forced");
    t.assert_stream_value(&out, "s:1", "stream_tags=title", "SDH");
    t.assert_stream_value(&out, "s:2", "stream_tags=title", "-");
    t.assert_stream_value(&out, "v:0", "stream_tags=ENCODER", "-");
    t.assert_stream_value(&out, "a:0", "stream_tags=ENCODER", "-");
}

// the name of an MP4 track is its title, kept as it is or read by the templates
#[rstest]
#[case::copy("", "English Stereo", "English [CC]")]
#[case::encode(
    "[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"96k\"\n[subtitles]\ntitle = \"{format} ({flags})\"\n",
    "English Stereo (Opus)",
    "SRT (SDH)"
)]
fn mp4_track_names(t: T, #[case] profile: &str, #[case] audio: &str, #[case] subtitles: &str) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let cues = t.dir.join("cues.vtt");
    write(&cues, "WEBVTT\n\n00:00:00.500 --> 00:00:01.500\nHello\n");
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("pattern.mkv"))
        .arg("-i")
        .arg(&cues)
        .args("-t 2 -map 0:v -map 0:a:0 -map 1:s -c:v copy -c:a aac -c:s mov_text")
        .args("-metadata:s:a:0")
        .arg("title=English Stereo")
        .args("-metadata:s:s:0")
        .arg("title=English [CC]")
        .arg(i.join("p/test.mp4"))
        .ok()
    {
        t.fail("could not build the MP4");
    }
    write(
        &i.join("p/encode.toml"),
        format!("[avet]\nvideo = \"copy\"\n{profile}"),
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_stream_value(&out, "a:0", "stream_tags=title", audio);
    t.assert_stream_value(&out, "s:0", "stream_tags=title", subtitles);
}

// bitmap subtitles are named by the format written
#[rstest]
fn bitmap(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("subs_bitmap.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "[avet]\nvideo = \"copy\"\n[subtitles]\ntitle = \"{format} ({flags})\"\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_stream_value(&out, "s:0", "stream_tags=title", "PGS");
    t.assert_stream_value(&out, "s:1", "stream_tags=title", "PGS (Forced)");
    t.assert_stream_value(&out, "s:2", "stream_tags=title", "VobSub");
}

// a track the encoder mixes down is logged and named by both layouts, tagged and given its bitrate by the one written, and retitled alike
#[rstest]
fn mixdown(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("tones_71.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"[avet]
video      = "copy"
provenance = true
[audio]
mode    = "encode"
codec   = "eac3"
bitrate = { "5.1" = "448k", "7.1" = "768k" }
title   = "{format} {channels} ({codec} {codec_channels}, {flags})"
"#,
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_audio_codec(&out, 0, "eac3");
    t.assert_stream_value(&out, "a:0", "stream=channels", "6");
    t.assert_log_contains("flac 7.1 (lossless) -> E-AC-3 448k as 5.1");
    t.assert_stream_value(&out, "a:0", "stream_tags=title", "FLAC 7.1 (E-AC-3 5.1)");
    t.assert_stream_value(
        &out,
        "a:0",
        "stream_tags=ENCODER_SETTINGS",
        "448 kb/s / 5.1",
    );
    let source_tag = t.stream_value(&out, "a:0", "stream_tags=SOURCE");
    if !source_tag
        .strip_prefix("FLAC 7.1, ")
        .is_some_and(|rest| rest.ends_with(" / test.mkv"))
    {
        t.fail(format!("mixdown titles: the SOURCE tag is {source_tag}"));
    }
    let again = t
        .docker_run()
        .args("--rm -v")
        .arg(format!("{}:/data:z", o.display()))
        .arg(image())
        .args("retitle /data")
        .output();
    if !again.ok {
        t.fail(format!("mixdown titles: retitle exit code {}", again.code));
    }
    if !again.text().is_empty() {
        t.fail(format!(
            "mixdown titles: retitle lists changes: {}",
            again.text()
        ));
    }
}

// a track that starts after the 5 s ffprobe reads by default is named and retitled by its layout
#[rstest]
fn late_track(t: T) {
    let (i, o) = t.folders();
    let (source, out) = (i.join("p/test.mkv"), o.join("test.mkv"));
    mkdirs(&i.join("p"));
    if !t
        .ff()
        .arg("-i")
        .arg(t.fixture("pattern.mkv"))
        .args("-itsoffset 6 -i")
        .arg(t.fixture("sdr_named_audio.mkv"))
        .args("-map 0:v -map 0:a:0 -map 1:a:0 -c copy")
        .arg(&source)
        .ok()
    {
        t.fail("late track titles: could not build the source");
    }
    write(
        &i.join("p/encode.toml"),
        "[avet]\nvideo = \"copy\"\n[audio]\ntitle = \"{format} {channels}\"\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_stream_value(&out, "a:1", "stream_tags=title", "Dolby Digital 5.1");
    let again = t
        .docker_run()
        .args("--rm -v")
        .arg(format!("{}:/data:z", o.display()))
        .arg(image())
        .args("retitle /data")
        .output();
    if !again.ok || !again.text().is_empty() {
        t.fail(format!(
            "late track titles: retitle lists changes: {}",
            again.text()
        ));
    }
}

// ffprobe has no name for the WebVTT of an MKV: the encode and retitle name it alike
#[rstest]
fn webvtt(t: T) {
    let (i, o) = t.folders();
    let (cues, source) = (t.dir.join("cues.vtt"), i.join("p/test.mkv"));
    write(&cues, "WEBVTT\n\n00:00:00.500 --> 00:00:01.500\nHello\n");
    mkdirs(&i.join("p"));
    t.mkvmerge()
        .arg("-o")
        .arg(&source)
        .arg("--no-subtitles")
        .arg(t.fixture("pattern.mkv"))
        .args("--hearing-impaired-flag 0:yes")
        .arg(&cues)
        .stdout();
    write(
        &i.join("p/encode.toml"),
        "[avet]\nvideo = \"copy\"\n[subtitles]\ntitle = \"{format} ({flags})\"\n",
    );
    let out = o.join("test.mkv");
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_stream_value(&out, "s:0", "stream_tags=title", "WebVTT (SDH)");
    let again = t
        .docker_run()
        .args("--rm -v")
        .arg(format!("{}:/data:z", o.display()))
        .arg("-v")
        .arg(format!("{}:/in:z", i.display()))
        .arg(image())
        .args("retitle --profile /in/p /data")
        .output();
    if !again.ok || !again.text().is_empty() {
        t.fail(format!(
            "webvtt: retitle lists {}{}",
            again.text(),
            again.stderr
        ));
    }
}

// a Matroska file without a title keeps none, although a tag names its series
#[rstest]
fn series_tag_without_title(t: T) {
    let tags = t.dir.join("tags.xml");
    write(
        &tags,
        "<Tags><Tag><Targets><TargetTypeValue>70</TargetTypeValue></Targets><Simple><Name>TITLE</Name><String>Series</String></Simple></Tag></Tags>",
    );
    let source = t.dir.join("source.mkv");
    t.mkvmerge()
        .arg("-o")
        .arg(&source)
        .args("--no-global-tags --no-attachments --no-chapters --title")
        .arg("")
        .arg("--global-tags")
        .arg(&tags)
        .arg(t.fixture("extras.mkv"))
        .stdout();
    let out = strip_run(&t, "series", &source, "[avet]\nvideo = \"copy\"\n");
    let left = extras(&t, &out);
    if left != "global tags" {
        t.fail(format!(
            "series tag without a title: the output has [{left}]"
        ));
    }
}

// retitle lists what it would change, writes it with --apply, and goes on past a broken file
#[rstest]
fn retitle(t: T) {
    let r = t.dir.join("data");
    mkdirs(&r.join("sub"));
    mkdirs(&r.join(".avet_old"));
    mkdirs(&r.join("profile"));
    if !t
        .ff()
        .arg("-i")
        .arg(t.fixture("sdr_named_audio.mkv"))
        .arg("-i")
        .arg(t.fixture("sdr_subtitles.mkv"))
        .args("-map 0:v -map 0:a -map 1:a -map 1:s:0 -c:v copy -c:s copy")
        .args("-filter:a:0 aformat=channel_layouts=5.1 -c:a:0 libopus -mapping_family:a:0 1")
        .args("-b:a:0 256k -c:a:1 libopus -b:a:1 64k -metadata:s:a:0")
        .arg("title=Deutsch Dolby Digital 5.1 (Opus)")
        .args("-metadata:s:a:1 title=Opus -disposition:a:0 comment -disposition:s:0 forced")
        .arg(r.join("a.mkv"))
        .ok()
    {
        t.fail("retitle: could not build a.mkv");
    }
    copy(&r.join("a.mkv"), &r.join(".avet_old/a.mkv"));
    copy(&t.fixture("sdr_named_audio.mkv"), &r.join("sub/c.mkv"));
    write(&r.join("bad.mkv"), "not a video\n");
    write(&r.join("notes.txt"), "notes\n");
    write(
        &r.join("profile/encode.toml"),
        "encoder = \"svt-av1\"\n[subtitles]\ntitle = \"{flags}\"\n",
    );
    let retitle = |args: &str| {
        t.docker_run()
            .args("--rm -v")
            .arg(format!("{}:/data:z", r.display()))
            .arg(image())
            .arg("retitle")
            .args(args)
            .output()
    };
    let expected = r#"/data/a.mkv
  audio track 0: "Deutsch Dolby Digital 5.1 (Opus)" -> "Dolby Digital 5.1 (Opus, Commentary)"
  audio track 1: "Opus" -> "Opus 1.0"
  subtitle track 0: no title -> "SRT (Forced)"
/data/sub/c.mkv
  audio track 0: "Deutsch Dolby Digital 5.1" -> "Dolby Digital 5.1""#;
    let listed = retitle("/data");
    if listed.ok {
        t.fail("retitle: exit code 0 although bad.mkv could not be read");
    }
    if listed.text() != expected {
        t.fail(format!(
            "retitle: listed\n{}\nexpected\n{expected}",
            listed.text()
        ));
    }
    if !listed
        .stderr
        .lines()
        .any(|line| line.starts_with("/data/bad.mkv: "))
    {
        t.fail(format!(
            "retitle: bad.mkv is not reported: {}",
            listed.stderr.trim_end_matches('\n')
        ));
    }
    t.assert_stream_value(
        &r.join("a.mkv"),
        "a:0",
        "stream_tags=title",
        "Deutsch Dolby Digital 5.1 (Opus)",
    );
    let applied = retitle("--apply /data");
    if applied.ok {
        t.fail("retitle --apply: exit code 0 although bad.mkv could not be read");
    }
    if applied.text() != expected {
        t.fail(format!("retitle --apply: listed\n{}", applied.text()));
    }
    t.assert_stream_value(
        &r.join("a.mkv"),
        "a:0",
        "stream_tags=title",
        "Dolby Digital 5.1 (Opus, Commentary)",
    );
    t.assert_stream_value(&r.join("a.mkv"), "a:1", "stream_tags=title", "Opus 1.0");
    t.assert_stream_value(&r.join("a.mkv"), "s:0", "stream_tags=title", "SRT (Forced)");
    t.assert_stream_value(
        &r.join("sub/c.mkv"),
        "a:0",
        "stream_tags=title",
        "Dolby Digital 5.1",
    );
    t.assert_stream_value(
        &r.join(".avet_old/a.mkv"),
        "a:0",
        "stream_tags=title",
        "Deutsch Dolby Digital 5.1 (Opus)",
    );
    t.assert_frames_identical(&r.join("sub/c.mkv"), &t.fixture("sdr_named_audio.mkv"));
    let again = retitle("/data/a.mkv /data/sub");
    if !again.ok {
        t.fail(format!(
            "retitle: exit code {} on files it can read",
            again.code
        ));
    }
    if !again.text().is_empty() {
        t.fail(format!(
            "retitle: a second run lists changes: {}",
            again.text()
        ));
    }
    let profiled = retitle("--profile /data/profile --apply /data/a.mkv");
    if !profiled.ok {
        t.fail(format!("retitle --profile: exit code {}", profiled.code));
    }
    if profiled.text()
        != r#"/data/a.mkv
  subtitle track 0: "SRT (Forced)" -> "Forced""# {
        t.fail(format!("retitle --profile: listed {}", profiled.text()));
    }
    t.assert_stream_value(
        &r.join("a.mkv"),
        "a:0",
        "stream_tags=title",
        "Dolby Digital 5.1 (Opus, Commentary)",
    );
    t.assert_stream_value(&r.join("a.mkv"), "s:0", "stream_tags=title", "Forced");
}

// retitle --apply writes a relative path that starts with @, which mkvpropedit would read as a file of options
#[rstest]
fn retitle_at(t: T) {
    let r = &t.dir;
    copy(&t.fixture("sdr_named_audio.mkv"), &r.join("@film.mkv"));
    let applied = t
        .docker_run()
        .args("--rm -v")
        .arg(format!("{}:/data:z", r.display()))
        .args("-w /data")
        .arg(image())
        .args("retitle --apply @film.mkv")
        .output();
    if !applied.ok {
        t.fail(format!("retitle @film.mkv: exit code {}", applied.code));
    }
    t.assert_stream_value(
        &r.join("@film.mkv"),
        "a:0",
        "stream_tags=title",
        "Dolby Digital 5.1",
    );
}

// retitle --apply leaves a file alone on a disk too full to write its track headers anew
#[rstest]
fn retitle_full_disk(t: T) {
    let (uid, gid) = t.user().split_once(':').expect("uid:gid");
    let out = t
        .docker_run()
        .args("--rm --tmpfs")
        .arg(format!("/data:size=2m,uid={uid},gid={gid}"))
        .args("--entrypoint sh")
        .arg(image())
        .arg("-c")
        .arg(
            r#"
        cd /tmp
        FF="ffmpeg -nostdin -hide_banner -loglevel error"
        $FF -f lavfi -i testsrc2=size=64x36:rate=25 -f lavfi -i sine -t 1 -c:v libx264 \
            -filter:a aformat=channel_layouts=5.1 -c:a eac3 v.mkv || exit 9
        printf "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n" >s.ass
        i=0
        while [ $i -lt 40 ]; do
            printf "Style: Sign%02d,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n" $i >>s.ass
            i=$((i + 1))
        done
        printf "\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:00.10,0:00:00.50,Sign00,Hi\n" >>s.ass
        $FF -i v.mkv -i s.ass -i s.ass -map 0 -map 1 -map 2 -c copy -disposition:s:1 forced /data/a.mkv || exit 9
        md5sum </data/a.mkv >before
        cat /dev/zero >/data/fill 2>/dev/null
        avet retitle --apply /data/a.mkv >/dev/null 2>&1 && echo "exit code 0"
        md5sum </data/a.mkv | cmp -s - before || echo "the file changed"
        rm /data/fill
        ffprobe -v error -show_entries stream=index -of csv=p=0 /data/a.mkv | wc -l"#,
        )
        .both();
    if out != "4" {
        t.fail(format!("retitle on a full disk: {out}"));
    }
}

// The file's title, whether it has global tags and the names of its attachments, sorted.
fn extras(t: &T, file: &Path) -> String {
    let title = Regex::new(r#"^ *"title": "(.*)",?$"#).unwrap();
    let attachment = Regex::new(r"^Attachment ID [0-9]*: .*file name '(.*)'$").unwrap();
    let mut lines = Vec::new();
    for line in t.mkvmerge().arg("-J").arg(file).stdout().lines() {
        if let Some(found) = title.captures(line) {
            lines.push(format!("title {}", &found[1]));
        }
    }
    for line in t.mkvmerge().arg("-i").arg(file).stdout().lines() {
        if line.starts_with("Global tags: ") {
            lines.push("global tags".to_string());
        } else if let Some(found) = attachment.captures(line) {
            lines.push(format!("attachment {}", &found[1]));
        }
    }
    lines.sort();
    lines.join(" ").trim_end_matches(' ').to_string()
}

fn assert_strip_sources(t: &T) {
    let matroska = extras(t, &t.fixture("extras.mkv"));
    if matroska
        != "attachment cover.jpg attachment font.ttf attachment release.nfo global tags title Source Title"
    {
        t.fail(format!("the strip source has [{matroska}]"));
    }
    let mp4 = extras(t, &t.fixture("extras.mp4"));
    if mp4 != "attachment cover.jpg global tags title Source Title" {
        t.fail(format!("the MP4 strip source has [{mp4}]"));
    }
}

fn strip_run(t: &T, name: &str, source: &Path, profile: &str) -> PathBuf {
    let i = t.dir.join(name).join("in");
    let o = t.dir.join(name).join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    let extension = source
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    copy(source, &i.join(format!("p/test.{extension}")));
    write(&i.join("p/encode.toml"), profile);
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 120);
    o.join("test.mkv")
}

// strip leaves out the title, the global tags and every attachment but the font of the ASS track, and avet's own tags stay
#[rstest]
fn strip(t: T) {
    assert_strip_sources(&t);
    let out = strip_run(
        &t,
        "encode",
        &t.fixture("extras.mkv"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nprovenance = true\nstrip = [\"title\", \"tags\", \"attachments\"]\n",
    );
    let left = extras(&t, &out);
    if left != "attachment font.ttf" {
        t.fail(format!("strip: the output has [{left}]"));
    }
    t.assert_stream_value(
        &out,
        "v:0",
        "stream_tags=ENCODER",
        &format!("{}, {}", version(), svt(&t)),
    );
}

// without an ASS track the font goes as well, and what strip doesn't name stays
#[rstest]
fn strip_attachments(t: T) {
    assert_strip_sources(&t);
    let out = strip_run(
        &t,
        "copy",
        &t.fixture("extras.mkv"),
        "[avet]\nvideo = \"copy\"\nstrip = [\"attachments\"]\n[subtitles]\nlanguage_whitelist = [\"eng\"]\n",
    );
    let left = extras(&t, &out);
    if left != "global tags title Source Title" {
        t.fail(format!("strip attachments: the output has [{left}]"));
    }
}

// the title, the metadata and the cover of an MP4
#[rstest]
fn strip_mp4(t: T) {
    assert_strip_sources(&t);
    let out = strip_run(
        &t,
        "mp4",
        &t.fixture("extras.mp4"),
        "[avet]\nvideo = \"copy\"\nstrip = [\"title\", \"tags\", \"attachments\"]\n",
    );
    let left = extras(&t, &out);
    if !left.is_empty() {
        t.fail(format!("strip MP4: the output has [{left}]"));
    }
}

// a global TITLE tag names the series here, and the file keeps its own title
#[rstest]
#[case::title("@Episode", "global tags title @Episode")]
#[case::none("", "global tags")]
fn title_and_series_tag(t: T, #[case] title: &str, #[case] expected: &str) {
    let tags = t.dir.join("tags.xml");
    write(
        &tags,
        "<Tags><Tag><Targets><TargetTypeValue>70</TargetTypeValue></Targets><Simple><Name>TITLE</Name><String>Series</String></Simple></Tag></Tags>",
    );
    let source = t.dir.join("source.mkv");
    t.mkvmerge()
        .arg("-o")
        .arg(&source)
        .args("--title Episode --no-global-tags --no-attachments --global-tags")
        .arg(&tags)
        .arg(t.fixture("extras.mkv"))
        .stdout();
    t.tool("mkvpropedit")
        .arg(&source)
        .args("--edit info --set")
        .arg(format!("title={title}"))
        .stdout();
    let out = strip_run(
        &t,
        "series",
        &source,
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    let left = extras(&t, &out);
    if left != expected {
        t.fail(format!("series tag: the output has [{left}]"));
    }
}
