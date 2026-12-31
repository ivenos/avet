//! Tests for target_quality. A CI runner has no GPU: without one the job has to say so, and
//! with AVET_SOFTWARE_GPU the whole search runs on the image's software device, on clips
//! small enough for it.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use avet_tests::number;
use avet_tests::{Job, T, copy, mkdirs, read, size, sleep, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

const PROBE_FILES: [&str; 3] = ["probe_", "cvvdp_", "cambi_"];
const PROBE_AND_REFERENCE_FILES: [&str; 4] = ["probe_", "cvvdp_", "cambi_", "reference_"];

const FILL_WRAPPER: &str = r#"#!/bin/sh
"/usr/local/bin/$(basename "$0")" "$@"
rc=$?
case " $* " in *" --json "*|*" -b "*)
    if [ -e /wrap/fill ]; then
        rm /wrap/fill
        # tmpfs gives an unlinked file's inode back at its last close.
        for a; do
            if [ "$prev" = --json ]; then sleep 600 < "$a" > /dev/null 2>&1 & fi
            prev=$a
        done
        n=0
        while touch "/full/.filler$n" 2>/dev/null; do n=$((n + 1)); done
    fi ;;
esac
exit $rc
"#;

fn lavfi(t: &T, source: &str, options: &str, file: &Path) {
    t.ff()
        .args("-f lavfi -i")
        .arg(source)
        .args(options)
        .arg(file)
        .output();
}

fn write_executable(file: &Path, script: &str) {
    write(file, script);
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|error| panic!("chmod {}: {error}", file.display()));
}

fn search(t: &T, name: &str, source: &Path, target_quality_lines: &str, avet_lines: &str) -> Job {
    search_with(
        t,
        name,
        source,
        target_quality_lines,
        avet_lines,
        "svt-av1",
        false,
    )
}

fn search_with(
    t: &T,
    name: &str,
    source: &Path,
    target_quality_lines: &str,
    avet_lines: &str,
    encoder: &str,
    scene_repair: bool,
) -> Job {
    let job = t.job();
    copy(source, &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        format!(
            "encoder = \"{encoder}\"\n[encoder_params]\npreset = 12\n[avet]\nkeep_temp = true\n{avet_lines}[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n{target_quality_lines}"
        ),
    );
    let mut avet = t.avet(&job.input, &job.output).software_gpu();
    if scene_repair {
        avet = avet.scene_repair();
    }
    if !avet.run(&job.result(), 600) {
        t.fail(format!("{name}: no output"));
    }
    job
}

fn lowest_jod(t: &T) -> String {
    Regex::new("lowest JOD ([0-9.]*)")
        .unwrap()
        .captures_iter(&t.logs_raw())
        .last()
        .map(|found| found[1].to_string())
        .unwrap_or_default()
}

fn left_behind(job: &Job, prefixes: &[&str]) -> bool {
    std::fs::read_dir(job.output.join(".avet_test")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            prefixes.iter().any(|prefix| name.starts_with(prefix))
        })
    })
}

fn chunk_lines(lines: &[&str], chunk: &str) -> Vec<bool> {
    let key = format!("\"{chunk}\"");
    let mut inside = false;
    lines
        .iter()
        .map(|line| {
            if inside {
                inside = !line.contains('}');
                true
            } else {
                inside = line.contains(&key);
                inside
            }
        })
        .collect()
}

fn measured(job: &Job, chunk: &str) -> bool {
    let text = read(&job.state("tq.json"));
    let lines: Vec<&str> = text.lines().collect();
    chunk_lines(&lines, chunk)
        .iter()
        .zip(&lines)
        .any(|(inside, line)| *inside && line.contains("\"measured\""))
}

// No GPU: target_quality fails with a clear error, no output, no crash
#[rstest]
fn no_gpu(t: T) {
    let job = t.job();
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 9.5\n",
    );
    t.avet(&job.input, &job.output)
        .run_timed(90, "requires a GPU");

    // "requires a GPU" alone also covers FFVship failing to start, so a broken bundle would
    // keep this green. This wording needs FFVship to have run and enumerated a device.
    t.assert_log_contains("found only a software Vulkan device");
    t.assert_log_contains("llvmpipe");
    t.assert_log_contains("gpus: all for NVIDIA");
    t.assert_file_not_exists(&job.result());
    t.assert_log_contains("retrying on the next scan");
    t.assert_file_not_exists(&job.state(".failed"));
}

