use anyhow::{Context, Result, bail};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use crate::config::{Config, Encoder};
use crate::ext::external_bin;
use crate::ffms2::{Crop, FrameHdrMetadata, OpenOpts, VideoSource};
use crate::hdr::{DynamicHdr, Geometry};
use crate::resume::SceneEntry;

/// Per-call overrides; CRF is fractional, the SVT-AV1 encoders accept 0.25 steps.
#[derive(Default, Clone, Copy)]
pub struct EncodeOverrides {
    pub crf: Option<f64>,
    pub preset: Option<u32>,
}

#[derive(Clone, Default)]
pub struct EncodeOptions {
    pub hdr_args: Vec<String>,
    pub keyint: Option<u32>,
    pub scale: Option<(u32, u32)>,
    /// Crop in source space, applied in the Y4M pipe before scaling.
    pub crop: Option<Crop>,
    pub deinterlace: Option<crate::interlace::FieldOrder>,
    /// First and last frame of each soft telecine run: MPEG-2 repeats fields of progressive frames only.
    pub film_frames: Vec<(u64, u64)>,
    pub chroma_loc: Option<&'static str>,
    /// FFMS2's own rate is the average of the timestamps, such as 1000000/31227 for VFR.
    pub fps_num: u32,
    pub fps_den: u32,
    pub target_bit_depth: Option<u8>,
    pub dynamic_hdr: DynamicHdr,
    /// Replaces what FFMS2 decodes, which loses a carried HDR10+ value at every seek.
    pub hdr10plus_frames: Option<crate::hevc::Hdr10PlusFrames>,
    pub linear_decode: bool,
    /// The source's AV1 film grain, handed to the encoder in place of the grain FFMS2 leaves out.
    pub film_grain: Option<GrainTables>,
}

/// Where each chunk's `--fgs-table` goes, and the source it is read from.
#[derive(Clone)]
pub struct GrainTables {
    pub source: PathBuf,
    pub index: PathBuf,
    pub dir: PathBuf,
}

/// The profile's film grain settings, which a source's own grain replaces.
pub const SOURCE_GRAIN_REPLACES: [&str; 2] = ["film-grain", "film-grain-denoise"];

const ENCODER_READER: usize = 0;
const REFERENCE_READER: usize = 1;
const GRAIN_READER: usize = 2;

thread_local! {
    // FFMS_SEEK_LINEAR decodes from frame 0 in every newly opened source.
    static LINEAR_SOURCES: RefCell<[Option<VideoSource>; 3]> = const { RefCell::new([None, None, None]) };
}

pub fn encode_chunk(
    source_file: &Path,
    index_file: &Path,
    scene: &SceneEntry,
    output_path: &Path,
    config: &Config,
    opts: &EncodeOptions,
    overrides: EncodeOverrides,
) -> Result<u64> {
    let (encoder_bin, encoder_name, encoder_args) =
        encoder_invocation(config, output_path, opts, overrides, scene)?;
    let mut vs = take_source(source_file, index_file, opts, ENCODER_READER)?;

    let mut hdr_metadata = Vec::new();
    let capture = opts.dynamic_hdr.any().then_some(&mut hdr_metadata);
    let filters = filter_chain(opts, scene);
    if filters.is_empty() {
        encode_direct(
            &encoder_bin,
            encoder_name,
            &encoder_args,
            &mut vs,
            scene,
            opts.crop,
            capture,
        )?;
    } else {
        encode_filtered(
            &encoder_bin,
            encoder_name,
            &encoder_args,
            &mut vs,
            scene,
            opts.crop,
            &filters.join(","),
            capture,
        )?;
    }
    ensure_complete(output_path, scene)?;

    if opts.dynamic_hdr.any() {
        let geometry = Geometry {
            width: vs.info.width,
            height: vs.info.height,
            crop: opts.crop,
            scale: opts.scale,
        };
        if let Some(table) = &opts.hdr10plus_frames {
            let from = scene.start_frame as usize;
            for (i, frame) in hdr_metadata.iter_mut().enumerate() {
                frame.hdr10plus = table.get(from + i).cloned().flatten().map(|m| m.to_vec());
            }
        }
        insert_hdr_metadata(
            output_path,
            &hdr_metadata,
            opts.dynamic_hdr,
            geometry,
            scene,
        )?;
    }
    keep_source(vs, opts, ENCODER_READER);

    Ok(std::fs::metadata(output_path)
        .with_context(|| format!("chunk output not found: {}", output_path.display()))?
        .len())
}

