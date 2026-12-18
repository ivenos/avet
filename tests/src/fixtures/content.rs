use std::io::Read;
use std::path::Path;

use super::bitstream::pulldown;
use super::{BEEP, PATTERN, ff, join, load, pattern, remove, run, tones};
use crate::case::{Tools, write};

const JPN_ASS: &str = r"[Script Info]
ScriptType: v4.00+
PlayResX: 320
PlayResY: 180

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Avet Test Sans,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:03.00,0:00:05.50,Default,,0,0,0,,{\b1}Dritte Spur
";

// Content fixtures. Every frame's luma differs completely from its neighbors, chroma is smooth enough for a fast preset,
// every 48th frame (from frame 12) is white, and a 50 ms beep starts under each white frame.
pub fn generate(dir: &Path, avet: &Tools) -> Result<(), String> {
    eprintln!("  pattern.mkv");
    run(
        "pattern_av.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuv420p"))
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=10"
            ))
            .args("-frames:v 240 -map 0:v -map 1:a -map 1:a -c:v libx264 -qp 0 -preset ultrafast")
            .args("-c:a:0 flac -c:a:1 aac -b:a:1 128k pattern_av.mkv"),
    )?;
    write(
        &dir.join("eng.srt"),
        "1\n00:00:01,000 --> 00:00:02,500\nFirst line.\n\n2\n00:00:04,000 --> 00:00:06,042\nSecond line.\n\n",
    );
    write(
        &dir.join("deu.srt"),
        "1\n00:00:02,000 --> 00:00:03,000\nErste Zeile.\n\n",
    );
    write(&dir.join("jpn.ass"), JPN_ASS);
    let mut font = [0; 4096];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut font))
        .map_err(|error| format!("font.ttf: {error}"))?;
    write(&dir.join("font.ttf"), font);
    write(
        &dir.join("chapters.txt"),
        "CHAPTER01=00:00:00.000\nCHAPTER01NAME=Opening\nCHAPTER02=00:00:03.500\nCHAPTER02NAME=Middle\nCHAPTER03=00:00:07.250\nCHAPTER03NAME=The End\n",
    );
    run(
        "pattern.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o pattern.mkv --language 1:eng --track-name 1:English")
            .args("--default-track-flag 1:yes --language 2:ger --track-name 2:Kommentar")
            .args("--default-track-flag 2:no --commentary-flag 2:yes pattern_av.mkv")
            .args("--language 0:eng --default-track-flag 0:yes eng.srt --language 0:ger")
            .args("--default-track-flag 0:no --forced-display-flag 0:yes deu.srt --language 0:jpn")
            .args("--default-track-flag 0:no --hearing-impaired-flag 0:yes jpn.ass")
            .args("--attachment-mime-type font/ttf --attach-file font.ttf --chapters chapters.txt"),
    )?;

    eprintln!("  pattern_video_delay.mkv, pattern_audio_delay.mkv, pattern_global_offset.mkv");
    run(
        "pattern_video_delay.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o pattern_video_delay.mkv --sync 0:300 pattern.mkv"),
    )?;
    run(
        "pattern_audio_delay.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o pattern_audio_delay.mkv --sync 1:250 --sync 2:250 pattern.mkv"),
    )?;
    run(
        "pattern_global_offset.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o pattern_global_offset.mkv --sync -1:5000 --chapter-sync 5000 pattern.mkv"),
    )?;

    eprintln!("  pattern_offset_vtt.mkv");
    write(
        &dir.join("eng.vtt"),
        "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nFirst line.\n",
    );
    run(
        "pattern_offset_vtt.mkv",
        avet.cmd("mkvmerge").args(
            "-q -o pattern_offset_vtt.mkv --sync -1:5000 pattern_av.mkv --sync 0:5000 --language 0:eng eng.vtt",
        ),
    )?;

    eprintln!("  pattern_offset.m2ts, pattern_late_audio.ts");
    run(
        "pattern_offset.m2ts",
        ff(avet).args(
            "-itsoffset 0.321 -i pattern_av.mkv -i pattern_av.mkv -map 0:v -map 1:a:1 -c copy -f mpegts pattern_offset.m2ts",
        ),
    )?;
    run(
        "pattern_late_audio.ts",
        ff(avet).args(
            "-i pattern_av.mkv -itsoffset 0.5 -i pattern_av.mkv -map 0:v -map 1:a:1 -c copy -f mpegts pattern_late_audio.ts",
        ),
    )?;

    eprintln!("  pattern_vfr.mkv");
    run(
        "pattern_vfr.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "48", "yuv420p"))
            .args("-frames:v 480 -vf")
            .arg(r"select='lt(n\,240)+not(mod(n\,2))'")
            .args("-fps_mode vfr -c:v libx264 -qp 0 -preset ultrafast pattern_vfr.mkv"),
    )?;

    eprintln!("  pattern_ntsc.mkv");
    run(
        "pattern_ntsc.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24000/1001", "yuv420p"))
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={BEEP}|{BEEP}:c=stereo:s=48000:d=11"
            ))
            .args("-frames:v 240 -map 0:v -map 1:a -shortest -c:v libx264 -qp 0 -preset ultrafast")
            .args("-c:a flac pattern_ntsc.mkv"),
    )?;

    eprintln!("  pattern_soft_telecine.mkv");
    run(
        "film.m2v",
        ff(avet).args("-i pattern_ntsc.mkv -map 0:v:0 -c:v mpeg2video -bf 0 -g 12 -q:v 2 film.m2v"),
    )?;
    write(
        &dir.join("soft_telecine.m2v"),
        pulldown(&load(dir, "film.m2v")?),
    );
    run(
        "pattern_soft_telecine.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o pattern_soft_telecine.mkv soft_telecine.m2v -D pattern_ntsc.mkv"),
    )?;

    eprintln!("  pattern_hybrid.mkv");
    // Lines too fine for a deinterlacer: a deinterlaced film frame no longer matches.
    let lines = "geq=lum=128+60*sin(X/9+N*1.7)+50*cos(Y*2.2-N*1.1):cb=128+60*sin(X/40+Y/90+N*0.05):cr=128+60*cos(Y/30-X/70-N*0.04)";
    run(
        "hybrid_film.m2v",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "nullsrc=size=320x180:rate=24000/1001,{lines},format=yuv420p"
            ))
            .args("-frames:v 123 -c:v mpeg2video -bf 0 -g 12 -q:v 2 hybrid_film.m2v"),
    )?;
    write(
        &dir.join("hybrid_soft.m2v"),
        pulldown(&load(dir, "hybrid_film.m2v")?),
    );
    run(
        "hybrid_video.m2v",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "60000/1001", "yuv420p"))
            .args("-frames:v 90 -vf tinterlace=mode=interleave_top,setfield=tff -c:v mpeg2video")
            .args("-bf 0 -g 12 -q:v 2 -flags +ildct+ilme hybrid_video.m2v"),
    )?;
    join(
        dir,
        &["hybrid_video.m2v", "hybrid_soft.m2v", "hybrid_video.m2v"],
        "hybrid.m2v",
    )?;
    run(
        "pattern_hybrid.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o pattern_hybrid.mkv hybrid.m2v"),
    )?;
    remove(
        dir,
        &[
            "film.m2v",
            "soft_telecine.m2v",
            "hybrid_film.m2v",
            "hybrid_soft.m2v",
            "hybrid_video.m2v",
            "hybrid.m2v",
        ],
    );

    eprintln!(
        "  pattern_interlaced.mkv, pattern_interlaced_bff.mkv, pattern_interlaced_bars.mkv, pattern_flagged.mkv"
    );
    run(
        "pattern_interlaced.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "50", "yuv420p"))
            .args("-frames:v 120 -vf tinterlace=mode=interleave_top,setfield=tff -c:v libx264")
            .args("-qp 0 -preset ultrafast -flags +ildct+ilme")
            .args("-x264opts tff=1 pattern_interlaced.mkv"),
    )?;
    run(
        "pattern_interlaced_bff.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "50", "yuv420p"))
            .args("-frames:v 120 -vf tinterlace=mode=interleave_bottom,setfield=bff -c:v libx264")
            .args("-qp 0 -preset ultrafast -flags +ildct+ilme")
            .args("-x264opts bff=1 pattern_interlaced_bff.mkv"),
    )?;
    run(
        "pattern_interlaced_bars.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x172", "50", "yuv420p"))
            .args("-frames:v 120")
            .args("-vf tinterlace=mode=interleave_top,pad=320:180:0:6:black,setfield=tff")
            .args("-c:v libx264 -qp 0 -preset ultrafast -flags +ildct+ilme")
            .args("-x264opts tff=1 pattern_interlaced_bars.mkv"),
    )?;
    run(
        "pattern_flagged.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "25", "yuv420p"))
            .args("-frames:v 120 -c:v libx264 -qp 0 -preset ultrafast -flags +ildct+ilme")
            .args("-x264opts tff=1 pattern_flagged.mkv"),
    )?;

    eprintln!("  pattern_dv.avi");
    run(
        "pattern_dv.avi",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("720x480", "30000/1001", "yuv411p"))
            .args("-frames:v 12 -c:v dvvideo pattern_dv.avi"),
    )?;

    eprintln!("  pattern_120fps.mkv");
    run(
        "pattern_120fps.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "120", "yuv420p"))
            .args("-frames:v 24 -c:v libx264 -qp 0 -preset ultrafast pattern_120fps.mkv"),
    )?;

    eprintln!("  pattern_rot90.mp4, pattern_hflip.mp4, pattern_sei_vflip.mp4");
    run(
        "pattern_plain.mp4",
        ff(avet).args("-i pattern_av.mkv -map 0:v -c:v copy pattern_plain.mp4"),
    )?;
    run(
        "pattern_rot90.mp4",
        ff(avet).args("-display_rotation 90 -i pattern_plain.mp4 -c copy pattern_rot90.mp4"),
    )?;
    run(
        "pattern_hflip.mp4",
        ff(avet).args("-display_hflip -i pattern_plain.mp4 -c copy pattern_hflip.mp4"),
    )?;
    run(
        "pattern_sei_vflip.mp4",
        ff(avet).args("-i pattern_plain.mp4 -c copy").args(
            "-bsf:v h264_metadata=display_orientation=insert:flip=vertical pattern_sei_vflip.mp4",
        ),
    )?;

    eprintln!("  pattern_anamorphic.mkv");
    run(
        "pattern_anamorphic.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setsar=64/45",
                pattern("360x288", "25", "yuv420p")
            ))
            .args("-frames:v 100 -c:v libx264 -qp 0 -preset ultrafast pattern_anamorphic.mkv"),
    )?;

    // Uneven bars, so a crop that is off by a line or mirrored shows.
    eprintln!("  pattern_bars.mkv");
    run(
        "pattern_bars.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "nullsrc=size=640x276:rate=24,{PATTERN},format=yuv420p,pad=640:360:0:44:black"
            ))
            .args("-frames:v 96 -c:v libx264 -qp 0 -preset ultrafast pattern_bars.mkv"),
    )?;

    eprintln!("  pattern_pixcrop.mkv");
    run(
        "pattern_pixcrop.mkv",
        avet.cmd("mkvmerge")
            .args("-q -o pattern_pixcrop.mkv --cropping 0:0,60,0,60 sdr_blackbars.mkv"),
    )?;

    eprintln!("  pattern_dark.mkv");
    run(
        "pattern_dark.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=black:size=320x180:rate=24 -frames:v 48")
            .args("-vf drawbox=x=40:y=30:w=100:h=50:color=white:t=fill -c:v libx264 -qp 0")
            .args("-preset ultrafast pattern_dark.mkv"),
    )?;

    eprintln!("  chroma_edges.mkv");
    run(
        "chroma_edges.mkv",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=640x360:rate=24 -frames:v 24 -pix_fmt yuv420p")
            .args("-chroma_sample_location left -c:v libx264 -qp 0")
            .args("-preset ultrafast chroma_edges.mkv"),
    )?;

    eprintln!("  crop_imax.mkv");
    run(
        "crop_imax.mkv",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=5:duration=120")
            .args("-vf drawbox=y=0:h=22:color=black:t=fill:enable='not(between(t,36,46))',drawbox=y=158:h=22:color=black:t=fill:enable='not(between(t,36,46))'")
            .args("-c:v libx264 -g 10 -preset ultrafast crop_imax.mkv"),
    )?;

    eprintln!("  pattern_odd.mkv, pattern_422.mkv, pattern_444.mkv, pattern_12bit.mkv");
    run(
        "pattern_odd.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("321x181", "24", "yuv420p"))
            .args("-frames:v 48 -c:v ffv1 pattern_odd.mkv"),
    )?;
    run(
        "pattern_422.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuv422p10le"))
            .args("-frames:v 24 -c:v ffv1 pattern_422.mkv"),
    )?;
    run(
        "pattern_444.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuv444p"))
            .args("-frames:v 24 -c:v ffv1 pattern_444.mkv"),
    )?;
    run(
        "pattern_12bit.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuv420p12le"))
            .args("-frames:v 24 -c:v ffv1 pattern_12bit.mkv"),
    )?;

    eprintln!("  pattern_rgb.mkv, pattern_gray.mkv");
    run(
        "pattern_rgb.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=pc:colorspace=gbr",
                pattern("320x180", "24", "gbrp")
            ))
            .args("-frames:v 48 -c:v ffv1 pattern_rgb.mkv"),
    )?;
    run(
        "pattern_gray.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=pc",
                pattern("320x180", "24", "gray")
            ))
            .args("-frames:v 48 -c:v ffv1 pattern_gray.mkv"),
    )?;

    // White point and minimum luminance off a 4-decimal grid: rounding them is a loss.
    eprintln!("  pattern_hdr10.mkv");
    run(
        "pattern_hdr10.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc",
                pattern("320x180", "24", "yuv420p10le")
            ))
            .args("-frames:v 48 -c:v libx265")
            .args("-x265-params log-level=error:lossless=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15636,16451)L(10000000,5):max-cll=1017,391 pattern_hdr10.mkv"),
    )?;

    eprintln!("  pattern_topleft.mkv");
    run(
        "pattern_topleft.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(format!(
                "{},setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
                pattern("320x180", "24", "yuv420p10le")
            ))
            .args("-frames:v 48 -c:v libx264 -qp 0 -preset ultrafast -chroma_sample_location topleft pattern_topleft.mkv"),
    )?;

    // One tone per channel: a swapped or dropped channel moves or loses its frequency.
    eprintln!("  tones_71.mkv, tones_51side.mkv");
    run(
        "tones_71.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuv420p"))
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={}:c=7.1:s=48000:d=2",
                tones(&[300, 500, 700, 90, 1100, 1300, 1700, 1900])
            ))
            .args("-frames:v 48 -map 0:v -map 1:a -c:v libx264 -qp 0 -preset ultrafast -c:a flac tones_71.mkv"),
    )?;
    run(
        "tones_51side.mkv",
        ff(avet)
            .args("-f lavfi -i")
            .arg(pattern("320x180", "24", "yuv420p"))
            .args("-f lavfi -i")
            .arg(format!(
                "aevalsrc=exprs={}:c=5.1(side):s=48000:d=2",
                tones(&[300, 500, 700, 90, 1700, 1900])
            ))
            .args("-frames:v 48 -map 0:v -map 1:a -c:v libx264 -qp 0 -preset ultrafast -c:a flac tones_51side.mkv"),
    )?;

    remove(
        dir,
        &[
            "pattern_av.mkv",
            "pattern_plain.mp4",
            "eng.srt",
            "eng.vtt",
            "deu.srt",
            "jpn.ass",
            "font.ttf",
            "chapters.txt",
        ],
    );
    Ok(())
}