// the search end to end: probes, a CRF per chunk, the finished chunk measured as well
#[rstest]
fn sdr(t: T) {
    let source = t.fixture("sdr_ffv1.mkv");
    let job = search(&t, "sdr", &source, "", "provenance = true\n");
    t.assert_log_contains("display 320x180 SDR");
    t.assert_log_contains("chunk 00001 probe 1/3 crf");
    t.assert_log_contains("chunk 00001 target crf");
    t.assert_log_contains("lowest JOD");
    t.assert_video_frames(&job.result(), 24);
    t.assert_frames_match_with(&job.result(), &source, "null", 20.0);
    if !read(&job.state("tq.json")).contains("\"crf\"") {
        t.fail("sdr: tq.json holds no solved CRF");
    }
    if !read(&job.state("tq.json")).contains("\"measured\"") {
        t.fail("sdr: the finished chunk was not measured");
    }
    if left_behind(&job, &PROBE_FILES) {
        t.fail("sdr: probe files were left behind");
    }
    let quality = t.stream_value(&job.result(), "v:0", "stream_tags=QUALITY");
    let wanted = Regex::new(
        r"(?s)^target 9 JOD \+0\.05 \(CVVDP, probe preset 13\) / reached .* JOD / .* chunk.* / CRF median .*$",
    )
    .unwrap();
    if !wanted.is_match(&quality) {
        t.fail(format!("sdr: QUALITY tag is {quality}"));
    }
    let settings = t.stream_value(&job.result(), "v:0", "stream_tags=ENCODER_SETTINGS");
    let wanted = Regex::new(r"(?s)^preset=12 / input-depth=8 / .* / crf=.*$").unwrap();
    if !wanted.is_match(&settings) {
        t.fail(format!("sdr: ENCODER_SETTINGS tag is {settings}"));
    }
}