fn encoder_invocation(
    config: &Config,
    output_path: &Path,
    opts: &EncodeOptions,
    overrides: EncodeOverrides,
    scene: &SceneEntry,
) -> Result<(std::ffi::OsString, &'static str, Vec<String>)> {
    let encoder = config
        .encoder
        .context("encoder is required when video is encoded")?;
    let encoder_name = encoder_binary(encoder);
    let mut encoder_args = build_encoder_args(config, output_path, opts)?;
    if let Some(crf) = overrides.crf {
        set_arg(&mut encoder_args, "--crf", crf.to_string());
    }
    if let Some(preset) = overrides.preset {
        set_arg(&mut encoder_args, "--preset", preset.to_string());
    }
    if let Some(tables) = &opts.film_grain {
        let table = grain_table(tables, scene, opts)?;
        let table = table
            .to_str()
            .with_context(|| format!("non-UTF8 film grain table path: {}", table.display()))?;
        set_arg(&mut encoder_args, "--fgs-table", table.to_string());
    }
    Ok((external_bin(encoder_name), encoder_name, encoder_args))
}

/// The film grain table of the chunk's frames, kept for its probes and a resumed job.
fn grain_table(tables: &GrainTables, scene: &SceneEntry, opts: &EncodeOptions) -> Result<PathBuf> {
    let path = tables.dir.join(format!(
        "grain_{}-{}.tbl",
        scene.start_frame, scene.end_frame
    ));
    if path.exists() {
        return Ok(path);
    }
    let mut vs = take_source(&tables.source, &tables.index, opts, GRAIN_READER)?;
    let frames = vs
        .film_grain(scene.start_frame, scene.end_frame)
        .with_context(|| format!("read the film grain of chunk {:05}", scene.index + 1))?;
    keep_source(vs, opts, GRAIN_READER);
    let table = crate::av1::grain_table(&frames, opts.fps_num, opts.fps_den);
    crate::resume::write_atomic(&path, table.as_bytes())?;
    Ok(path)
}

fn open_source(source_file: &Path, index_file: &Path, opts: &EncodeOptions) -> Result<VideoSource> {
    let open_opts = OpenOpts {
        target_bit_depth: opts.target_bit_depth,
    };
    let mut vs = if opts.linear_decode {
        VideoSource::open_linear(source_file, index_file, open_opts)
    } else {
        VideoSource::open(source_file, index_file, open_opts)
    }
    .context("open FFMS2 VideoSource")?;
    vs.info.fps_num = opts.fps_num;
    vs.info.fps_den = opts.fps_den;
    Ok(vs)
}

fn take_source(
    source_file: &Path,
    index_file: &Path,
    opts: &EncodeOptions,
    reader: usize,
) -> Result<VideoSource> {
    let kept = if opts.linear_decode {
        LINEAR_SOURCES.with_borrow_mut(|s| s[reader].take())
    } else {
        None
    };
    kept.map_or_else(|| open_source(source_file, index_file, opts), Ok)
}

fn keep_source(vs: VideoSource, opts: &EncodeOptions, reader: usize) {
    if opts.linear_decode {
        LINEAR_SOURCES.with_borrow_mut(|s| s[reader] = Some(vs));
    }
}

