//! The assertions themselves: each has to catch a deliberately broken file and pass the intact one, or a green run proves nothing.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use avet_tests::{T, copy, mkdirs, nonempty, size, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

const X264: &str = "-c:v libx264 -qp 0 -preset ultrafast";

fn expect_fail(t: &T, what: &str, check: impl FnOnce()) {
    if t.caught(check).is_empty() {
        t.fail(format!("selftest: {what} went unnoticed"));
    }
}

fn expect_pass(t: &T, what: &str, check: impl FnOnce()) {
    let failures = t.caught(check);
    if !failures.is_empty() {
        t.fail(format!(
            "selftest: {what} failed on intact input: {}",
            failures.join("; ")
        ));
    }
}

/// A broken variant that was never written would make its `expect_fail` pass for nothing.
fn need(files: &[&Path]) {
    for file in files {
        assert!(
            nonempty(file),
            "selftest: could not build {}",
            file.display()
        );
    }
}

/// CHECK has to fail on no file at all and on a zero-byte one, where "none of this in there" is true of every property.
#[track_caller]
fn sweep(t: &T, check: impl Fn(&Path)) {
    let line = std::panic::Location::caller().line();
    for broken in ["missing.mkv", "empty.mkv"] {
        let file = t.dir.join(broken);
        if t.caught(|| check(&file)).is_empty() {
            t.fail(format!(
                "selftest: {broken} went unnoticed by the check on line {line}"
            ));
        }
    }
}

