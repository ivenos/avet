use std::path::Path;

use super::bitstream::{captions, pgs};
use super::{BEEP, H264, ff, join, load, pattern, remove, run, tones};
use crate::case::{Tools, write};

const LAYOUTS: [(&str, &[u32]); 14] = [
    ("2.1", &[300, 500, 90]),
    ("3.0", &[300, 500, 700]),
    ("4.0", &[300, 500, 700, 1100]),
    ("quad(side)", &[300, 500, 1300, 1500]),
    ("5.0", &[300, 500, 700, 1100, 1300]),
    ("5.0(side)", &[300, 500, 700, 1300, 1500]),
    ("6.0", &[300, 500, 700, 1100, 1300, 1500]),
    ("6.1", &[300, 500, 700, 90, 1100, 1300, 1500]),
    ("6.1(back)", &[300, 500, 700, 90, 1100, 1300, 1500]),
    ("7.0", &[300, 500, 700, 1100, 1300, 1500, 1700]),
    ("hexagonal", &[300, 500, 700, 1100, 1300, 1500]),
    ("7.1(wide)", &[300, 500, 700, 90, 1100, 1300, 1500, 1700]),
    ("octagonal", &[300, 500, 700, 1100, 1300, 1500, 1700, 1900]),
    ("FL+FR+LFE+BC", &[300, 500, 90, 700]),
];

const COLORS: [(&str, &str); 3] = [
    ("fcc", "colormatrix=fcc"),
    ("240m", "colormatrix=smpte240m"),
    ("log100", "transfer=log100"),
];

const CAPTIONS: [(&str, i64, i64, &str, &str); 3] = [
    ("captions", 30, 0, "120", "4"),
    ("captions_late", 340, 320, "600", "20"),
    ("captions_padding", 0, 0, "120", "4"),
];

fn cut_at_packet(
    dir: &Path,
    avet: &Tools,
    source: &str,
    packet: usize,
    name: &str,
) -> Result<(), String> {
    let positions = run(
        name,
        avet.cmd("ffprobe")
            .args("-v error -select_streams v:0 -show_entries packet=pos -of default=nw=1:nk=1")
            .arg(source),
    )?
    .text();
    let pos: usize = positions
        .lines()
        .nth(packet - 1)
        .and_then(|line| line.trim().parse().ok())
        .ok_or_else(|| format!("{name}: {source} has no position for packet {packet}"))?;
    let data = load(dir, source)?;
    let cut = data
        .get(pos / 188 * 188..)
        .ok_or_else(|| format!("{name}: packet {packet} starts after the end of {source}"))?;
    write(&dir.join(name), cut);
    Ok(())
}