fn filter_chain(opts: &EncodeOptions, scene: &SceneEntry) -> Vec<String> {
    // Left to its default, swscale shifts left and center sited chroma alike.
    let siting = opts.chroma_loc.map_or_else(String::new, |loc| {
        format!(":in_chroma_loc={loc}:out_chroma_loc={loc}")
    });
    [
        opts.deinterlace
            .map(|d| d.filter_keeping(&frames_in_chunk(&opts.film_frames, scene))),
        opts.scale
            .map(|(w, h)| format!("scale={w}:{h}:flags=lanczos{siting}")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn frames_in_chunk(ranges: &[(u64, u64)], scene: &SceneEntry) -> Vec<(u64, u64)> {
    let len = scene.frame_count();
    ranges
        .iter()
        .map(|&(first, last)| (first.max(scene.start_frame), last.min(scene.end_frame)))
        .filter(|(first, last)| first <= last)
        .map(|(first, last)| (first - scene.start_frame, last - scene.start_frame))
        // bwdif puts out the last frame at the end with the enable of the last input, which a run ending one frame before turns off.
        .filter_map(|(first, last)| {
            if last + 2 != len {
                return Some((first, last));
            }
            (last > first).then(|| (first, last - 1))
        })
        .collect()
}

/// The encoder's input for a chunk as a lossless file that carries the tags of the encode.
pub fn write_reference(
    source_file: &Path,
    index_file: &Path,
    scene: &SceneEntry,
    path: &Path,
    config: &Config,
    opts: &EncodeOptions,
) -> Result<()> {
    let mut vs = take_source(source_file, index_file, opts, REFERENCE_READER)?;
    let encoder_args = merged_encoder_args(config, opts);
    let mut filters = filter_chain(opts, scene);
    filters.push(reference_tags(&encoder_args));

    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "yuv4mpegpipe",
        "-r",
        &format!("{}/{}", opts.fps_num, opts.fps_den),
        "-i",
        "pipe:0",
    ])
    .args([
        "-vf",
        &filters.join(","),
        "-fps_mode",
        "passthrough",
        "-c:v",
        "ffv1",
        "-level",
        "3",
        "-g",
        "1",
        "-f",
        "matroska",
    ])
    .arg(path)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    let mut ff = crate::ext::spawn(&mut cmd, "ffmpeg reference")?;
    let ff_err_t = crate::ext::drain_text(ff.stderr.take());

    let mut ff_in = BufWriter::with_capacity(
        256 * 1024,
        ff.stdin.take().expect("ffmpeg stdin unavailable"),
    );
    let write_res = vs.write_y4m_range(
        &mut ff_in,
        scene.start_frame,
        scene.end_frame,
        opts.crop,
        None,
    );
    drop(ff_in);

    let status = ff.wait().context("wait for ffmpeg reference")?;
    let stderr = ff_err_t.join().unwrap_or_default();
    if !status.success() || write_res.as_ref().is_err_and(broken_pipe) {
        let err = tool_failure("ffmpeg reference", status, &stderr, scene.index);
        return Err(match feed_failure(write_res) {
            Some(cause) => err.context(format!("reading the source failed first: {cause}")),
            None => err,
        });
    }
    write_res.context("write Y4M frames to ffmpeg reference")?;
    keep_source(vs, opts, REFERENCE_READER);
    Ok(())
}

/// As a `setparams` filter: named as an output option, a tag makes ffmpeg convert the pixels to it.
fn reference_tags(encoder_args: &[String]) -> String {
    let value = |flag: &str| arg_value(encoder_args, flag);
    let mut tags = vec![
        "range=tv".to_string(),
        // AV1 has no center siting, so FFVship takes the encode for left sited there too.
        format!(
            "chroma_location={}",
            if value("--chroma-sample-position") == Some("2") {
                "topleft"
            } else {
                "left"
            }
        ),
    ];
    for (flag, key) in [
        ("--color-primaries", "color_primaries"),
        ("--transfer-characteristics", "color_trc"),
        ("--matrix-coefficients", "colorspace"),
    ] {
        tags.extend(value(flag).map(|v| format!("{key}={v}")));
    }
    format!("setparams={}", tags.join(":"))
}

pub fn spawn_reference_decoder(
    reference: &Path,
    opts: &EncodeOptions,
    stdout: Stdio,
) -> Result<std::process::Child> {
    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    cmd
        // Without -r, the rate comes back from Matroska's millisecond timestamps: 19001/317 for 60000/1001.
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-r",
            &format!("{}/{}", opts.fps_num, opts.fps_den),
            "-i",
        ])
        .arg(reference)
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-strict",
            "-1",
            "-f",
            "yuv4mpegpipe",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped());
    crate::ext::spawn(&mut cmd, "ffmpeg reference decoder")
}