// a measurement during which FFVship crashes runs once more, and the job goes on
#[rstest]
fn abort(t: T) {
    let job = t.job();
    copy(&t.fixture("sdr_ffv1.mkv"), &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n",
    );
    let wrapper = t.dir.join("FFVship");
    write_executable(
        &wrapper,
        "#!/bin/sh\ncase \"$*\" in *--json*) ulimit -c 0; mkdir /tmp/aborted 2>/dev/null && kill -ABRT $$ ;; esac\nexec /usr/local/bin/FFVship \"$@\"\n",
    );
    let avet = t
        .avet(&job.input, &job.output)
        .software_gpu()
        .docker_arg("-v")
        .docker_arg(format!("{}:/opt/FFVship:ro,z", wrapper.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg(
            "mkdir /tmp/bin && cp /usr/local/bin/avet /opt/FFVship /tmp/bin/ && exec /tmp/bin/avet",
        )
        .start(2);
    if !avet.wait_for_log("[test] done", 600) {
        t.fail("abort: the job did not finish");
    }
    avet.kill();
    t.assert_log_contains("FFVship aborted, measuring once more");
    t.assert_file_nonempty(&job.result());
    t.assert_file_not_exists(&job.state(".failed"));
}

// a CAMBI limit puts vmaf into every probe that holds the floor
#[rstest]
fn cambi(t: T) {
    search(
        &t,
        "cambi",
        &t.fixture("sdr_ffv1.mkv"),
        "max_cambi = 20\n",
        "",
    );
    t.assert_log_contains("CAMBI at most 20");
    t.assert_log_contains(", CAMBI ");
}

// banding under synthesized film grain is measured without the grain, which would hide it
#[rstest]
fn cambi_under_film_grain(t: T) {
    let source = t.dir.join("grainy_ramp.mkv");
    lavfi(
        &t,
        "gradients=size=640x360:rate=24:c0=0x303030:c1=0x505050:x0=0:y0=0:x1=639:y1=0:speed=0.00001,format=yuv420p,noise=alls=12:allf=t+u",
        "-frames:v 24 -c:v ffv1",
        &source,
    );
    let job = t.job();
    copy(&source, &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\nfilm-grain = 50\n[target_quality]\njod = 2.0\nmin_crf = 50\nmax_probes = 2\nmax_cambi = 20\n",
    );
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 600);
    let banded = Regex::new(r"probe 1/2 .* CAMBI (0\.\d*[1-9]|[1-9])").unwrap();
    if !banded.is_match(&t.logs_raw()) {
        t.fail("cambi_under_film_grain: the first probe shows no banding");
    }
}

// an 8-bit source that SVT-AV1-Essential encodes as 10-bit is held against a 10-bit reference
#[rstest]
fn essential_cambi(t: T) {
    search_with(
        &t,
        "essential_cambi",
        &t.fixture("sdr_ffv1.mkv"),
        "max_cambi = 20\n",
        "",
        "svt-av1-essential",
        false,
    );
    t.assert_log_contains(", CAMBI ");
    t.assert_log_contains("chunk 00001 target crf");
}

// a BT.2020 matrix without a transfer is PQ to FFVship, and the display follows what it reads
#[rstest]
fn bt2020(t: T) {
    search(&t, "bt2020", &t.fixture("color_bt2020nc.mkv"), "", "");
    t.assert_log_contains("display 320x180 SDR");
    t.assert_log_contains("FFVship reads the source as PQ, display 320x180 HDR");
}

// a scaled encode is held against the scaled picture, which carries the tags of the encode
#[rstest]
fn scaled(t: T) {
    let source = t.fixture("color_bt2020nc.mkv");
    let job = search(&t, "scaled", &source, "", "scale = 90\n");
    t.assert_log_contains("FFVship reads the source as PQ, display 160x90 HDR");
    t.assert_log_contains("chunk 00001 target crf");
    t.assert_frames_match_with(&job.result(), &source, "scale=160:90:flags=lanczos", 20.0);
    if !read(&job.state("tq.json")).contains("\"measured\"") {
        t.fail("scaled: the finished chunk was not measured");
    }
    if left_behind(&job, &PROBE_AND_REFERENCE_FILES) {
        t.fail("scaled: probe files were left behind");
    }
}

// and CAMBI reads its reference from the same file; libvmaf returns no CAMBI with both sides below 216
#[rstest]
fn scaled_cambi(t: T) {
    let source = t.dir.join("sdr360.mkv");
    lavfi(
        &t,
        "testsrc2=size=640x360:rate=24",
        "-frames:v 24 -pix_fmt yuv420p -c:v ffv1",
        &source,
    );
    search(
        &t,
        "scaled_cambi",
        &source,
        "max_cambi = 20\n",
        "scale = 180\n",
    );
    t.assert_log_contains("display 320x180 SDR");
    t.assert_log_contains(", CAMBI ");
}

// vmaf cannot read the Y4M ffmpeg writes for 8-bit video with top-left sited chroma, as an HDR10 film has it
#[rstest]
#[case::unscaled("")]
#[case::scaled("scale = 180\n")]
fn topleft_cambi(t: T, #[case] avet_line: &str) {
    let source = t.dir.join("topleft.mkv");
    lavfi(
        &t,
        "testsrc2=size=640x360:rate=24,format=yuv420p,setparams=chroma_location=topleft",
        "-frames:v 24 -c:v ffv1",
        &source,
    );
    search(&t, "topleft_cambi", &source, "max_cambi = 20\n", avet_line);
    t.assert_log_contains("chroma-sample-position=2");
    t.assert_log_contains(", CAMBI ");
}

// a picture too small for CAMBI is encoded by JOD alone
#[rstest]
fn small_cambi(t: T) {
    search(
        &t,
        "small_cambi",
        &t.fixture("sdr_ffv1.mkv"),
        "max_cambi = 20\nmax_cambi_diff = 5\n",
        "scale = 90\n",
    );
    t.assert_log_contains(
        "160x90 is too small for CAMBI, so max_cambi and max_cambi_diff are left out",
    );
    t.assert_log_contains("chunk 00001 target crf");
    t.assert_log_not_contains(", CAMBI ");
    t.assert_log_not_contains("CAMBI at most");
}

// synthesized film grain stays out of the score: with it, crf 10 scores about JOD 9.1, without it 9.9
#[rstest]
#[case::of_the_encoder("film-grain = 50\n", "")]
#[case::restored("", "film_grain = true\n")]
fn film_grain(t: T, #[case] encoder_line: &str, #[case] avet_line: &str) {
    let source = t.dir.join("grainy.mkv");
    lavfi(
        &t,
        "testsrc2=size=320x180:rate=24,noise=alls=30:allf=t",
        "-frames:v 24 -pix_fmt yuv420p -c:v ffv1",
        &source,
    );
    let job = t.job();
    copy(&source, &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\n{encoder_line}[avet]\nkeep_temp = true\n{avet_line}[target_quality]\njod = 9.5\nmin_crf = 10\nmax_probes = 3\n"
        ),
    );
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 600);
    t.assert_log_contains("chunk 00001 target crf");
    t.assert_log_not_contains("floor unreachable");
    t.assert_log_not_contains("two different pictures");
    let jod = lowest_jod(&t);
    if number(&jod) < 9.5 {
        t.fail(format!("film_grain: the finished chunk scored JOD '{jod}'"));
    }
    let with = t
        .ffmpeg()
        .args("-nostdin -v error -i")
        .arg(job.result())
        .args("-map 0:v:0 -f md5 -")
        .stdout();
    let without = t
        .ffmpeg()
        .args("-nostdin -v error -export_side_data film_grain -i")
        .arg(job.result())
        .args("-map 0:v:0 -f md5 -")
        .stdout();
    if with == without {
        t.fail("film_grain: the output plays without film grain");
    }
}