// The pattern as real sources carry it: GOP structures and containers, audio codecs and
// channel layouts, bitmap and text subtitles, color descriptions.
pub fn generate(dir: &Path, avet: &Tools) -> Result<(), String> {
    write(
        &dir.join("eng.srt"),
        "1\n00:00:01,000 --> 00:00:02,500\nFirst line.\n\n2\n00:00:04,000 --> 00:00:06,042\nSecond line.\n\n",
    );
    write(
        &dir.join("ger.srt"),
        "1\n00:00:02,000 --> 00:00:03,000\nErste Zeile.\n\n",
    );
    write(
        &dir.join("eng.sup"),
        pgs(&[(1000, 2500, 40), (4000, 6042, 90)]),
    );
    write(&dir.join("ger.sup"), pgs(&[(2000, 3000, 160)]));

    eprintln!(
        "  gop_h264.{{mkv,mp4,ts,flv,mov}}, gop_hevc.ts, gop_mpeg2.m2ts, gop_mpeg4.avi, gop_vp9.webm, gop_cut.mp4"
    );
    run(
        "gop_h264.mkv",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -map 0:a:0")
            .args(H264)
            .args("-c:a flac gop_h264.mkv"),
    )?;
    run(
        "gop_h264.mp4",
        ff(avet)
            .args("-i pattern.mkv -i eng.srt -map 0:v -map 0:a:0 -map 1")
            .args(H264)
            .args("-c:a aac -b:a 192k -c:s mov_text -metadata:s:s:0 language=eng gop_h264.mp4"),
    )?;
    run(
        "gop_h264.ts",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -map 0:a:0")
            .args(H264)
            .args("-c:a mp2 -b:a 256k gop_h264.ts"),
    )?;
    run(
        "gop_h264.flv",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -map 0:a:0")
            .args(H264)
            .args("-c:a aac -b:a 192k gop_h264.flv"),
    )?;
    run(
        "gop_h264.mov",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -map 0:a:0")
            .args(H264)
            .args("-c:a pcm_s24le -timecode 01:00:00:00 gop_h264.mov"),
    )?;
    run(
        "gop_hevc.ts",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -map 0:a:0 -c:v libx265 -crf 2")
            .args("-x265-params log-level=error:keyint=12:min-keyint=12:bframes=4:open-gop=1:scenecut=0")
            .args("-c:a eac3 -b:a 384k gop_hevc.ts"),
    )?;
    run(
        "gop_mpeg2.m2ts",
        ff(avet).args(
            "-i pattern.mkv -map 0:v -map 0:a:0 -c:v mpeg2video -q:v 1 -g 12 -bf 2 -c:a ac3 -b:a 384k gop_mpeg2.m2ts",
        ),
    )?;
    run(
        "gop_mpeg4.avi",
        ff(avet).args(
            "-i pattern.mkv -map 0:v -map 0:a:0 -c:v mpeg4 -q:v 1 -g 12 -bf 2 -c:a pcm_s16le gop_mpeg4.avi",
        ),
    )?;
    run(
        "gop_vp9.webm",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -map 0:a:0 -c:v libvpx-vp9 -crf 4 -b:v 0 -g 12")
            .args("-auto-alt-ref 1 -lag-in-frames 16 -deadline good -cpu-used 8 -c:a libopus")
            .args("-b:a 192k gop_vp9.webm"),
    )?;
    // Cut 3.3 s in: the edit list hides frames 72 to 79 and 3.3 s of audio.
    run(
        "gop_cut.mp4",
        ff(avet).args("-ss 3.3 -i gop_h264.mp4 -map 0 -c copy gop_cut.mp4"),
    )?;
    run(
        "pattern_from80.mkv",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -map 0:a:0 -vf trim=start_frame=80,setpts=PTS-STARTPTS")
            .args("-af atrim=start_sample=160000,asetpts=PTS-STARTPTS -c:v libx264 -qp 0")
            .args("-preset ultrafast -c:a flac pattern_from80.mkv"),
    )?;

    // a title, global tags, the font of the ASS track, a cover and a text file, in Matroska and MP4
    eprintln!("  extras.mkv, extras.mp4");
    write(
        &dir.join("tags.xml"),
        "<?xml version=\"1.0\"?>\n<Tags><Tag><Targets><TargetTypeValue>50</TargetTypeValue></Targets><Simple><Name>COMMENT</Name><String>Release notes</String></Simple></Tag></Tags>\n",
    );
    write(&dir.join("release.nfo"), "Release notes\n");
    run(
        "cover.jpg",
        ff(avet).args("-f lavfi -i color=red:s=64x64 -frames:v 1 cover.jpg"),
    )?;
    run(
        "extras.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o extras.mkv --title")
            .arg("Source Title")
            .args("--global-tags tags.xml --attachment-mime-type image/jpeg")
            .args("--attach-file cover.jpg --attachment-mime-type text/plain")
            .args("--attach-file release.nfo pattern.mkv"),
    )?;
    run(
        "extras.mp4",
        ff(avet)
            .args("-i gop_h264.mp4 -i cover.jpg -map 0:v -map 0:a -map 1 -c copy")
            .args("-disposition:v:1 attached_pic -metadata")
            .arg("title=Source Title")
            .arg("-metadata")
            .arg("comment=Release notes")
            .arg("extras.mp4"),
    )?;

    // 65 s in, its timestamps pass 2^33 and start over.
    eprintln!("  long.mkv, gop_wrap.m2ts");
    run(
        "long.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("160x90", "24", "yuv420p"))
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=70"
            ))
            .args("-frames:v 1680 -map 0:v -map 1:a -c:v libx264 -qp 0 -preset ultrafast -c:a flac long.mkv"),
    )?;
    write(
        &dir.join("late.sup"),
        pgs(&[(10000, 12000, 40), (68000, 69500, 90)]),
    );
    run(
        "gop_wrap.m2ts",
        ff(avet)
            .args("-copyts -i long.mkv -i late.sup -map 0:v -map 0:a -map 1")
            .args(H264)
            .args("-c:a mp2 -b:a 256k -c:s copy -mpegts_m2ts_mode 1")
            .args("-output_ts_offset 95378 gop_wrap.m2ts"),
    )?;

    eprintln!("  audio_codecs.{{mkv,m2ts,mp4}}");
    run(
        "audio_codecs.mkv",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -c:v copy -map 0:a:0 -map 0:a:0 -map 0:a:0 -map 0:a:0")
            .args("-map 0:a:0 -map 0:a:0 -map 0:a:0 -map 0:a:0 -map 0:a:0 -map 0:a:0 -map 0:a:0")
            .args("-map 0:a:0 -map 0:a:0 -map 0:a:0 -c:a:0 ac3 -c:a:1 eac3 -c:a:2 dca")
            .args("-c:a:3 truehd -c:a:4 mp2 -c:a:5 libmp3lame -c:a:6 aac -c:a:7 alac -c:a:8 flac")
            .args("-ar:a:8 96000 -sample_fmt:a:8 s32 -c:a:9 wavpack -c:a:10 tta -c:a:11 libvorbis")
            .args("-c:a:12 libopus -c:a:13 pcm_f32le -strict -2 audio_codecs.mkv"),
    )?;
    // The TrueHD stream announces an AC-3 core it does not carry.
    run(
        "audio_codecs.m2ts",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -c:v copy -map 0:a:0 -map 0:a:0 -map 0:a:0 -map 0:a:0")
            .args("-map 0:a:0 -map 0:a:0 -c:a:0 pcm_bluray -sample_fmt:a:0 s32 -c:a:1 truehd")
            .args("-c:a:2 dca -c:a:3 ac3 -c:a:4 s302m -c:a:5 aac -strict -2 -mpegts_m2ts_mode 1")
            .args("-mpegts_flags latm audio_codecs.m2ts"),
    )?;
    run(
        "audio_latm.ts",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -c:v copy -map 0:a:0 -map 0:a:0 -c:a:0 aac -c:a:1 ac3")
            .args("-metadata:s:a:0 language=ger -metadata:s:a:1 language=eng")
            .args("-mpegts_flags latm audio_latm.ts"),
    )?;
    // The second track starts 10 s in, after the 7 s ffmpeg reads of an MPEG-TS by default.
    run(
        "late_main.ts",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "25", "yuv420p"))
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=16"
            ))
            .args("-frames:v 400 -map 0:v -map 1:a -c:v mpeg2video -q:v 2 -c:a ac3")
            .args("-metadata:s:a:0 language=ger -f mpegts late_main.ts"),
    )?;
    run(
        "audio_late.ac3",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!("aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=5"))
            .args("-c:a ac3 -f ac3 audio_late.ac3"),
    )?;
    run(
        "audio_late.ts",
        ff(avet)
            .args("-i late_main.ts -itsoffset 10 -i audio_late.ac3 -map 0 -map 1 -c copy")
            .args("-metadata:s:a:1 language=eng -f mpegts audio_late.ts"),
    )?;
    run(
        "audio_late_first.ts",
        ff(avet)
            .args("-i late_main.ts -itsoffset 10 -i audio_late.ac3 -map 0:v -map 1 -map 0:a")
            .args("-c copy -metadata:s:a:0 language=eng -f mpegts audio_late_first.ts"),
    )?;
    // ffprobe gives a LATM stream no type until it reads a packet of it.
    run(
        "audio_late_latm.only.ts",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!("aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=5"))
            .args("-c:a aac -mpegts_flags latm -f mpegts audio_late_latm.only.ts"),
    )?;
    run(
        "audio_late_latm.ts",
        ff(avet)
            .args("-i late_main.ts -itsoffset 10 -i audio_late_latm.only.ts -map 0:v -map 1")
            .args("-map 0:a -c copy -metadata:s:a:0 language=eng -disposition:a:1 visual_impaired")
            .args("-f mpegts audio_late_latm.ts"),
    )?;
    // A recording started before the show: the second track begins 4 minutes in.
    run(
        "late4_main.ts",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=160x90:rate=25 -f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=320"
            ))
            .args("-frames:v 8000 -map 0:v -map 1:a -c:v mpeg2video -q:v 8 -c:a ac3 -b:a 96k")
            .args("-metadata:s:a:0 language=ger -f mpegts late4_main.ts"),
    )?;
    run(
        "audio_late4.ts",
        ff(avet)
            .args("-i late4_main.ts -itsoffset 240 -i audio_late.ac3 -map 0 -map 1 -c copy")
            .args("-metadata:s:a:1 language=eng -f mpegts audio_late4.ts"),
    )?;
    // mkvmerge looks for tracks in the first 10 MB; the second LATM starts after the 5 minutes avet probes.
    run(
        "audio_late_latm4.ts",
        ff(avet)
            .args("-i late4_main.ts -itsoffset 240 -i audio_late_latm.only.ts -itsoffset 310")
            .args("-i audio_late_latm.only.ts -map 0:v -map 1 -map 2 -map 0:a -c copy -copyts")
            .args("-metadata:s:a:0 language=eng -metadata:s:a:1 language=fre")
            .args("-f mpegts audio_late_latm4.ts"),
    )?;
    run(
        "audio_codecs.mp4",
        ff(avet)
            .args("-i pattern.mkv -map 0:v -c:v copy -map 0:a:0 -map 0:a:0 -map 0:a:0 -map 0:a:0")
            .args("-map 0:a:0 -c:a:0 aac -c:a:1 aac -ar:a:1 44100 -c:a:2 alac -c:a:3 libmp3lame")
            .args("-c:a:4 ac3 audio_codecs.mp4"),
    )?;

    eprintln!("  tones_layouts.mov");
    let mut inputs = Vec::new();
    let mut maps = Vec::new();
    for (i, (layout, frequencies)) in LAYOUTS.iter().enumerate() {
        let name = format!("layout{i}.mov");
        run(
            &name,
            ff(avet)
                .args("-f lavfi -i")
                .arg(format!(
                    "aevalsrc=exprs={}:c={layout}:s=48000:d=2",
                    tones(frequencies)
                ))
                .args("-c:a pcm_s16le")
                .arg(&name),
        )?;
        inputs.extend(["-i".to_string(), name]);
        maps.extend(["-map".to_string(), format!("{}:a", i + 1)]);
    }
    run(
        "tones_layouts.mov",
        ff(avet)
            .args("-i pattern.mkv")
            .each(&inputs)
            .args("-map 0:v -c:v copy")
            .each(&maps)
            .args("-c:a pcm_s16le -frames:v 48 tones_layouts.mov"),
    )?;

    eprintln!("  tones_714.mov");
    run(
        "tones_714.mov",
        ff(avet)
            .args("-i pattern.mkv")
            .args("-f lavfi -i aevalsrc=exprs=0.4*sin(2*PI*440*t):c=7.1.4:s=48000:d=2 -map 0:v")
            .args("-map 1:a -c:v copy -c:a pcm_s16le -frames:v 48 tones_714.mov"),
    )?;

    eprintln!("  tone_32k.mkv");
    run(
        "tone_32k.mkv",
        ff(avet)
            .args("-i pattern.mkv")
            .args("-f lavfi -i aevalsrc=exprs=0.4*sin(2*PI*13000*t):c=mono:s=32000:d=2 -map 0:v")
            .args("-map 1:a -c:v copy -c:a aac -b:a 128k -cutoff 16000 -frames:v 48 tone_32k.mkv"),
    )?;

    eprintln!("  subs_bitmap.{{mkv,m2ts}}, subs_dvb.ts, subs_text.mp4, subs_ttml.mp4");
    run(
        "subs_bitmap.mkv",
        ff(avet)
            .args("-copyts -i pattern.mkv -i eng.sup -i ger.sup -map 0:v -map 0:a:0 -map 1 -map 2")
            .args("-map 1 -c:v copy -c:a copy -c:s:0 copy -c:s:1 copy -c:s:2 dvdsub")
            .args("-metadata:s:s:0 language=eng -metadata:s:s:1 language=ger")
            .args("-metadata:s:s:2 language=eng -disposition:s:0 default")
            .args("-disposition:s:1 forced subs_bitmap.mkv"),
    )?;
    run(
        "subs_bitmap.m2ts",
        ff(avet)
            .args("-copyts -i pattern.mkv -i eng.sup -i ger.sup -map 0:v -map 0:a:0 -map 1 -map 2")
            .args("-c:v copy -c:a ac3 -c:s copy -mpegts_m2ts_mode 1 subs_bitmap.m2ts"),
    )?;
    run(
        "subs_dvb.ts",
        ff(avet)
            .args("-copyts -i pattern.mkv -i ger.sup -i eng.sup -map 0:v -map 0:a:0 -map 1 -map 2")
            .args("-c:v copy -c:a mp2 -c:s dvbsub -metadata:s:s:0 language=ger")
            .args("-metadata:s:s:1 language=eng subs_dvb.ts"),
    )?;
    run(
        "subs_text.mp4",
        ff(avet)
            .args("-i pattern.mkv -i eng.srt -i ger.srt -map 0:v -map 0:a:0 -map 1 -map 2")
            .args("-c:v copy -c:a aac -c:s mov_text -metadata:s:s:0 language=eng")
            .args("-metadata:s:s:1 language=ger subs_text.mp4"),
    )?;
    // mkvmerge skips the TTML track, so its subtitle numbering is one behind ffprobe's.
    run(
        "subs_ttml.mp4",
        ff(avet)
            .args("-i pattern.mkv -i ger.srt -i eng.srt -map 0:v -map 0:a:0 -map 1 -map 2")
            .args("-c:v copy -c:a aac -c:s:0 ttml -c:s:1 mov_text -metadata:s:s:0 language=ger")
            .args("-metadata:s:s:1 language=eng subs_ttml.mp4"),
    )?;

    eprintln!("  subs_early_srt.mkv, subs_early_pgs.mkv, subs_early_text.{{mp4,mov}}");
    write(
        &dir.join("early.srt"),
        "1\n00:00:03,000 --> 00:00:03,500\nEarly.\n\n2\n00:00:07,000 --> 00:00:07,500\nInside.\n\n",
    );
    run(
        "subs_early_srt.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o subs_early_srt.mkv --sync 0:5000 --sync 1:5000 gop_h264.mkv early.srt"),
    )?;
    run(
        "subs_early_pgs.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o subs_early_pgs.mkv --sync 0:5000 --sync 1:5000 gop_h264.mkv")
            .args("--no-video --no-audio --no-chapters --no-attachments --no-global-tags")
            .args("--subtitle-tracks 2 --sync 2:2000 subs_bitmap.mkv"),
    )?;
    for extension in ["mp4", "mov"] {
        let name = format!("subs_early_text.{extension}");
        run(
            &name,
            ff(avet)
                .args("-itsoffset 5 -i gop_h264.mp4 -i early.srt -map 0:v -map 0:a -map 1")
                .args("-c:v copy -c:a copy -c:s mov_text")
                .arg(&name),
        )?;
    }

    eprintln!("  subs_reach.{{mkv,mp4,mov}}, subs_reach_after_sound.mkv, subs_reach_lead.mkv");
    write(
        &dir.join("reach.srt"),
        "1\n00:00:03,000 --> 00:00:03,500\nBefore.\n\n2\n00:00:04,500 --> 00:00:06,000\nReaches.\n\n3\n00:00:07,000 --> 00:00:07,500\nInside.\n\n",
    );
    run(
        "subs_reach.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o subs_reach.mkv --sync 0:5000 --sync 1:5000 gop_h264.mkv reach.srt"),
    )?;
    for extension in ["mp4", "mov"] {
        let name = format!("subs_reach.{extension}");
        run(
            &name,
            ff(avet)
                .args("-itsoffset 5 -i gop_h264.mp4 -i reach.srt -map 0:v -map 0:a -map 1")
                .args("-c:v copy -c:a copy -c:s mov_text")
                .arg(&name),
        )?;
    }
    write(
        &dir.join("after_sound.srt"),
        "1\n00:00:03,500 --> 00:00:03,900\nBetween.\n\n2\n00:00:04,500 --> 00:00:06,000\nReaches.\n\n3\n00:00:07,000 --> 00:00:07,500\nInside.\n\n",
    );
    run(
        "subs_reach_after_sound.mkv",
        avet.cmd("mkvmerge").args(
            "-q -o subs_reach_after_sound.mkv --sync 0:5000 --sync 1:3000 gop_h264.mkv after_sound.srt",
        ),
    )?;
    write(
        &dir.join("lead.srt"),
        "1\n00:00:04,500 --> 00:00:06,000\nReaches.\n\n2\n00:00:07,000 --> 00:00:07,500\nInside.\n\n",
    );
    run(
        "subs_reach_lead.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o subs_reach_lead.mkv --sync 0:5000 --sync 1:5000 gop_h264.mkv lead.srt"),
    )?;

    eprintln!("  subs_pgs_reach.mkv, subs_dvb_reach.ts");
    run(
        "subs_pgs_reach.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o subs_pgs_reach.mkv --sync 0:5000 --sync 1:5000 gop_h264.mkv")
            .args("--no-video --no-audio --no-chapters --no-attachments --no-global-tags")
            .args("--subtitle-tracks 2 --sync 2:3000 subs_bitmap.mkv"),
    )?;
    run(
        "subs_dvb_reach.ts",
        ff(avet).args(
            "-itsoffset 4.5 -i subs_dvb.ts -i subs_dvb.ts -map 0:v -map 0:a -map 1:s:1 -c copy subs_dvb_reach.ts",
        ),
    )?;

    eprintln!("  two_programs.ts");
    run(
        "two_programs.ts",
        ff(avet)
            .args("-i subs_dvb.ts -f lavfi -i sine=f=300:r=48000:d=8 -map 0:v -map 0:a -map 0:s:0")
            .args("-map 0:v -map 1:a -map 0:s:1 -c:v copy -c:s copy -c:a mp2 -t 8")
            .args("-metadata:s:a:0 language=eng -metadata:s:a:1 language=fra")
            .args("-metadata:s:s:0 language=ger -metadata:s:s:1 language=spa")
            .args("-program title=One:st=0:st=1:st=2 -program title=Two:st=3:st=4:st=5")
            .args("-f mpegts two_programs.ts"),
    )?;

    eprintln!(
        "  color_pal.mkv, color_ntsc.mkv, color_center.mkv, color_full8.mkv, color_mjpeg.avi, color_fcc.mkv, color_240m.mkv, color_log100.mkv"
    );
    run(
        "color_pal.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=tv:color_primaries=bt470bg:color_trc=bt709:colorspace=bt470bg",
                pattern("320x180", "25", "yuv420p")
            ))
            .args("-frames:v 50 -c:v mpeg2video -q:v 1 color_pal.mkv"),
    )?;
    run(
        "color_ntsc.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=tv:color_primaries=smpte170m:color_trc=smpte170m:colorspace=smpte170m",
                pattern("320x180", "30000/1001", "yuv420p")
            ))
            .args("-frames:v 60 -c:v libx264 -qp 0 -preset ultrafast color_ntsc.mkv"),
    )?;
    run(
        "color_full8.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=pc:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
                pattern("320x180", "24", "yuv420p")
            ))
            .args("-frames:v 48 -c:v libx264 -qp 0 -preset ultrafast color_full8.mkv"),
    )?;
    run(
        "color_center.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
                pattern("320x180", "24", "yuv420p")
            ))
            .args("-frames:v 48 -c:v libx264 -qp 0 -preset ultrafast -chroma_sample_location center color_center.mkv"),
    )?;
    run(
        "color_mjpeg.avi",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuvj420p"))
            .args("-frames:v 48 -c:v mjpeg -q:v 1 color_mjpeg.avi"),
    )?;
    for (color, params) in COLORS {
        let name = format!("color_{color}.mkv");
        run(
            &name,
            ff(avet)
                .args("-f lavfi -i")
                .arg(pattern("320x180", "24", "yuv420p"))
                .args("-frames:v 24 -c:v libx264 -qp 0 -preset ultrafast -x264-params")
                .arg(params)
                .arg(&name),
        )?;
    }

    // Joined mid-GOP like a recording: FFMS2 counts the frames before the first keyframe, ffmpeg drops them.
    eprintln!("  cut_gop.ts");
    run(
        "gop.ts",
        ff(avet)
            .args("-f lavfi -i smptebars=size=320x180:rate=25")
            .args("-f lavfi -i rgbtestsrc=size=320x180:rate=25")
            .args("-f lavfi -i testsrc2=size=320x180:rate=25")
            .args("-f lavfi -i yuvtestsrc=size=320x180:rate=25")
            .args("-filter_complex [0]trim=end_frame=75[a];[1]trim=end_frame=75[b];[2]trim=end_frame=75[c];[3]trim=end_frame=75[d];[a][b][c][d]concat=n=4,format=yuv420p")
            .args("-c:v libx264 -preset veryfast -g 50 -bf 3 -sc_threshold 0 -f mpegts gop.ts"),
    )?;
    cut_at_packet(dir, avet, "gop.ts", 80, "cut_gop.ts")?;

    eprintln!("  ts_overlap.ts");
    let x264 = "-c:v libx264 -preset veryfast -qp 14 -pix_fmt yuv420p -g 48 -bf 2 -sc_threshold 0 -muxdelay 0";
    run(
        "overlap_a.ts",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 200")
            .args(x264)
            .arg("overlap_a.ts"),
    )?;
    run(
        "overlap_b.ts",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=24,hue=h=90 -frames:v 280")
            .args(x264)
            .args("-output_ts_offset 8.3333 overlap_b.ts"),
    )?;
    join(dir, &["overlap_a.ts", "overlap_b.ts"], "ts_overlap.ts")?;

    eprintln!("  late_start.mp4");
    run(
        "late_plain.mkv",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=24")
            .args("-f lavfi -i sine=frequency=440:r=48000 -t 6 -c:v libx264 -preset ultrafast")
            .args("-pix_fmt yuv420p -c:a aac late_plain.mkv"),
    )?;
    write(
        &dir.join("late_chapters.txt"),
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=5000\nEND=7000\ntitle=First\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=7000\nEND=11000\ntitle=Second\n",
    );
    run(
        "late_start.mp4",
        ff(avet).args(
            "-itsoffset 5 -i late_plain.mkv -i late_chapters.txt -map 0:v -map 0:a -map_chapters 1 -c copy late_start.mp4",
        ),
    )?;

    eprintln!("  lang_multi.ts, lang_bad.ts, lang_video.mkv");
    run(
        "lang_multi.ts",
        ff(avet)
            .args("-i subs_dvb.ts -map 0 -c copy -metadata:s:a:0 language=ger,eng")
            .args("-metadata:s:s:0 language=ger,ger lang_multi.ts"),
    )?;
    run(
        "lang_bad.ts",
        ff(avet).args("-i subs_dvb.ts -map 0 -c copy -metadata:s:a:0 language=zzz,eng lang_bad.ts"),
    )?;
    run(
        "lang_video.mkv",
        ff(avet)
            .args("-i pattern.mkv -map 0 -c copy -metadata:s:v:0 language=english lang_video.mkv"),
    )?;

    eprintln!("  layout_switch.ts");
    run(
        "switch_stereo.ac3",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={}:c=stereo:s=48000:d=3",
                tones(&[300, 500])
            ))
            .args("-c:a ac3 -b:a 192k -f ac3 switch_stereo.ac3"),
    )?;
    run(
        "switch_51.ac3",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={}:c=5.1(side):s=48000:d=5",
                tones(&[300, 500, 700, 90, 1100, 1300])
            ))
            .args("-c:a ac3 -b:a 448k -f ac3 switch_51.ac3"),
    )?;
    join(dir, &["switch_stereo.ac3", "switch_51.ac3"], "switch.ac3")?;
    run(
        "layout_switch.ts",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "25", "yuv420p"))
            .args("-f ac3 -i switch.ac3 -map 0:v -map 1:a -frames:v 200 -c:v mpeg2video -q:v 2")
            .args("-c:a copy -metadata:s:a:0 language=ger -f mpegts layout_switch.ts"),
    )?;

    eprintln!("  one_frame.mkv, audio_only.mkv");
    run(
        "one_picture.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuv420p"))
            .args("-frames:v 1 -c:v libx264 -qp 0 -preset ultrafast one_picture.mkv"),
    )?;
    run(
        "one_frame.mkv",
        ff(avet)
            .args("-i one_picture.mkv -f lavfi -i")
            .arg(format!("aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=3"))
            .args("-map 0:v -map 1:a -c:v copy -c:a flac one_frame.mkv"),
    )?;
    run(
        "audio_only.mkv",
        ff(avet).args("-i pattern.mkv -map 0:a:0 -c:a copy audio_only.mkv"),
    )?;

    eprintln!(
        "  captions.ts, captions_late.ts, captions_padding.ts, captions_cut.ts, captions_h264.mkv"
    );
    run(
        "plain.m2v",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "30000/1001", "yuv420p"))
            .args("-frames:v 600 -c:v mpeg2video -bf 0 -g 12 -q:v 2 plain.m2v"),
    )?;
    let plain = load(dir, "plain.m2v")?;
    for (stem, show, from, frames, seconds) in CAPTIONS {
        let name = format!("{stem}.ts");
        write(&dir.join("captions.m2v"), captions(&plain, show, from));
        run(
            &name,
            ff(avet)
                .args("-fflags +genpts -i captions.m2v -f lavfi -i")
                .arg(format!(
                    "aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d={seconds}"
                ))
                .args("-map 0:v -map 1:a -frames:v")
                .arg(frames)
                .args("-c:v copy -c:a ac3 -b:a 192k -shortest")
                .arg(&name),
        )?;
    }
    cut_at_packet(dir, avet, "captions.ts", 6, "captions_cut.ts")?;
    write(&dir.join("captions.m2v"), captions(&plain, 30, 0));
    run(
        "captions_h264.mkv",
        ff(avet)
            .args("-fflags +genpts -i captions.m2v -f lavfi -i")
            .arg(format!("aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=4"))
            .args("-map 0:v -map 1:a -frames:v 120")
            .args(H264)
            .args("-a53cc 1 -c:a flac -shortest captions_h264.mkv"),
    )?;

    remove(
        dir,
        &[
            "eng.srt",
            "ger.srt",
            "eng.sup",
            "ger.sup",
            "late.sup",
            "tags.xml",
            "release.nfo",
            "cover.jpg",
            "early.srt",
            "reach.srt",
            "after_sound.srt",
            "lead.srt",
            "one_picture.mkv",
            "gop.ts",
            "overlap_a.ts",
            "overlap_b.ts",
            "late_plain.mkv",
            "late_chapters.txt",
            "switch_stereo.ac3",
            "switch_51.ac3",
            "switch.ac3",
            "late_main.ts",
            "late4_main.ts",
        ],
    );
    for i in 0..LAYOUTS.len() {
        remove(dir, &[&format!("layout{i}.mov")]);
    }
    remove(dir, &["plain.m2v", "captions.m2v"]);
    Ok(())
}