pub fn encode_reference(
    reference: &Path,
    scene: &SceneEntry,
    output_path: &Path,
    config: &Config,
    opts: &EncodeOptions,
    overrides: EncodeOverrides,
) -> Result<u64> {
    let (encoder_bin, encoder_name, encoder_args) =
        encoder_invocation(config, output_path, opts, overrides, scene)?;

    let mut ff = spawn_reference_decoder(reference, opts, Stdio::piped())?;
    let ff_err_t = crate::ext::drain_text(ff.stderr.take());
    let (mut child, enc_err_t) =
        spawn_encoder_fed_by(&mut ff, &encoder_bin, encoder_name, &encoder_args)?;

    let ff_status = ff.wait().context("wait for ffmpeg reference decoder")?;
    let enc_status = child.wait().context("wait for encoder")?;
    let ff_stderr = ff_err_t.join().unwrap_or_default();
    let enc_stderr = enc_err_t.join().unwrap_or_default();

    if encoder_to_blame(
        ff_status.success(),
        &ff_stderr,
        enc_status.success(),
        &enc_stderr,
    ) {
        return Err(tool_failure(
            "encoder",
            enc_status,
            &enc_stderr,
            scene.index,
        ));
    }
    if !ff_status.success() {
        return Err(tool_failure(
            "ffmpeg reference decoder",
            ff_status,
            &ff_stderr,
            scene.index,
        ));
    }
    ensure_complete(output_path, scene)?;

    Ok(std::fs::metadata(output_path)
        .with_context(|| format!("chunk output not found: {}", output_path.display()))?
        .len())
}

fn insert_hdr_metadata(
    chunk: &Path,
    frames: &[FrameHdrMetadata],
    carry: DynamicHdr,
    geometry: Geometry,
    scene: &SceneEntry,
) -> Result<()> {
    let without_rpu = frames.iter().filter(|f| f.dovi_rpu.is_none()).count();
    if carry.dolby_vision && without_rpu > 0 {
        tracing::warn!(
            "chunk {:05}: {without_rpu} of {} frames have no Dolby Vision metadata",
            scene.index + 1,
            frames.len()
        );
    }

    // mkvmerge builds the Dolby Vision configuration record from the first frame's RPU alone.
    let readable = |f: &FrameHdrMetadata| {
        let dv_only = DynamicHdr {
            dolby_vision: true,
            hdr10plus: false,
        };
        f.dovi_rpu.is_some() && crate::hdr::t35_messages(f, dv_only, geometry).is_ok()
    };
    let repaired: Vec<FrameHdrMetadata>;
    let frames = match frames.first() {
        Some(first) if carry.dolby_vision && scene.index == 0 && !readable(first) => {
            match frames.iter().position(readable) {
                Some(i) => {
                    tracing::warn!(
                        "chunk 00001: the first frame has no readable Dolby Vision RPU - using the one of frame {i}"
                    );
                    let mut copy = frames.to_vec();
                    copy[0].dovi_rpu = frames[i].dovi_rpu.clone();
                    repaired = copy;
                    &repaired[..]
                }
                None => frames,
            }
        }
        _ => frames,
    };

    let mut unreadable: Vec<anyhow::Error> = Vec::new();
    let messages = frames
        .iter()
        .map(|f| match crate::hdr::t35_messages(f, carry, geometry) {
            Err(e) if e.downcast_ref::<crate::hdr::UnreadableRpu>().is_some() => {
                unreadable.push(e);
                crate::hdr::t35_messages(
                    &FrameHdrMetadata {
                        dovi_rpu: None,
                        ..f.clone()
                    },
                    carry,
                    geometry,
                )
            }
            other => other,
        })
        .collect::<Result<Vec<_>>>()
        .with_context(|| format!("HDR metadata of chunk {:05}", scene.index + 1))?;
    if let Some(first) = unreadable.first() {
        tracing::warn!(
            "chunk {:05}: left out {} of {} Dolby Vision RPUs, which do not parse: {first:#}",
            scene.index + 1,
            unreadable.len(),
            frames.len()
        );
    }
    if messages.iter().all(Vec::is_empty) {
        return Ok(());
    }
    crate::av1::insert_t35_metadata(chunk, &messages)
        .with_context(|| format!("add HDR metadata to chunk {:05}", scene.index + 1))
}