// an AV1 source with film grain synthesis meets its target far below its own size
#[rstest]
fn source_film_grain(t: T) {
    let source = t.fixture("av1_grain.mkv");
    let job = search(&t, "source_film_grain", &source, "", "");
    t.assert_log_contains("chunk 00001 target crf");
    t.assert_log_not_contains("floor unreachable");
    let jod = lowest_jod(&t);
    if number(&jod) < 9.0 {
        t.fail(format!(
            "source_film_grain: the finished chunk scored JOD '{jod}'"
        ));
    }
    if size(&job.result()) * 2 > size(&source) {
        t.fail(format!(
            "source_film_grain: the output has {} bytes, the source {}",
            size(&job.result()),
            size(&source)
        ));
    }
}

// a scaled AV1 source with film grain is held against the picture with its grain, which takes more bytes than the source's synthesized grain
#[rstest]
fn scaled_source_film_grain(t: T) {
    let source = t.fixture("av1_grain.mkv");
    search(
        &t,
        "scaled_source_film_grain",
        &source,
        "max_encoded_percent = 1000\n",
        "scale = 90\n",
    );
    t.assert_log_contains("film grain: the source's own is scaled as part of the picture");
    t.assert_log_contains("chunk 00001 target crf");
    t.assert_log_not_contains("floor unreachable");
    let jod = lowest_jod(&t);
    if number(&jod) < 9.0 {
        t.fail(format!(
            "scaled_source_film_grain: the finished chunk scored JOD '{jod}'"
        ));
    }
}

// an untagged source over 650 rows cropped to fewer: the finished chunk is measured
#[rstest]
fn crop_hd(t: T) {
    let source = t.dir.join("hd_bars.mkv");
    lavfi(
        &t,
        "testsrc2=size=192x536:rate=24",
        "-frames:v 24 -vf pad=192:720:0:92:black,format=yuv420p -c:v ffv1",
        &source,
    );
    let job = search(&t, "crop_hd", &source, "", "crop = true\n");
    t.assert_log_contains("display 192x536 SDR");
    t.assert_log_not_contains("not measured");
    if !read(&job.state("tq.json")).contains("\"measured\"") {
        t.fail("crop_hd: the finished chunk was not measured");
    }
    if left_behind(&job, &PROBE_FILES) {
        t.fail("crop_hd: probe files were left behind");
    }
}

