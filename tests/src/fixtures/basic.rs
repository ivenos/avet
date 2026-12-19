use std::path::Path;

use super::{HDR10, ff, remove, run};
use crate::case::{Tools, write};

const GRAIN_TABLE: &str = "filmgrn1
E 0 8125000 1 1000 1
\tp 1 7 0 8 0 1 128 192 256 120 200 250
\tsY 4 0 120 64 160 160 200 255 140
\tsCb 2 0 20 255 25
\tsCr 2 0 15 255 20
\tcY 10 -5 20 30
\tcCb 3 2 -1 4 8
\tcCr -2 1 3 5 6
E 8125000 14791667 1 2000 1
\tp 0 6 1 8 1 0 128 192 256 128 192 256
\tsY 3 0 140 128 200 255 160
\tsCb 0
\tsCr 0
\tcY
\tcCb 5
\tcCr -3
";

pub fn generate(dir: &Path, avet: &Tools) -> Result<(), String> {
    eprintln!("  sdr_noaudio.mkv");
    run(
        "sdr_noaudio.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=darkorange:size=640x360:rate=24 -t 10 -c:v libx264")
            .args("-preset ultrafast -pix_fmt yuv420p sdr_noaudio.mkv"),
    )?;

    eprintln!("  sdr_simple.mkv");
    run(
        "sdr_simple.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=darkblue:size=640x360:rate=24")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -t 10 -c:v libx264")
            .args("-preset ultrafast -pix_fmt yuv420p -c:a aac -b:a 96k")
            .args("-metadata:s:a:0 language=eng sdr_simple.mkv"),
    )?;

    eprintln!("  sdr_blackbars.mkv");
    run(
        "sdr_blackbars.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=white:size=640x360:rate=24")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -t 10")
            .args("-vf pad=640:480:0:60:black -c:v libx264 -preset ultrafast -pix_fmt yuv420p")
            .args("-c:a aac -b:a 96k sdr_blackbars.mkv"),
    )?;

    eprintln!("  sdr_720p.mkv");
    run(
        "sdr_720p.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=darkgreen:size=1280x720:rate=24")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -t 10 -c:v libx264")
            .args("-preset ultrafast -pix_fmt yuv420p -c:a aac -b:a 96k sdr_720p.mkv"),
    )?;

    eprintln!("  sdr_multiaudio.mkv");
    run(
        "sdr_multiaudio.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=purple:size=640x360:rate=24")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000")
            .args("-f lavfi -i sine=frequency=880:sample_rate=48000")
            .args("-f lavfi -i sine=frequency=220:sample_rate=48000 -t 10 -map 0:v -map 1:a")
            .args("-map 2:a -map 3:a -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a:0 aac")
            .args("-b:a:0 96k -metadata:s:a:0 language=eng -c:a:1 ac3 -b:a:1 192k")
            .args("-metadata:s:a:1 language=deu -c:a:2 aac -b:a:2 96k")
            .args("-metadata:s:a:2 language=jpn sdr_multiaudio.mkv"),
    )?;

    eprintln!("  sdr_untagged.mp4");
    // MP4, so ffprobe gives the untagged audio track the language "und" rather than no tag at all.
    // A whitelist must not strip it: that would leave a finished file with no audio.
    run(
        "sdr_untagged.mp4",
        ff(avet)
            .args("-f lavfi -i color=c=teal:size=640x360:rate=24")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -t 10 -map 0:v -map 1:a")
            .args("-c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac")
            .args("-b:a 96k sdr_untagged.mp4"),
    )?;

    eprintln!("  sdr_71audio.mkv");
    run(
        "sdr_71audio.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=navy:size=640x360:rate=24")
            .args("-f lavfi -i anullsrc=channel_layout=7.1:sample_rate=48000 -t 10 -map 0:v")
            .args("-map 1:a -c:v libx264 -preset ultrafast -pix_fmt yuv420p")
            .args("-c:a flac sdr_71audio.mkv"),
    )?;

    eprintln!("  sdr_named_audio.mkv");
    run(
        "sdr_named_audio.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=teal:size=640x360:rate=24")
            .args("-f lavfi -i anullsrc=channel_layout=5.1:sample_rate=48000 -t 10 -map 0:v")
            .args("-map 1:a -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a ac3")
            .args("-metadata:s:a:0")
            .arg("title=Deutsch Dolby Digital 5.1")
            .args("-metadata:s:a:0 language=deu sdr_named_audio.mkv"),
    )?;

    eprintln!("  sdr_subtitles.mkv");
    write(
        &dir.join("eng.srt"),
        "1\n00:00:01,000 --> 00:00:04,000\nEnglish subtitle text.\n\n",
    );
    write(
        &dir.join("deu.srt"),
        "1\n00:00:01,000 --> 00:00:04,000\nDeutscher Untertiteltext.\n\n",
    );
    run(
        "sdr_subtitles.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=darkcyan:size=640x360:rate=24")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -i eng.srt -i deu.srt -t 10")
            .args("-map 0:v -map 1:a -map 2:s -map 3:s -c:v libx264 -preset ultrafast")
            .args("-pix_fmt yuv420p -c:a aac -b:a 96k -c:s:0 srt -metadata:s:s:0 language=eng")
            .args("-c:s:1 srt -metadata:s:s:1 language=deu sdr_subtitles.mkv"),
    )?;
    remove(dir, &["eng.srt", "deu.srt"]);

    // AC-3 5.1 to encode, AAC flagged by its title to copy, and SRT that is forced, SDH and neither
    eprintln!("  sdr_flagged_tracks.mkv");
    run(
        "sdr_flagged_tracks.mkv",
        ff(avet)
            .args("-i sdr_named_audio.mkv -i sdr_subtitles.mkv -map 0:v -map 0:a -map 1:a")
            .args("-map 1:s:0 -map 1:s:1 -map 1:s:0 -c copy -metadata:s:a:1")
            .arg("title=Director's commentary")
            .args("-metadata:s:s:0 title=English -metadata:s:s:2 title=Plain")
            .args("-disposition:s:0 forced -disposition:s:1 hearing_impaired -disposition:s:2 0")
            .arg("sdr_flagged_tracks.mkv"),
    )?;

    eprintln!("  sdr_long.mkv");
    run(
        "sdr_long.mkv",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=640x360:rate=24")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -t 60 -c:v libx264")
            .args("-preset ultrafast -pix_fmt yuv420p -c:a aac -b:a 96k sdr_long.mkv"),
    )?;

    eprintln!("  sdr_vfr.mkv");
    run(
        "sdr_vfr.mkv",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x240:rate=60")
            .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -t 4 -vf")
            .arg(r"select='gte(t\,2)+not(mod(n\,2))'")
            .args("-fps_mode vfr -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac")
            .args("-b:a 96k sdr_vfr.mkv"),
    )?;

    eprintln!("  sdr_ffv1.mkv");
    run(
        "sdr_ffv1.mkv",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 24 -pix_fmt yuv420p")
            .args("-c:v ffv1 sdr_ffv1.mkv"),
    )?;

    // The table counts time in 100 ns: frames 0 to 19 get one grain model, 20 to 35 another, the rest none.
    eprintln!("  av1_grain.mkv");
    write(&dir.join("grain.tbl"), GRAIN_TABLE);
    run(
        "av1_grain.ivf",
        avet.cmd("sh").arg("-c").arg(
            "ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 48 -pix_fmt yuv420p -f yuv4mpegpipe - | SvtAv1EncApp --input - --preset 8 --crf 10 --fgs-table grain.tbl -b av1_grain.ivf",
        ),
    )?;
    run(
        "av1_grain.mkv",
        ff(avet).args("-i av1_grain.ivf -c copy av1_grain.mkv"),
    )?;
    remove(dir, &["grain.tbl", "av1_grain.ivf"]);

    eprintln!("  hdr10.mkv");
    run(
        "hdr10.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=gray:size=1280x720:rate=24 -t 10")
            .args("-vf format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc")
            .args("-c:v ffv1 hdr10.mkv"),
    )?;

    eprintln!("  hlg.mkv");
    run(
        "hlg.mkv",
        ff(avet)
            .args("-f lavfi -i color=c=gray:size=1280x720:rate=24 -t 10")
            .args("-vf format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc")
            .args("-c:v ffv1 hlg.mkv"),
    )?;

    eprintln!("  color_bt2020nc.mkv");
    run(
        "color_bt2020nc.mkv",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 24")
            .args("-vf format=yuv420p10le,setparams=colorspace=bt2020nc")
            .args("-c:v ffv1 color_bt2020nc.mkv"),
    )?;

    // Letterboxed, so the Dolby Vision active area has something to follow through a crop.
    // The enhancement layer has to share the base layer's GOP, hence the fixed one.
    let x265 = "log-level=error:bframes=4:keyint=24:scenecut=0";
    run(
        "dv_base.hevc",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=640x280:rate=24 -frames:v 48")
            .args("-vf pad=640:360:0:40:black,format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc")
            .args("-c:v libx265 -preset ultrafast -x265-params")
            .arg(format!("{x265}:{HDR10}"))
            .arg("dv_base.hevc"),
    )?;
    run(
        "dv_lead.hevc",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=640x280:rate=24 -frames:v 1")
            .args("-vf pad=640:360:0:40:black,format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc")
            .args("-c:v libx265 -preset ultrafast -x265-params")
            .arg(format!("{x265}:{HDR10}"))
            .arg("dv_lead.hevc"),
    )?;
    run(
        "dv_hlg.hevc",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=640x360:rate=24 -frames:v 48")
            .args("-vf format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc")
            .args("-c:v libx265 -preset ultrafast -x265-params")
            .arg(x265)
            .arg("dv_hlg.hevc"),
    )?;
    run(
        "dv_el.hevc",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 48 -pix_fmt yuv420p10le")
            .args("-c:v libx265 -preset ultrafast -x265-params")
            .arg(x265)
            .arg("dv_el.hevc"),
    )?;
    for part in ["24", "72"] {
        let name = format!("hdr10plus_part{part}.hevc");
        run(
            &name,
            ff(avet)
                .args("-f lavfi -i testsrc2=size=640x360:rate=24 -frames:v")
                .arg(part)
                .args("-vf format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc")
                .args("-c:v libx265 -preset ultrafast -x265-params")
                .arg(format!("{x265}:{HDR10}"))
                .arg(&name),
        )?;
    }
    Ok(())
}