fn tool_failure(what: &str, status: ExitStatus, stderr: &str, index: usize) -> anyhow::Error {
    crate::ext::tool_error(&format!("{what} (chunk {:05})", index + 1), status, stderr)
}

fn broken_pipe(err: &anyhow::Error) -> bool {
    err.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

/// A decode error behind the encoder's complaint. Not a broken pipe: that one is the
/// encoder's own death coming back, and naming it would blame the source for it.
pub(crate) fn feed_failure(write_res: Result<()>) -> Option<String> {
    let err = write_res.err()?;
    (!broken_pipe(&err)).then(|| format!("{err:#}"))
}

fn encode_direct(
    encoder_bin: &OsStr,
    encoder_name: &str,
    encoder_args: &[String],
    vs: &mut VideoSource,
    scene: &SceneEntry,
    crop: Option<Crop>,
    hdr_metadata: Option<&mut Vec<FrameHdrMetadata>>,
) -> Result<()> {
    let mut cmd = std::process::Command::new(encoder_bin);
    cmd.args(encoder_args)
        .args(["--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = crate::ext::spawn(&mut cmd, &format!("encoder '{encoder_name}'"))?;

    // A progress line per frame: a full stderr pipe deadlocks it against the Y4M writer.
    let err_t = crate::ext::drain_text(child.stderr.take());

    let mut stdin = BufWriter::with_capacity(
        256 * 1024,
        child.stdin.take().expect("encoder stdin unavailable"),
    );
    let write_res = vs.write_y4m_range(
        &mut stdin,
        scene.start_frame,
        scene.end_frame,
        crop,
        hdr_metadata,
    );
    drop(stdin);

    let status = child.wait().context("wait for encoder")?;
    let stderr = err_t.join().unwrap_or_default();

    // Status first: an encoder that died early, even with exit 0, turns the write into a broken pipe.
    if !status.success() || write_res.as_ref().is_err_and(broken_pipe) {
        let err = tool_failure("encoder", status, &stderr, scene.index);
        return Err(match feed_failure(write_res) {
            Some(cause) => err.context(format!("reading the source failed first: {cause}")),
            None => err,
        });
    }
    write_res.context("write Y4M frames to encoder")?;
    Ok(())
}

fn encode_filtered(
    encoder_bin: &OsStr,
    encoder_name: &str,
    encoder_args: &[String],
    vs: &mut VideoSource,
    scene: &SceneEntry,
    crop: Option<Crop>,
    vf: &str,
    hdr_metadata: Option<&mut Vec<FrameHdrMetadata>>,
) -> Result<()> {
    let mut ff = spawn_filter(vf, vs.info.fps_num, vs.info.fps_den)?;
    let ff_err_t = crate::ext::drain_text(ff.stderr.take());
    let (mut child, enc_err_t) =
        spawn_encoder_fed_by(&mut ff, encoder_bin, encoder_name, encoder_args)?;

    let mut ff_in = BufWriter::with_capacity(
        256 * 1024,
        ff.stdin.take().expect("ffmpeg stdin unavailable"),
    );
    let write_res = vs.write_y4m_range(
        &mut ff_in,
        scene.start_frame,
        scene.end_frame,
        crop,
        hdr_metadata,
    );
    drop(ff_in);

    let ff_status = ff.wait().context("wait for ffmpeg filter")?;
    let enc_status = child.wait().context("wait for encoder")?;
    let ff_stderr = ff_err_t.join().unwrap_or_default();
    let enc_stderr = enc_err_t.join().unwrap_or_default();

    let enc_failed = encoder_to_blame(
        ff_status.success(),
        &ff_stderr,
        enc_status.success(),
        &enc_stderr,
    );
    if enc_failed || !ff_status.success() {
        let err = if enc_failed {
            tool_failure("encoder", enc_status, &enc_stderr, scene.index)
        } else {
            tool_failure("ffmpeg filter", ff_status, &ff_stderr, scene.index)
        };
        return Err(match feed_failure(write_res) {
            Some(cause) => err.context(format!("reading the source failed first: {cause}")),
            None => err,
        });
    }
    write_res.context("write Y4M frames to ffmpeg filter")?;
    Ok(())
}

fn spawn_encoder_fed_by(
    ff: &mut std::process::Child,
    encoder_bin: &OsStr,
    encoder_name: &str,
    encoder_args: &[String],
) -> Result<(std::process::Child, std::thread::JoinHandle<String>)> {
    let ff_out = ff.stdout.take().expect("ffmpeg stdout unavailable");
    let mut cmd = std::process::Command::new(encoder_bin);
    cmd.args(encoder_args)
        .args(["--input", "-"])
        .stdin(Stdio::from(ff_out))
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let spawned = crate::ext::spawn(&mut cmd, &format!("encoder '{encoder_name}'"));
    // Command holds its own handle on ffmpeg's stdout until dropped.
    drop(cmd);
    let mut child = spawned.inspect_err(|_| crate::ext::reap(ff))?;
    let err_t = crate::ext::drain_text(child.stderr.take());
    Ok((child, err_t))
}

/// The encoder's death breaks the filter's pipe; a filter that died without one starved the encoder.
fn encoder_to_blame(ff_ok: bool, ff_stderr: &str, enc_ok: bool, enc_stderr: &str) -> bool {
    let enc_started = enc_stderr.contains("Encoding");
    let filter_died_alone = !ff_ok && !enc_started && !ff_stderr.contains("Broken pipe");
    !filter_died_alone && (!enc_ok || (!ff_ok && !enc_started))
}

fn spawn_filter(vf: &str, fps_num: u32, fps_den: u32) -> Result<std::process::Child> {
    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "yuv4mpegpipe",
        "-r",
        &format!("{fps_num}/{fps_den}"),
        "-i",
        "pipe:0",
    ])
    // -strict -1: yuv4mpegpipe muxer needs it to write >8-bit Y4M.
    .args([
        "-vf",
        vf,
        "-fps_mode",
        "passthrough",
        "-strict",
        "-1",
        "-f",
        "yuv4mpegpipe",
        "pipe:1",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    crate::ext::spawn(&mut cmd, "ffmpeg filter")
}

/// SvtAv1EncApp exits 0 on a full disk, leaving a short or empty file without a word.
fn ensure_complete(chunk: &Path, scene: &SceneEntry) -> Result<()> {
    let frames = crate::av1::ivf_frame_count(chunk).unwrap_or(0);
    if frames > scene.frame_count() {
        bail!(
            "chunk {:05} holds {frames} frames, more than its {}",
            scene.index + 1,
            scene.frame_count()
        );
    }
    if frames < scene.frame_count() {
        return Err(anyhow::Error::new(crate::job::Transient).context(format!(
            "chunk {:05} holds {frames} of its {} frames - is the disk full?",
            scene.index + 1,
            scene.frame_count()
        )));
    }
    Ok(())
}

fn encoder_binary(enc: Encoder) -> &'static str {
    match enc {
        Encoder::SvtAv1 => "SvtAv1EncApp",
        Encoder::SvtAv1Hdr => "SvtAv1EncApp-hdr",
        Encoder::SvtAv1Essential => "SvtAv1EncApp-essential",
    }
}

/// The encoders print `--version` as "SVT-AV1-HDR v4.3.1-1-gcbc32996 (release)" on the first line.
pub fn encoder_version(enc: Encoder) -> String {
    let name = encoder_binary(enc);
    let mut cmd = std::process::Command::new(external_bin(name));
    cmd.arg("--version");
    crate::ext::output_with_timeout(&mut cmd, 60, &format!("{name} --version"))
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout);
            let line = text.lines().next()?.trim();
            let line = match line.rsplit_once(" (") {
                Some((version, build)) if build.ends_with(')') => version,
                _ => line,
            };
            Some(line.trim().to_string()).filter(|l| !l.is_empty())
        })
        .unwrap_or_else(|| name.to_string())
}