// FFVship reads other frames where the timestamps start over: every chunk is held against a reference
#[rstest]
fn misread_by_ffvship(t: T) {
    let source = t.fixture("gop_wrap_early.ts");
    let job = search(
        &t,
        "misread",
        &source,
        "",
        "[scene_detection]\nextra_split = 40\n",
    );
    t.assert_log_contains("FFVship reads other frames of this source");
    t.assert_log_not_contains("floor unreachable");
    t.assert_frames_match_with(&job.result(), &t.fixture("pattern.mkv"), "null", 20.0);
    if left_behind(&job, &PROBE_AND_REFERENCE_FILES) {
        t.fail("misread_by_ffvship: probe files were left behind");
    }
}

// only the chunk that starts near the end of the file is held against a reference
#[rstest]
fn near_end(t: T) {
    let source = t.dir.join("gop.mkv");
    lavfi(
        &t,
        "testsrc2=size=320x180:rate=24",
        "-frames:v 160 -pix_fmt yuv420p -c:v libx264 -preset veryfast -crf 14 -bf 3 -x264-params scenecut=0:keyint=48",
        &source,
    );
    let job = search(
        &t,
        "830",
        &source,
        "",
        "[scene_detection]\nextra_split = 72\n",
    );
    t.assert_log_contains("chunk 00003 starts near the end of the file");
    t.assert_log_not_contains("chunk 00001 starts near the end");
    t.assert_log_not_contains("floor unreachable");
    t.assert_video_frames(&job.result(), 160);
    t.assert_frames_match_with(&job.result(), &source, "null", 20.0);
    if left_behind(&job, &PROBE_AND_REFERENCE_FILES) {
        t.fail("near the end: probe files were left behind");
    }
}

fn resumed(t: &T, name: &str, source: &Path, avet_lines: &str) -> Job {
    let job = t.job();
    copy(source, &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\n[avet]\nkeep_temp = true\n{avet_lines}[scene_detection]\nextra_split = 24\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n"
        ),
    );
    let avet = t.avet(&job.input, &job.output).software_gpu().start(999999);
    let finished = || read(&job.state("done.json")).contains("\"00001\"");
    for _ in 0..3000 {
        if finished() {
            break;
        }
        sleep(0.1);
    }
    avet.kill();
    if !finished() {
        t.fail(format!("{name}: chunk 1 never finished"));
    }
    if measured(&job, "00001") {
        t.fail(format!(
            "{name}: chunk 1 was measured before avet was stopped"
        ));
    }
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 600);
    t.assert_log_not_contains("chunk 00001 using cached target crf");
    job
}

// a scaled chunk finished but not yet measured when avet stops is measured against its reference on the next start
#[rstest]
fn resume(t: T) {
    let source = t.dir.join("sdr48.mkv");
    lavfi(
        &t,
        "testsrc2=size=320x180:rate=24",
        "-frames:v 48 -pix_fmt yuv420p -c:v ffv1",
        &source,
    );
    let job = resumed(&t, "resume", &source, "scale = 90\n");
    t.assert_log_contains("chunk 00001 already done, measuring it");
    t.assert_log_not_contains("under the floor");
    if !measured(&job, "00001") {
        t.fail("resume: chunk 1 is still not measured");
    }
}

// a deinterlaced chunk, which has no reference to be held against, is not measured on the next start either
#[rstest]
fn resume_deinterlaced(t: T) {
    let source = t.dir.join("int48.mkv");
    lavfi(
        &t,
        "testsrc2=size=320x180:rate=50",
        "-frames:v 48 -vf tinterlace=mode=interleave_top,setfield=tff,format=yuv420p -c:v libx264 -qp 0 -preset ultrafast -flags +ildct+ilme -x264opts tff=1",
        &source,
    );
    let job = resumed(&t, "resume_deinterlaced", &source, "");
    if read(&job.state("interlace.cache")).trim_end_matches('\n') != "tff" {
        t.fail("resume_deinterlaced: not detected as top field first");
    }
    t.assert_log_not_contains("already done, measuring it");
}

// a chunk whose encode avet's stop cut off keeps the CRF its search found
#[rstest]
fn resume_solved(t: T) {
    let source = t.fixture("sdr_ffv1.mkv");
    let job = search(&t, "resume_solved", &source, "", "");
    std::fs::remove_file(job.result()).expect("resume_solved: remove the output");
    std::fs::remove_file(job.state("done.json")).expect("resume_solved: remove done.json");
    copy(&source, &job.input.join("p/test.mkv"));
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 600);
    t.assert_log_contains("chunk 00001 using cached target crf");
}