#[rstest]
fn every_assertion_catches_a_broken_file(t: T) {
    let w = |name: &str| t.dir.join(name);
    let src = t.fixture("pattern.mkv");
    let bars = t.fixture("pattern_bars.mkv");
    let vfr = t.fixture("pattern_vfr.mkv");
    let tones = t.fixture("tones_71.mkv");

    // frames: swapped, shifted and mis-cropped pictures
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0:v -vf")
        .arg("shuffleframes=0 1 2 3 5 4")
        .args(X264)
        .arg(w("swapped.mkv"))
        .output();
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0:v -vf trim=start_frame=1,setpts=PTS-STARTPTS,tpad=stop=1:stop_mode=clone")
        .args(X264)
        .arg(w("shifted.mkv"))
        .output();
    t.ff()
        .arg("-i")
        .arg(&bars)
        .args("-vf crop=640:276:0:46")
        .args(X264)
        .arg(w("crop46.mkv"))
        .output();
    need(&[&w("swapped.mkv"), &w("shifted.mkv"), &w("crop46.mkv")]);
    expect_pass(&t, "identical frames", || t.assert_frames_match(&src, &src));
    expect_fail(&t, "two swapped frames", || {
        t.assert_frames_match(&w("swapped.mkv"), &src)
    });
    expect_fail(&t, "every frame one late", || {
        t.assert_frames_match(&w("shifted.mkv"), &src)
    });
    expect_fail(&t, "a crop two lines low", || {
        t.assert_frames_match_with(&w("crop46.mkv"), &bars, "crop=640:276:0:44", 26.0)
    });
    expect_pass(&t, "the right crop", || {
        t.assert_frames_match_with(&w("crop46.mkv"), &bars, "crop=640:276:0:46", 26.0)
    });
    expect_fail(&t, "another frame count", || {
        t.assert_frames_match(&vfr, &src)
    });

    // frame times: one frame five milliseconds late
    let mut times = "# timestamp format v2\n".to_string();
    for frame in 0..240 {
        times.push_str(&format!(
            "{}\n",
            frame * 1000 / 24 + if frame == 100 { 5 } else { 0 }
        ));
    }
    write(&w("late.txt"), times);
    t.mkvmerge()
        .args("-q -o")
        .arg(w("late.mkv"))
        .arg("--timestamps")
        .arg(format!("0:{}", w("late.txt").display()))
        .arg(&src)
        .output();
    need(&[&w("late.mkv")]);
    expect_pass(&t, "unchanged frame times", || {
        t.assert_frame_times_match(&src, &src)
    });
    expect_fail(&t, "one late frame", || {
        t.assert_frame_times_match(&w("late.mkv"), &src)
    });

    // sync, packets, stream times, tracks, chapters, attachments
    let remux = |name: &str, options: &str| {
        t.mkvmerge()
            .args("-q -o")
            .arg(w(name))
            .args(options)
            .arg(&src)
            .output();
    };
    remux("audio40.mkv", "--sync 1:40");
    remux("audio15.mkv", "--sync 1:15");
    remux("sub100.mkv", "--sync 3:100");
    remux("sub3.mkv", "--sync 3:3");
    remux("chapters50.mkv", "--chapter-sync 50");
    remux("chapters3.mkv", "--chapter-sync 3");
    remux("nochapters.mkv", "--no-chapters");
    remux("flag.mkv", "--default-track-flag 1:no");
    remux("title.mkv", "--track-name 1:Commentary");
    write(&w("font.ttf"), vec![0u8; 4096]);
    t.mkvmerge()
        .args("-q -o")
        .arg(w("attachment.mkv"))
        .arg("--no-attachments")
        .arg(&src)
        .args("--attachment-mime-type font/ttf --attach-file")
        .arg(w("font.ttf"))
        .output();
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0 -c copy -c:a:0 flac -compression_level 0")
        .arg(w("reflac.mkv"))
        .output();
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0 -c copy -c:a:0 flac -filter:a:0 volume=0.99")
        .arg(w("quieter.mkv"))
        .output();
    need(&[
        &w("audio40.mkv"),
        &w("audio15.mkv"),
        &w("sub100.mkv"),
        &w("sub3.mkv"),
        &w("chapters50.mkv"),
        &w("chapters3.mkv"),
        &w("nochapters.mkv"),
        &w("flag.mkv"),
        &w("title.mkv"),
        &w("attachment.mkv"),
        &w("reflac.mkv"),
        &w("quieter.mkv"),
    ]);
    expect_pass(&t, "audio in sync", || t.assert_av_sync(&src, &src, 0));
    expect_fail(&t, "audio 40 ms late", || {
        t.assert_av_sync(&w("audio40.mkv"), &src, 0)
    });
    expect_fail(&t, "audio 15 ms late", || {
        t.assert_av_sync(&w("audio15.mkv"), &src, 0)
    });
    expect_pass(&t, "the second track against the first", || {
        t.assert_av_sync_with(&src, &src, 1, 0)
    });
    expect_fail(&t, "the late track against another one", || {
        t.assert_av_sync_with(&w("audio40.mkv"), &src, 0, 1)
    });
    expect_pass(&t, "identical packets", || {
        t.assert_packets_identical(&src, "a:0", &src, "a:0")
    });
    expect_fail(&t, "re-encoded packets", || {
        t.assert_packets_identical(&w("reflac.mkv"), "a:0", &src, "a:0")
    });
    expect_pass(&t, "same samples", || {
        t.assert_audio_samples_identical(&w("reflac.mkv"), &src, 0)
    });
    expect_fail(&t, "quieter samples", || {
        t.assert_audio_samples_identical(&w("quieter.mkv"), &src, 0)
    });
    expect_pass(&t, "subtitles on time", || {
        t.assert_stream_times_match(&src, "s:0", &src, "s:0")
    });
    expect_fail(&t, "subtitles 100 ms late", || {
        t.assert_stream_times_match(&w("sub100.mkv"), "s:0", &src, "s:0")
    });
    expect_fail(&t, "subtitles 3 ms late", || {
        t.assert_stream_times_match(&w("sub3.mkv"), "s:0", &src, "s:0")
    });
    expect_pass(&t, "same tracks", || t.assert_tracks_match(&src, &src, "a"));
    expect_fail(&t, "a lost default flag", || {
        t.assert_tracks_match(&w("flag.mkv"), &src, "a")
    });
    expect_fail(&t, "another track title", || {
        t.assert_tracks_match(&w("title.mkv"), &src, "a")
    });
    expect_pass(&t, "same chapters", || t.assert_chapters_match(&src, &src));
    expect_fail(&t, "chapters 50 ms late", || {
        t.assert_chapters_match(&w("chapters50.mkv"), &src)
    });
    expect_fail(&t, "chapters 3 ms late", || {
        t.assert_chapters_match(&w("chapters3.mkv"), &src)
    });
    expect_fail(&t, "no chapters", || {
        t.assert_chapters_match(&w("nochapters.mkv"), &src)
    });
    let chapters = |name: &str, last_title: &str| {
        let list = w(&format!("{name}.txt"));
        write(
            &list,
            format!(
                "CHAPTER01=00:00:00.000\nCHAPTER01NAME=Opening\nCHAPTER02=00:00:03.500\nCHAPTER02NAME=Middle\nCHAPTER03=00:00:07.250\nCHAPTER03NAME={last_title}\n"
            ),
        );
        let file = w(&format!("{name}.mkv"));
        t.mkvmerge()
            .args("-q -o")
            .arg(&file)
            .args("--no-chapters --chapters")
            .arg(&list)
            .arg(&src)
            .output();
        need(&[&file]);
        file
    };
    let retitled = chapters("retitled", "The Finish");
    let comma_one = chapters("comma_one", "Act One, Scene One");
    let comma_two = chapters("comma_two", "Act One, Scene Two");
    expect_pass(&t, "the same chapters again", || {
        t.assert_chapters_match(&comma_one, &comma_one)
    });
    expect_fail(&t, "another second word in a title", || {
        t.assert_chapters_match(&retitled, &src)
    });
    expect_fail(&t, "a title differing after a comma", || {
        t.assert_chapters_match(&comma_two, &comma_one)
    });
    expect_pass(&t, "same attachments", || {
        t.assert_attachments_match(&src, &src)
    });
    expect_fail(&t, "a changed attachment", || {
        t.assert_attachments_match(&w("attachment.mkv"), &src)
    });

    // a corrupted stream, a swapped channel, changed bytes
    copy(&src, &w("corrupt.mkv"));
    // A single block of random bytes still decodes cleanly about once in 200 runs.
    let corrupt_size = size(&w("corrupt.mkv"));
    let mut random = std::fs::File::open("/dev/urandom").expect("/dev/urandom");
    let mut corrupt = std::fs::OpenOptions::new()
        .write(true)
        .open(w("corrupt.mkv"))
        .expect("corrupt.mkv");
    for part in 1..=3 {
        let mut noise = [0u8; 4096];
        random.read_exact(&mut noise).expect("random bytes");
        corrupt
            .seek(SeekFrom::Start(corrupt_size * part / 4))
            .expect("seek");
        corrupt.write_all(&noise).expect("write");
    }
    drop(corrupt);
    t.ff().arg("-i").arg(&tones).args("-map 0 -c:v copy -c:a flac -af pan=7.1|FL=FR|FR=FL|FC=FC|LFE=LFE|BL=BL|BR=BR|SL=SL|SR=SR").arg(w("swapped_lr.mkv")).output();
    need(&[&w("corrupt.mkv"), &w("swapped_lr.mkv")]);
    let tones_71 = [300, 500, 700, 90, 1100, 1300, 1700, 1900];
    expect_pass(&t, "a clean decode", || t.assert_decodes_cleanly(&src));
    expect_fail(&t, "corrupted packets", || {
        t.assert_decodes_cleanly(&w("corrupt.mkv"))
    });
    expect_pass(&t, "channels in place", || {
        t.assert_channel_frequencies(&tones, 0, &tones_71)
    });
    expect_fail(&t, "left and right swapped", || {
        t.assert_channel_frequencies(&w("swapped_lr.mkv"), 0, &tones_71)
    });
    t.ff().arg("-i").arg(&tones).args("-map 0:a:0 -af pan=7.1|c0=c0|c1=c1|c3=c3|c4=c4|c5=c5|c6=c6|c7=c7 -c:a libopus -mapping_family 1 -b:a 256k").arg(w("silent_fc.mkv")).output();
    need(&[&w("silent_fc.mkv")]);
    expect_pass(&t, "a silent channel through Opus", || {
        t.assert_channel_frequencies(
            &w("silent_fc.mkv"),
            0,
            &[300, 500, 0, 90, 1100, 1300, 1700, 1900],
        )
    });
    expect_fail(&t, "a tone where it is silent", || {
        t.assert_channel_frequencies(&w("silent_fc.mkv"), 0, &tones_71)
    });
    expect_pass(&t, "same bytes", || t.assert_same_bytes(&src, &src));
    expect_fail(&t, "changed bytes", || {
        t.assert_same_bytes(&w("corrupt.mkv"), &src)
    });

    // pictures bit for bit, subtitle events, chunk keyframes, samples cut short
    write(
        &w("one_chunk.json"),
        r#"[{"index":0,"start_frame":0,"end_frame":239}]"#,
    );
    write(
        &w("two_chunks.json"),
        r#"[{"index":0,"start_frame":0,"end_frame":99},{"index":1,"start_frame":100,"end_frame":239}]"#,
    );
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0:a:0 -af atrim=end_sample=479960 -c:a flac")
        .arg(w("short40.mkv"))
        .output();
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0:a:0 -af apad=pad_len=4800 -c:a flac")
        .arg(w("long4800.mkv"))
        .output();
    need(&[&w("short40.mkv"), &w("long4800.mkv")]);
    expect_pass(&t, "the same pictures", || {
        t.assert_frames_identical(&src, &src)
    });
    expect_fail(&t, "two swapped pictures", || {
        t.assert_frames_identical(&w("swapped.mkv"), &src)
    });
    expect_pass(&t, "subtitles shown on time", || {
        t.assert_subtitle_events_match(&src, "s:0", &src, "s:0")
    });
    expect_fail(&t, "subtitles 100 ms late", || {
        t.assert_subtitle_events_match(&w("sub100.mkv"), "s:0", &src, "s:0")
    });
    expect_fail(&t, "subtitles shown 3 ms late", || {
        t.assert_subtitle_events_match(&w("sub3.mkv"), "s:0", &src, "s:0")
    });
    write(
        &w("garbled.srt"),
        "1\n00:00:01,000 --> 00:00:02,500\nFirst line.\n\n2\n00:00:04,000 --> 00:00:06,042\nGarbled line.\n\n",
    );
    t.mkvmerge()
        .args("-q -o")
        .arg(w("garbled_subs.mkv"))
        .arg("--no-subtitles")
        .arg(&src)
        .args("--language 0:eng")
        .arg(w("garbled.srt"))
        .output();
    write(
        &w("longer.srt"),
        "1\n00:00:01,000 --> 00:00:02,600\nFirst line.\n\n2\n00:00:04,000 --> 00:00:06,042\nSecond line.\n\n",
    );
    t.mkvmerge()
        .args("-q -o")
        .arg(w("longer_subs.mkv"))
        .arg("--no-subtitles")
        .arg(&src)
        .args("--language 0:eng")
        .arg(w("longer.srt"))
        .output();
    need(&[&w("garbled_subs.mkv"), &w("longer_subs.mkv")]);
    let text_mp4 = t.fixture("subs_text.mp4");
    let bitmap = t.fixture("subs_bitmap.mkv");
    let m2ts = t.fixture("subs_bitmap.m2ts");
    expect_fail(&t, "another text at the same time", || {
        t.assert_subtitle_events_match(&w("garbled_subs.mkv"), "s:0", &src, "s:0")
    });
    expect_fail(&t, "a subtitle shown 100 ms longer", || {
        t.assert_subtitle_events_match(&w("longer_subs.mkv"), "s:0", &src, "s:0")
    });
    expect_fail(&t, "another text from the first picture on", || {
        t.assert_subtitle_events_match_from_picture(&w("garbled_subs.mkv"), "s:0", &src, "s:0")
    });
    expect_pass(&t, "the same text from the first picture on", || {
        t.assert_subtitle_events_match_from_picture(&src, "s:0", &src, "s:0")
    });
    expect_pass(&t, "the same text from MP4", || {
        t.assert_subtitle_events_match(&text_mp4, "s:0", &src, "s:0")
    });
    expect_pass(&t, "bitmap subtitles, no text to read", || {
        t.assert_subtitle_events_match(&bitmap, "s:0", &bitmap, "s:0")
    });
    expect_pass(&t, "bitmap subtitles in an M2TS", || {
        t.assert_subtitle_events_match(&m2ts, "s:0", &m2ts, "s:0")
    });
    expect_pass(&t, "a chunk on a keyframe", || {
        t.assert_keyframes_at_chunks(&src, &w("one_chunk.json"))
    });
    expect_fail(&t, "a chunk without one", || {
        t.assert_keyframes_at_chunks(&src, &w("two_chunks.json"))
    });
    write(&w("no_chunks.json"), "[]");
    expect_fail(&t, "a list with no chunk", || {
        t.assert_keyframes_at_chunks(&src, &w("no_chunks.json"))
    });
    expect_fail(&t, "40 samples short", || {
        t.assert_audio_samples_identical(&w("short40.mkv"), &src, 0)
    });
    expect_fail(&t, "40 samples short, 4800 too many allowed", || {
        t.assert_audio_samples_identical_with(&w("short40.mkv"), &src, 0, 0, 4800)
    });
    expect_fail(&t, "4800 samples too many", || {
        t.assert_audio_samples_identical(&w("long4800.mkv"), &src, 0)
    });
    expect_pass(&t, "4800 samples too many, allowed", || {
        t.assert_audio_samples_identical_with(&w("long4800.mkv"), &src, 0, 0, 4800)
    });
    expect_fail(&t, "4800 samples too many, 4000 allowed", || {
        t.assert_audio_samples_identical_with(&w("long4800.mkv"), &src, 0, 0, 4000)
    });

    // scene lists: a gap, an overlap, a late start, a short chunk
    write(
        &w("gap.json"),
        r#"[{"index":0,"start_frame":0,"end_frame":99},{"index":1,"start_frame":120,"end_frame":239}]"#,
    );
    write(
        &w("overlap.json"),
        r#"[{"index":0,"start_frame":0,"end_frame":99},{"index":1,"start_frame":90,"end_frame":239}]"#,
    );
    write(
        &w("late.json"),
        r#"[{"index":0,"start_frame":4,"end_frame":239}]"#,
    );
    write(
        &w("backwards.json"),
        r#"[{"index":0,"start_frame":0,"end_frame":99},{"index":1,"start_frame":100,"end_frame":50}]"#,
    );
    write(
        &w("short.json"),
        r#"[{"index":0,"start_frame":0,"end_frame":9},{"index":1,"start_frame":10,"end_frame":239}]"#,
    );
    expect_pass(&t, "a gapless scene list", || {
        t.assert_scenes_cover(&w("one_chunk.json"))
    });
    expect_pass(&t, "two gapless chunks", || {
        t.assert_scenes_cover(&w("two_chunks.json"))
    });
    expect_fail(&t, "a gap between chunks", || {
        t.assert_scenes_cover(&w("gap.json"))
    });
    expect_fail(&t, "two chunks overlapping", || {
        t.assert_scenes_cover(&w("overlap.json"))
    });
    expect_fail(&t, "a list starting late", || {
        t.assert_scenes_cover(&w("late.json"))
    });
    expect_fail(&t, "a chunk ending before it starts", || {
        t.assert_scenes_cover(&w("backwards.json"))
    });
    expect_fail(&t, "a missing scene list", || {
        t.assert_scenes_cover(&w("missing.json"))
    });
    expect_fail(&t, "an empty scene list", || {
        t.assert_scenes_cover(&w("no_chunks.json"))
    });
    expect_pass(&t, "chunks of 100 frames", || {
        t.assert_min_chunk_frames(&w("two_chunks.json"), 100)
    });
    expect_fail(&t, "a ten-frame chunk", || {
        t.assert_min_chunk_frames(&w("short.json"), 24)
    });
    expect_pass(&t, "a short last chunk", || {
        t.assert_min_chunk_frames(&w("gap.json"), 100)
    });
    expect_pass(&t, "chunks of 140 frames", || {
        t.assert_max_chunk_frames(&w("two_chunks.json"), 140)
    });
    expect_fail(&t, "a chunk 40 frames over", || {
        t.assert_max_chunk_frames(&w("two_chunks.json"), 100)
    });
    expect_fail(&t, "a long last chunk", || {
        t.assert_max_chunk_frames(&w("short.json"), 100)
    });

    // frame counts, stream values and track flags
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0:a:0 -c copy")
        .arg(w("audio_only.mkv"))
        .output();
    need(&[&w("audio_only.mkv")]);
    expect_pass(&t, "the frame count", || t.assert_video_frames(&src, 240));
    expect_fail(&t, "240 frames too many", || {
        t.assert_video_frames(&vfr, 240)
    });
    expect_fail(&t, "counting an absent file", || {
        t.assert_video_frames(&w("missing.mkv"), 240)
    });
    expect_pass(&t, "the pixel format", || {
        t.assert_stream_value(&src, "v:0", "stream=pix_fmt", "yuv420p")
    });
    expect_fail(&t, "the wrong one", || {
        t.assert_stream_value(&src, "v:0", "stream=pix_fmt", "yuv420p10le")
    });
    expect_fail(&t, "no expected value", || {
        t.assert_stream_value(&src, "v:0", "stream_side_data=rotation", "")
    });
    expect_pass(&t, "no rotation, spelled out", || {
        t.assert_stream_value(&src, "v:0", "stream_side_data=rotation", "-")
    });
    expect_fail(&t, "no rotation in no file", || {
        t.assert_stream_value(&w("missing.mkv"), "v:0", "stream_side_data=rotation", "-")
    });
    expect_fail(&t, "no rotation without video", || {
        t.assert_stream_value(
            &w("audio_only.mkv"),
            "v:0",
            "stream_side_data=rotation",
            "-",
        )
    });
    expect_pass(&t, "a stream that is there", || {
        t.assert_has_stream(&src, "v:0");
    });
    expect_fail(&t, "one that is not", || {
        t.assert_has_stream(&w("audio_only.mkv"), "v:0");
    });
    expect_fail(&t, "one in no file", || {
        t.assert_has_stream(&w("missing.mkv"), "v:0");
    });
    expect_pass(&t, "language and flags", || {
        t.assert_track_flags_match(&src, &src, "a")
    });
    expect_fail(&t, "a lost default flag", || {
        t.assert_track_flags_match(&w("flag.mkv"), &src, "a")
    });

    // HDR static metadata and the dynamic side data
    // WHITE_POINT, LUMINANCE and MAX_CLL are in x265's units of 1/50000 and 0.0001 cd/m2.
    let hdr10 = |name: &str,
                 white_point: (f64, f64),
                 luminance: (f64, f64),
                 max_cll: (u32, u32)| {
        let encode = w(&format!("x265_{name}.mkv"));
        let params = format!(
            "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP({},{})L({},{}):max-cll={},{}",
            white_point.0, white_point.1, luminance.0, luminance.1, max_cll.0, max_cll.1
        );
        t.ff()
            .args("-f lavfi -i color=c=gray:size=64x64:rate=24 -frames:v 2 -pix_fmt yuv420p10le")
            .args("-vf setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc")
            .args("-c:v libx265 -x265-params")
            .arg(params)
            .arg(&encode)
            .output();
        // ffmpeg's Matroska muxer writes no mastering display for a libx265 encode.
        let file = w(&format!("{name}.mkv"));
        t.mkvmerge()
            .args("-q -o")
            .arg(&file)
            .args("--chromaticity-coordinates 0:0.68,0.32,0.265,0.69,0.15,0.06 --white-colour-coordinates")
            .arg(format!("0:{},{}", white_point.0 / 50000.0, white_point.1 / 50000.0))
            .arg("--max-luminance")
            .arg(format!("0:{}", luminance.0 / 10000.0))
            .arg("--min-luminance")
            .arg(format!("0:{}", luminance.1 / 10000.0))
            .arg("--max-content-light")
            .arg(format!("0:{}", max_cll.0))
            .arg("--max-frame-light")
            .arg(format!("0:{}", max_cll.1))
            .arg(&encode)
            .output();
        need(&[&file]);
        file
    };
    let mastered = hdr10(
        "wp15636,16451",
        (15636.0, 16451.0),
        (10000000.0, 5.0),
        (1017, 391),
    );
    let white_point = hdr10(
        "wp15635,16450",
        (15635.0, 16450.0),
        (10000000.0, 5.0),
        (1017, 391),
    );
    let max_luminance = hdr10(
        "max_luminance",
        (15636.0, 16451.0),
        (10010000.0, 5.0),
        (1017, 391),
    );
    let min_luminance = hdr10(
        "min_luminance",
        (15636.0, 16451.0),
        (10000000.0, 6.0),
        (1017, 391),
    );
    let max_cll = hdr10(
        "max_cll",
        (15636.0, 16451.0),
        (10000000.0, 5.0),
        (1018, 391),
    );
    let max_fall = hdr10(
        "max_fall",
        (15636.0, 16451.0),
        (10000000.0, 5.0),
        (1017, 392),
    );
    expect_pass(&t, "the same mastering display", || {
        t.assert_hdr_static_match(&mastered, &mastered)
    });
    // One unit of x265's 1/50000 grid: exactly what rounding to four decimals costs.
    expect_fail(&t, "a white point off by one", || {
        t.assert_hdr_static_match(&white_point, &mastered)
    });
    expect_fail(&t, "a peak luminance 1 cd/m2 high", || {
        t.assert_hdr_static_match(&max_luminance, &mastered)
    });
    expect_fail(&t, "a minimum luminance 0.0001 cd/m2 high", || {
        t.assert_hdr_static_match(&min_luminance, &mastered)
    });
    expect_fail(&t, "MaxCLL one high", || {
        t.assert_hdr_static_match(&max_cll, &mastered)
    });
    expect_fail(&t, "MaxFALL one high", || {
        t.assert_hdr_static_match(&max_fall, &mastered)
    });
    expect_fail(&t, "a source with no metadata", || {
        t.assert_hdr_static_match(&src, &src)
    });

    let dv = t.fixture("dv81_hdr10plus.mkv");
    let sparse = t.fixture("hdr10plus_sparse.mkv");
    let anchors = t.fixture("hdr10plus_anchors.mkv");
    expect_pass(&t, "HDR10+ on every frame", || {
        t.assert_frames_with_side_data(&dv, "SMPTE2094-40", 48)
    });
    expect_fail(&t, "one frame too few", || {
        t.assert_frames_with_side_data(&dv, "SMPTE2094-40", 47)
    });
    expect_fail(&t, "frames carrying none", || {
        t.assert_frames_with_side_data(&src, "SMPTE2094-40", 48)
    });
    expect_fail(&t, "none without video", || {
        t.assert_frames_with_side_data(&w("audio_only.mkv"), "Dolby Vision", 0)
    });
    t.ff()
        .arg("-i")
        .arg(&dv)
        .args("-map 0:v -c copy -bsf:v noise=amount=1")
        .arg(w("garbled.mkv"))
        .output();
    need(&[&w("garbled.mkv")]);
    expect_fail(&t, "none in frames that never decode", || {
        t.assert_frames_with_side_data(&w("garbled.mkv"), "Dolby Vision", 0)
    });
    expect_pass(&t, "HDR10+ values as in the source", || {
        t.assert_hdr10plus_matches(&dv, &dv)
    });
    expect_fail(&t, "another sequence of them", || {
        t.assert_hdr10plus_matches(&sparse, &dv)
    });
    expect_fail(&t, "none at all", || t.assert_hdr10plus_matches(&src, &dv));
    need(&[&anchors]);
    if t.hdr10plus_average_rgb(&anchors) != t.hdr10plus_average_rgb(&dv) {
        t.fail(
            "selftest: hdr10plus_anchors.mkv should differ from its source in the tone curve alone",
        );
    }
    expect_fail(&t, "another tone curve, the same AverageRGB", || {
        t.assert_hdr10plus_matches(&anchors, &dv)
    });
    let shifted = t.fixture("dv81_shifted.mkv");
    need(&[&shifted]);
    expect_pass(&t, "Dolby Vision as in the source", || {
        t.assert_dovi_matches(&dv, &dv)
    });
    expect_fail(&t, "the same RPUs one frame early", || {
        t.assert_dovi_matches(&shifted, &dv)
    });
    expect_fail(&t, "no Dolby Vision at all", || {
        t.assert_dovi_matches(&src, &dv)
    });
    expect_fail(&t, "a reference without any", || {
        t.assert_dovi_matches(&dv, &src)
    });
    expect_pass(&t, "the Dolby Vision record", || {
        t.assert_dovi_record(&dv, "8,1")
    });
    expect_fail(&t, "the wrong profile", || {
        t.assert_dovi_record(&dv, "10,1")
    });
    expect_fail(&t, "no record at all", || t.assert_dovi_record(&src, "8,1"));
    expect_fail(&t, "no record without video", || {
        t.assert_dovi_record(&w("audio_only.mkv"), "")
    });

    expect_pass(&t, "seeks landing correctly", || {
        t.assert_seeks_land_on_frames(&src)
    });
    t.ff()
        .arg("-i")
        .arg(&src)
        .args("-map 0:v:0")
        .args(X264)
        .args("-g 10 -bf 0")
        .arg(w("gop10.mkv"))
        .output();
    t.mkvmerge()
        .args("-q -o")
        .arg(w("cues_everywhere.mkv"))
        .args("--cues 0:all")
        .arg(w("gop10.mkv"))
        .output();
    need(&[&w("cues_everywhere.mkv")]);
    expect_pass(&t, "the same GOPs with keyframe cues", || {
        t.assert_seeks_land_on_frames(&w("gop10.mkv"))
    });
    expect_fail(&t, "seeks landing late", || {
        t.assert_seeks_land_on_frames(&w("cues_everywhere.mkv"))
    });

    // the plain ffprobe assertions the suites lean on most
    // pattern.mkv: 320x180 h264, flac "English" (eng, stereo) and aac "Kommentar" (ger),
    // three subtitle tracks eng/ger/jpn, an attachment and three chapters.
    write(&w("empty.mkv"), "");
    mkdirs(&w("adir"));
    expect_pass(&t, "a file that is there", || t.assert_file_exists(&src));
    expect_fail(&t, "a file that is not", || {
        t.assert_file_exists(&w("missing.mkv"))
    });
    expect_pass(&t, "a file with content", || t.assert_file_nonempty(&src));
    expect_fail(&t, "a zero-byte file", || {
        t.assert_file_nonempty(&w("empty.mkv"))
    });
    expect_pass(&t, "an absent file", || {
        t.assert_file_not_exists(&w("missing.mkv"))
    });
    expect_fail(&t, "a file that exists", || t.assert_file_not_exists(&src));
    expect_pass(&t, "a directory", || t.assert_dir_exists(&w("adir")));
    expect_fail(&t, "a missing directory", || {
        t.assert_dir_exists(&w("nodir"))
    });
    expect_pass(&t, "no such directory", || {
        t.assert_dir_not_exists(&w("nodir"))
    });
    expect_fail(&t, "a directory that is there", || {
        t.assert_dir_not_exists(&w("adir"))
    });

    expect_pass(&t, "a readable file", || {
        t.assert_probeable(&src);
    });
    expect_fail(&t, "a zero-byte one", || {
        t.assert_probeable(&w("empty.mkv"));
    });
    expect_fail(&t, "one ffprobe rejects", || {
        t.assert_probeable(&w("font.ttf"));
    });

    expect_pass(&t, "two audio tracks", || {
        t.assert_audio_track_count(&src, 2)
    });
    expect_fail(&t, "counting three", || t.assert_audio_track_count(&src, 3));
    expect_pass(&t, "the audio codec", || {
        t.assert_audio_codec(&src, 0, "flac")
    });
    expect_fail(&t, "the wrong codec", || {
        t.assert_audio_codec(&src, 0, "opus")
    });
    expect_pass(&t, "the channel count", || {
        t.assert_audio_channels(&src, 0, 2)
    });
    expect_fail(&t, "the wrong count", || {
        t.assert_audio_channels(&src, 0, 6)
    });
    expect_pass(&t, "the audio language", || {
        t.assert_audio_language(&src, 1, "ger")
    });
    expect_fail(&t, "the wrong language", || {
        t.assert_audio_language(&src, 1, "jpn")
    });
    expect_pass(&t, "the track title", || {
        t.assert_audio_title(&src, 0, "English")
    });
    expect_fail(&t, "the wrong title", || {
        t.assert_audio_title(&src, 0, "Deutsch")
    });

    expect_pass(&t, "three subtitle tracks", || {
        t.assert_subtitle_track_count(&src, 3)
    });
    expect_fail(&t, "counting two", || {
        t.assert_subtitle_track_count(&src, 2)
    });
    expect_pass(&t, "the subtitle language", || {
        t.assert_subtitle_language(&src, 2, "jpn")
    });
    expect_fail(&t, "the wrong one", || {
        t.assert_subtitle_language(&src, 2, "eng")
    });

    expect_pass(&t, "the video codec", || t.assert_video_codec(&src, "h264"));
    expect_fail(&t, "the wrong codec", || t.assert_video_codec(&src, "av1"));
    expect_pass(&t, "the video height", || t.assert_video_height(&src, 180));
    expect_fail(&t, "the wrong height", || t.assert_video_height(&src, 1080));
    expect_pass(&t, "the pixel format again", || {
        t.assert_video_pix_fmt(&src, "yuv420p")
    });
    expect_fail(&t, "a ten-bit one", || {
        t.assert_video_pix_fmt(&src, "yuv420p10le")
    });

    let hlg = t.fixture("hlg.mkv");
    expect_pass(&t, "the HLG transfer", || {
        t.assert_color_transfer(&hlg, "arib-std-b67")
    });
    expect_fail(&t, "PQ instead", || {
        t.assert_color_transfer(&hlg, "smpte2084")
    });
    expect_pass(&t, "the BT.2020 primaries", || {
        t.assert_color_primaries(&hlg, "bt2020")
    });
    expect_fail(&t, "BT.709 instead", || {
        t.assert_color_primaries(&hlg, "bt709")
    });

    let gray_av1 = || {
        t.ff().args("-f lavfi -i color=c=gray:size=64x64:rate=24 -frames:v 4 -pix_fmt yuv420p10le -c:v libsvtav1 -preset 12")
    };
    let tagged = "--chromaticity-coordinates 0:0.68,0.32,0.265,0.69,0.15,0.06 --white-colour-coordinates 0:0.31272,0.32902 \
                  --max-luminance 0:1000 --min-luminance 0:0.0005 --max-content-light 0:1017 --max-frame-light 0:391";
    gray_av1()
        .args("-vf setparams=color_trc=arib-std-b67:color_primaries=bt2020:colorspace=bt2020nc")
        .arg(w("hlg_av1.mkv"))
        .output();
    gray_av1().arg(w("untagged.ivf")).output();
    t.mkvmerge()
        .args("-q -o")
        .arg(w("tags_only.mkv"))
        .args("--colour-transfer-characteristics 0:18 --colour-primaries 0:9")
        .args(tagged)
        .arg(w("untagged.ivf"))
        .output();
    need(&[&w("hlg_av1.mkv"), &w("tags_only.mkv")]);
    expect_pass(&t, "HLG in the AV1 bitstream too", || {
        t.assert_color_transfer(&w("hlg_av1.mkv"), "arib-std-b67")
    });
    expect_fail(&t, "HLG in Matroska alone", || {
        t.assert_color_transfer(&w("tags_only.mkv"), "arib-std-b67")
    });
    expect_fail(&t, "BT.2020 in Matroska alone", || {
        t.assert_color_primaries(&w("tags_only.mkv"), "bt2020")
    });
    expect_fail(&t, "HDR10 in Matroska alone", || {
        t.assert_hdr_static_match(&w("tags_only.mkv"), &mastered)
    });
    expect_pass(&t, "a color entry by name", || {
        t.assert_color_value(&w("hlg_av1.mkv"), "color_space", "bt2020nc")
    });
    expect_fail(&t, "another value for it", || {
        t.assert_color_value(&w("hlg_av1.mkv"), "color_space", "bt709")
    });
    gray_av1()
        .args("-vf setparams=color_trc=smpte2084:color_primaries=bt2020:colorspace=bt2020nc")
        .args("-svtav1-params mastering-display=G(0.265,0.69)B(0.15,0.06)R(0.68,0.32)WP(0.31272,0.32902)L(1000,0.0005):content-light=1017,391")
        .arg(w("hdr10.ivf"))
        .output();
    t.mkvmerge()
        .args("-q -o")
        .arg(w("bitstream_only.mkv"))
        .arg(w("hdr10.ivf"))
        .output();
    t.mkvmerge()
        .args("-q -o")
        .arg(w("hdr10_av1.mkv"))
        .args("--colour-transfer-characteristics 0:16 --colour-primaries 0:9")
        .args(tagged)
        .arg(w("hdr10.ivf"))
        .output();
    need(&[&w("bitstream_only.mkv"), &w("hdr10_av1.mkv")]);
    expect_pass(&t, "PQ in Matroska and the AV1 bitstream", || {
        t.assert_color_transfer(&w("hdr10_av1.mkv"), "smpte2084")
    });
    expect_fail(&t, "PQ in the AV1 bitstream alone", || {
        t.assert_color_transfer(&w("bitstream_only.mkv"), "smpte2084")
    });
    expect_pass(&t, "HDR10 in Matroska and the AV1 bitstream", || {
        t.assert_hdr_static_match(&w("hdr10_av1.mkv"), &mastered)
    });
    expect_fail(&t, "HDR10 in the AV1 bitstream alone", || {
        t.assert_hdr_static_match(&w("bitstream_only.mkv"), &mastered)
    });
    // A bitstream that cannot be pulled out is not one that agrees.
    t.lose_bitstreams(true);
    expect_fail(&t, "a bitstream that cannot be read", || {
        t.assert_color_transfer(&w("hlg_av1.mkv"), "arib-std-b67")
    });
    t.lose_bitstreams(false);

    t.mkvmerge()
        .args("-q -o")
        .arg(w("bcp47.mkv"))
        .args("--language 1:en-GB --language 2:de-CH")
        .arg(&src)
        .output();
    need(&[&w("bcp47.mkv")]);
    expect_pass(&t, "the BCP 47 tags", || {
        t.assert_bcp47_languages(&w("bcp47.mkv"), "und en-GB de-CH en de ja")
    });
    expect_fail(&t, "their ISO 639-2 base", || {
        t.assert_bcp47_languages(&src, "und en-GB de-CH en de ja")
    });

    t.set_logs("[test] encoding: 4 chunks\n[test] audio track 0: eng aac stereo (lossy) -> Opus 128k\n[test] done".to_string());
    expect_pass(&t, "a line that is logged", || {
        t.assert_log_contains("4 chunks")
    });
    expect_fail(&t, "a line that is not", || {
        t.assert_log_contains("job failed")
    });
    expect_pass(&t, "a line that is absent", || {
        t.assert_log_not_contains("job failed")
    });
    expect_fail(&t, "a line that is present", || {
        t.assert_log_not_contains("4 chunks")
    });
    expect_pass(&t, "a pattern with a dash", || {
        t.assert_log_contains("-> Opus 128k")
    });
    expect_fail(&t, "and its absence", || {
        t.assert_log_not_contains("-> Opus 128k")
    });
    t.set_logs(String::new());

    // A file no seek can read at all must not pass as "every seek landed".
    expect_fail(&t, "seeking in nothing", || {
        t.assert_seeks_land_on_frames(&w("missing.mkv"))
    });

    sweep(&t, |file| t.assert_file_nonempty(file));
    sweep(&t, |file| {
        t.assert_probeable(file);
    });
    sweep(&t, |file| t.assert_audio_track_count(file, 2));
    sweep(&t, |file| t.assert_audio_codec(file, 0, "flac"));
    sweep(&t, |file| t.assert_audio_channels(file, 0, 2));
    sweep(&t, |file| t.assert_audio_language(file, 1, "ger"));
    sweep(&t, |file| t.assert_audio_title(file, 0, "English"));
    sweep(&t, |file| t.assert_subtitle_track_count(file, 3));
    sweep(&t, |file| t.assert_subtitle_language(file, 2, "jpn"));
    sweep(&t, |file| {
        t.assert_bcp47_languages(file, "und en-GB de-CH en de ja")
    });
    sweep(&t, |file| t.assert_video_codec(file, "h264"));
    sweep(&t, |file| t.assert_video_height(file, 180));
    sweep(&t, |file| t.assert_video_pix_fmt(file, "yuv420p"));
    sweep(&t, |file| t.assert_video_frames(file, 240));
    sweep(&t, |file| {
        t.assert_color_value(file, "color_transfer", "arib-std-b67")
    });
    sweep(&t, |file| t.assert_color_transfer(file, "arib-std-b67"));
    sweep(&t, |file| t.assert_color_primaries(file, "bt2020"));
    sweep(&t, |file| {
        t.assert_has_stream(file, "v:0");
    });
    sweep(&t, |file| {
        t.assert_stream_value(file, "v:0", "stream=pix_fmt", "yuv420p")
    });
    sweep(&t, |file| t.assert_scenes_cover(file));
    sweep(&t, |file| t.assert_min_chunk_frames(file, 24));
    sweep(&t, |file| t.assert_max_chunk_frames(file, 240));
    sweep(&t, |file| {
        t.assert_keyframes_at_chunks(file, &w("one_chunk.json"))
    });
    sweep(&t, |file| t.assert_frames_match(file, &src));
    sweep(&t, |file| {
        t.assert_frames_match_with(file, &src, "null", 26.0)
    });
    sweep(&t, |file| t.assert_frames_identical(file, &src));
    sweep(&t, |file| t.assert_frame_times_match(file, &src));
    sweep(&t, |file| t.assert_seeks_land_on_frames(file));
    sweep(&t, |file| t.assert_decodes_cleanly(file));
    sweep(&t, |file| t.assert_same_bytes(file, &src));
    sweep(&t, |file| t.assert_av_sync(file, &src, 0));
    sweep(&t, |file| t.assert_av_sync_with(file, &src, 0, 0));
    sweep(&t, |file| {
        t.assert_packets_identical(file, "a:0", &src, "a:0")
    });
    sweep(&t, |file| t.assert_audio_samples_identical(file, &src, 0));
    sweep(&t, |file| {
        t.assert_audio_samples_identical_with(file, &src, 0, 0, 0)
    });
    sweep(&t, |file| {
        t.assert_channel_frequencies(file, 0, &[300, 500])
    });
    sweep(&t, |file| {
        t.assert_stream_times_match(file, "s:0", &src, "s:0")
    });
    sweep(&t, |file| {
        t.assert_subtitle_events_match(file, "s:0", &src, "s:0")
    });
    sweep(&t, |file| {
        t.assert_subtitle_events_match_from_picture(file, "s:0", &src, "s:0")
    });
    sweep(&t, |file| t.assert_chapters_match(file, &src));
    sweep(&t, |file| t.assert_tracks_match(file, &src, "a"));
    sweep(&t, |file| t.assert_track_flags_match(file, &src, "a"));
    sweep(&t, |file| t.assert_attachments_match(file, &src));
    sweep(&t, |file| {
        t.assert_frames_with_side_data(file, "SMPTE2094-40", 48)
    });
    sweep(&t, |file| t.assert_hdr10plus_matches(file, &dv));
    sweep(&t, |file| t.assert_dovi_matches(file, &dv));
    sweep(&t, |file| t.assert_dovi_record(file, "8,1"));
    sweep(&t, |file| t.assert_hdr_static_match(file, &mastered));
}