pub fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

fn set_arg(args: &mut Vec<String>, flag: &str, value: String) {
    match args.iter().position(|a| a == flag) {
        Some(i) if i + 1 < args.len() => args[i + 1] = value,
        _ => {
            args.push(flag.to_string());
            args.push(value);
        }
    }
}

fn build_encoder_args(
    config: &Config,
    output_path: &Path,
    opts: &EncodeOptions,
) -> Result<Vec<String>> {
    let out = output_path
        .to_str()
        .with_context(|| format!("non-UTF8 output path: {}", output_path.display()))?;

    let mut args = vec!["-b".to_string(), out.to_string()];
    args.extend(merged_encoder_args(config, opts));
    Ok(args)
}

/// Config args plus auto-HDR and auto-keyint, unless `encoder_params` already has the key.
/// A source with its own film grain drops the profile's.
pub fn merged_encoder_args(config: &Config, opts: &EncodeOptions) -> Vec<String> {
    let mut args: Vec<String> = config
        .encoder_args()
        .chunks(2)
        .filter(|pair| {
            opts.film_grain.is_none()
                || !SOURCE_GRAIN_REPLACES.contains(&pair[0].trim_start_matches('-'))
        })
        .flatten()
        .cloned()
        .collect();

    debug_assert_eq!(
        opts.hdr_args.len() % 2,
        0,
        "hdr_args must contain flag-value pairs"
    );
    for pair in opts.hdr_args.chunks(2) {
        if let [flag, value] = pair {
            let key = flag.trim_start_matches('-');
            if config.encoder_params.contains_key(key) {
                tracing::debug!("auto-HDR: skipping {flag} - overridden by encoder_params");
            } else {
                args.push(flag.clone());
                args.push(value.clone());
            }
        }
    }

    if let Some(keyint) = opts.keyint
        && !config.encoder_params.contains_key("keyint")
    {
        args.extend_from_slice(&["--keyint".into(), keyint.to_string()]);
    }

    args.extend(
        essential_hdr_args(config, &opts.hdr_args)
            .into_iter()
            .flatten(),
    );

    let cpus = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| allowed_cpus(&s));
    args.extend(single_cpu_args(config, cpus).into_iter().flatten());
    args
}