// an option the encoder refuses stops the profile before the first probe
#[rstest]
fn refused(t: T) {
    let job = t.job();
    copy(&t.fixture("sdr_ffv1.mkv"), &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\nfilm-grain = 99\n[avet]\nscale = 90\n[target_quality]\njod = 9.0\n",
    );
    t.avet(&job.input, &job.output)
        .software_gpu()
        .run_timed(120, "has an error");
    t.assert_log_contains("refuses [encoder_params]");
    t.assert_log_not_contains("[test] starting");
    t.assert_file_not_exists(&job.result());
}

// a disk out of inodes when a score file is due is waited out, for FFVship and for vmaf
#[rstest]
#[case::svt_av1_enc_app("500", "SvtAv1EncApp", "")]
#[case::ffvship("501", "FFVship", "max_cambi = 20\n")]
fn score_disk_full(
    t: T,
    #[case] name: &str,
    #[case] tool_before_it: &str,
    #[case] target_quality_lines: &str,
) {
    let job = t.job();
    let wrap = t.dir.join("wrap");
    mkdirs(&wrap);
    copy(&t.fixture("sdr_ffv1.mkv"), &job.input.join("p/test.mkv"));
    write(
        &job.input.join("p/encode.toml"),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 5.0\nmin_crf = 10\nmax_probes = 2\n{target_quality_lines}"
        ),
    );
    write(&wrap.join("fill"), "");
    write_executable(&wrap.join(tool_before_it), FILL_WRAPPER);
    let avet = t
        .avet(&job.input, &job.output)
        .software_gpu()
        .docker_args("--tmpfs /full:size=64m,nr_inodes=512,mode=1777 -e OUTPUT_DIR=/full -v")
        .docker_arg(format!("{}:/wrap:z", wrap.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet")
        .start(1);
    if !avet.wait_for_log("job failed", 300) {
        t.fail(format!("{name}: the score file never ran out of space"));
    }
    if avet.exec().args("test -e /full/.avet_test/.failed").ok() {
        avet.kill();
        t.fail(format!("{name}: a full disk wrote a .failed marker"));
        return;
    }
    t.assert_log_contains("job failed - retrying");
    avet.exec()
        .args("sh -c")
        .arg("rm -f /full/.filler*")
        .output();
    if !avet.wait_for_log("[test] done", 300) {
        t.fail(format!(
            "{name}: the job did not finish once there was space"
        ));
    }
    avet.kill();
    t.assert_log_not_contains("source kept");
}

#[rstest]
fn vmaf_starts(t: T) {
    if !avet_tests::docker()
        .args("run --rm --label")
        .arg(avet_tests::LABEL)
        .args("--entrypoint vmaf")
        .arg(avet_tests::image())
        .arg("--version")
        .ok()
    {
        t.fail("bundled vmaf does not start");
    }
}

// a cut whose first packets have no time keeps the size cap, and is held against references, as FFVship reads other frames of it
#[rstest]
fn cut(t: T) {
    let open_gop = t.dir.join("open_gop.mkv");
    let source = t.dir.join("cut.mkv");
    lavfi(
        &t,
        "testsrc2=size=320x180:rate=24",
        "-frames:v 96 -c:v libx265 -crf 22 -x265-params log-level=error:keyint=24:min-keyint=24:bframes=4:open-gop=1:scenecut=0",
        &open_gop,
    );
    t.ff()
        .args("-ss 1.5 -i")
        .arg(&open_gop)
        .args("-c copy")
        .arg(&source)
        .output();
    if !t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries packet=pts -of csv=p=0")
        .arg(&source)
        .stdout()
        .contains("N/A")
    {
        t.fail("cut: every packet has a time");
    }
    search_with(
        &t,
        "892",
        &source,
        "max_encoded_percent = 1\n",
        "",
        "svt-av1",
        true,
    );
    t.assert_log_not_contains("size cap disabled");
    t.assert_log_contains("over max_encoded_percent");
    t.assert_log_contains("FFVship reads other frames of this source: measured against references");
}