// An assertion nobody has seen fail is not known to be able to, and one that reads a file has to be in the sweep.
#[rstest]
fn every_assertion_is_shown_to_fail(t: T) {
    let assertions = include_str!("../src/assert.rs");
    let selftest = include_str!("selftest.rs");
    let named = |pattern: &str, text: &str| -> Vec<String> {
        Regex::new(pattern)
            .unwrap()
            .captures_iter(text)
            .map(|found| found[1].to_string())
            .collect()
    };
    let shown = named(r"(?s)expect_fail\([^;]*?t\.(assert_[a-z0-9_]+)\(", selftest);
    let swept = named(
        r"sweep\(&t, \|file\| \{?\s*t\.(assert_[a-z0-9_]+)\(",
        selftest,
    );
    let all = named(r"pub fn (assert_[a-z0-9_]+)\(", assertions);
    assert!(
        all.len() > 40,
        "selftest: only {} assertions found in src/assert.rs",
        all.len()
    );
    for assertion in all {
        if !shown.contains(&assertion) {
            t.fail(format!("selftest: {assertion} is never shown to fail"));
        }
        let reads_no_file = matches!(
            assertion.as_str(),
            "assert_file_exists"
                | "assert_file_not_exists"
                | "assert_dir_exists"
                | "assert_dir_not_exists"
                | "assert_log_contains"
                | "assert_log_not_contains"
        );
        if !reads_no_file && !swept.contains(&assertion) {
            t.fail(format!(
                "selftest: {assertion} is not tried on a missing and an empty file"
            ));
        }
    }
}