/// SvtAv1EncApp 4.2 segfaults on a single CPU unless it is given a level of parallelism.
fn single_cpu_args(config: &Config, cpus: Option<usize>) -> Option<[String; 2]> {
    (cpus == Some(1)
        && config.encoder == Some(Encoder::SvtAv1)
        && !config.encoder_params.contains_key("lp"))
    .then(|| ["--lp".into(), "1".into()])
}

/// SVT-AV1-Essential turns its luminance QP bias off for HDR only on a source it reads itself.
fn essential_hdr_args(config: &Config, hdr_args: &[String]) -> Option<[String; 2]> {
    let hdr = matches!(
        arg_value(hdr_args, "--transfer-characteristics"),
        Some("16" | "18")
    ) || arg_value(hdr_args, "--mastering-display").is_some();
    (hdr && config.encoder == Some(Encoder::SvtAv1Essential)
        && !config.encoder_params.contains_key("luminance-qp-bias"))
    .then(|| ["--luminance-qp-bias".into(), "0".into()])
}

/// The affinity mask SVT-AV1 sizes itself by; unlike `available_parallelism`, no cgroup quota.
fn allowed_cpus(proc_status: &str) -> Option<usize> {
    let list = proc_status
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))?
        .trim();
    list.split(',')
        .map(|range| match range.split_once('-') {
            Some((a, b)) => b
                .parse::<usize>()
                .ok()?
                .checked_sub(a.parse().ok()?)
                .map(|n| n + 1),
            None => range.parse::<usize>().ok().map(|_| 1),
        })
        .sum()
}

/// Readable, and holding `expected_frames` when avet encoded it (None for `video = copy`).
pub fn validate_output(path: &Path, expected_frames: Option<u64>) -> Result<()> {
    const TIMEOUT_SECS: u64 = 300;

    let mut cmd = std::process::Command::new(external_bin("ffprobe"));
    cmd.args(["-v", "error", "-i"]).arg(path);
    let out = crate::ext::output_with_timeout(&mut cmd, TIMEOUT_SECS, "ffprobe output validation")?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "the output file is unreadable, ffprobe",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }

    // A merge that lost a chunk is valid Matroska that ends early.
    if let Some(expected) = expected_frames {
        let actual = video_packet_count(path)?;
        if actual != expected {
            bail!(
                "output holds {actual} video frames, but the chunk list accounts for \
                 {expected}. The merged video is short - delete the job's temp dir to \
                 encode it again from scratch."
            );
        }
    }
    Ok(())
}

/// mkvmerge skips a video track it cannot read and stores some under a codec ID ffmpeg cannot read back.
pub fn validate_copied_video(output: &Path, source: &Path) -> Result<()> {
    let source_codecs = video_codecs(source).context("probe the source's video codec")?;
    let output_codecs = video_codecs(output).context("probe the output's video codec")?;
    if let Some(problem) = copied_video_problem(&source_codecs, &output_codecs) {
        bail!("{problem}");
    }
    Ok(())
}

pub fn refuse_lost_video(source: &Path) -> Result<()> {
    let source_codecs = video_codecs(source).context("probe the source's video codec")?;
    match copied_video_problem(&source_codecs, &[]) {
        Some(problem) => bail!("{problem}"),
        None => Ok(()),
    }
}

fn copied_video_problem(source: &[String], output: &[String]) -> Option<String> {
    let wanted = source.first()?;
    if output.contains(wanted) {
        return None;
    }
    Some(if output.is_empty() {
        format!("mkvmerge could not copy the {wanted} video: the output has no video track")
    } else {
        format!(
            "mkvmerge could not copy the {wanted} video: the output has {}",
            output.join(", ")
        )
    })
}

fn video_codecs(path: &Path) -> Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Root {
        #[serde(default)]
        streams: Vec<Stream>,
    }
    #[derive(serde::Deserialize)]
    struct Stream {
        codec_name: Option<String>,
        #[serde(default)]
        disposition: Disposition,
    }
    #[derive(serde::Deserialize, Default)]
    struct Disposition {
        #[serde(default)]
        attached_pic: u8,
    }

    let root: Root = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v",
            "-show_entries",
            "stream=codec_name:stream_disposition=attached_pic",
            "-of",
            "json",
        ],
        path,
    )?;
    Ok(root
        .streams
        .into_iter()
        .filter(|s| s.disposition.attached_pic == 0)
        .map(|s| s.codec_name.unwrap_or_else(|| "unknown".into()))
        .collect())
}

/// Video frames in a muxed file. One ffprobe pass over the container, no decoding.
fn video_packet_count(path: &Path) -> Result<u64> {
    #[derive(serde::Deserialize)]
    struct Root {
        streams: Vec<Stream>,
    }
    #[derive(serde::Deserialize)]
    struct Stream {
        nb_read_packets: Option<String>,
    }

    let root: Root = crate::ext::ffprobe_json_with_timeout(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_packets",
            "-show_entries",
            "stream=nb_read_packets",
            "-of",
            "json",
        ],
        path,
        crate::ext::whole_file_timeout(path, 3600),
    )
    .context("count the output's video frames")?;

    root.streams
        .into_iter()
        .next()
        .and_then(|s| s.nb_read_packets)
        .and_then(|s| s.parse().ok())
        .context("ffprobe reported no video frame count for the output")
}

#[cfg(test)]
mod tests;
