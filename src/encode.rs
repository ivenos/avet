use anyhow::{Context, Result, bail};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::BufWriter;
use std::path::Path;
use std::process::{ExitStatus, Stdio};

use crate::config::{Config, Encoder};
use crate::ext::external_bin;
use crate::ffms2::{
    Crop, FrameHdrMetadata, Mirror, OpenOpts, PixelFormat, PixelSubsampling, VideoSource,
};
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
    pub mirror: Option<Mirror>,
    pub chroma_loc: Option<&'static str>,
    /// FPS from ffprobe; FFMS2 reports 0/0 for some exotic containers (e.g. DV) which breaks IVF timestamps.
    pub fps_num: u32,
    pub fps_den: u32,
    pub target_bit_depth: Option<u8>,
    pub dynamic_hdr: DynamicHdr,
    /// Replaces what FFMS2 decodes, which loses a carried HDR10+ value at every seek.
    pub hdr10plus_frames: Option<crate::hevc::Hdr10PlusFrames>,
    pub linear_decode: bool,
}

const ENCODER_READER: usize = 0;
const REFERENCE_READER: usize = 1;

thread_local! {
    // FFMS_SEEK_LINEAR decodes from frame 0 in every newly opened source.
    static LINEAR_SOURCES: RefCell<[Option<VideoSource>; 2]> = const { RefCell::new([None, None]) };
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
        encoder_invocation(config, output_path, opts, overrides)?;
    let mut vs = take_source(source_file, index_file, opts, ENCODER_READER)?;

    let mut hdr_metadata = Vec::new();
    let capture = opts.dynamic_hdr.any().then_some(&mut hdr_metadata);
    let filters = filter_chain(opts, &vs.info.pixel_format);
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
            mirror: opts.mirror,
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
    Ok((external_bin(encoder_name), encoder_name, encoder_args))
}

fn open_source(source_file: &Path, index_file: &Path, opts: &EncodeOptions) -> Result<VideoSource> {
    let open_opts = OpenOpts {
        target_bit_depth: opts.target_bit_depth,
        keep_subsampling: opts.deinterlace.is_some(),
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

fn filter_chain(opts: &EncodeOptions, format: &PixelFormat) -> Vec<String> {
    let full_chroma = opts
        .mirror
        .zip(opts.chroma_loc)
        .filter(|(m, loc)| m.moves_chroma(loc, format.subsampling))
        .map(|(_, loc)| loc);
    let subsample = full_chroma.is_some() || format.subsampling != PixelSubsampling::Yuv420;
    // Left to its default, swscale shifts left and center sited chroma alike.
    let siting = opts.chroma_loc.map_or_else(String::new, |loc| {
        format!(":in_chroma_loc={loc}:out_chroma_loc={loc}")
    });
    let resample = match opts.scale {
        Some((w, h)) => Some(format!("scale={w}:{h}:flags=lanczos{siting}")),
        None => subsample.then(|| format!("scale=iw:ih{siting}")),
    };
    let pix_fmt = |sub| {
        crate::ffms2::pixfmt_name(sub, if format.bit_depth > 8 { 10 } else { 8 })
            .expect("8 and 10 bits are named")
    };
    let to_444 = full_chroma.map(|loc| {
        format!(
            "scale=iw:ih:in_chroma_loc={loc},format={}",
            pix_fmt(PixelSubsampling::Yuv444)
        )
    });
    let to_420 = subsample.then(|| format!("format={}", pix_fmt(PixelSubsampling::Yuv420)));
    [
        opts.deinterlace.map(|d| d.filter().to_string()),
        to_444,
        opts.mirror.map(|m| m.filter().to_string()),
        resample,
        to_420,
    ]
    .into_iter()
    .flatten()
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
    let mut filters = filter_chain(opts, &vs.info.pixel_format);
    filters.push(reference_tags(&encoder_args));
    let range = if arg_value(&encoder_args, "--color-range") == Some("1") {
        "pc"
    } else {
        "tv"
    };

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
        // Unless the output names a range, ffmpeg converts full-range frames to limited for FFV1.
        "-color_range",
        range,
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
        format!(
            "range={}",
            if value("--color-range") == Some("1") {
                "pc"
            } else {
                "tv"
            }
        ),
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
        // Without -r, the rate comes back from Matroska's millisecond timestamps: 29011/242 for 120000/1001.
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
        encoder_invocation(config, output_path, opts, overrides)?;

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
    cmd
        // Without -r, ffmpeg rounds a Y4M rate near 120 or 240 fps and drops or doubles frames.
        .args([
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
pub fn merged_encoder_args(config: &Config, opts: &EncodeOptions) -> Vec<String> {
    let mut args = config.encoder_args();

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
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn params(pairs: &[(&str, i64)]) -> HashMap<String, toml::Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), toml::Value::Integer(*v)))
            .collect()
    }

    fn cfg(encoder_params: HashMap<String, toml::Value>) -> Config {
        Config {
            encoder: Some(Encoder::SvtAv1),
            encoder_params,
            ..Default::default()
        }
    }

    #[test]
    fn a_copied_video_has_to_arrive_under_the_codec_of_the_source() {
        let names = |codecs: &[&str]| codecs.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            copied_video_problem(&names(&["h264"]), &names(&["h264"])),
            None
        );
        assert_eq!(
            copied_video_problem(&names(&["h264", "hevc"]), &names(&["hevc", "h264"])),
            None
        );
        assert_eq!(copied_video_problem(&names(&[]), &names(&[])), None);
        assert!(
            copied_video_problem(&names(&["mjpeg"]), &names(&[]))
                .unwrap()
                .contains("no video track")
        );
        assert!(
            copied_video_problem(&names(&["ffv1"]), &names(&["unknown"]))
                .unwrap()
                .contains("unknown")
        );
    }

    #[test]
    fn svt_av1_gets_a_level_of_parallelism_on_a_single_cpu() {
        assert!(single_cpu_args(&cfg(params(&[])), Some(1)).is_some());
        assert!(single_cpu_args(&cfg(params(&[])), Some(2)).is_none());
        assert!(single_cpu_args(&cfg(params(&[])), None).is_none());
        assert!(single_cpu_args(&cfg(params(&[("lp", 3)])), Some(1)).is_none());
        let hdr = Config {
            encoder: Some(Encoder::SvtAv1Hdr),
            ..Default::default()
        };
        assert!(single_cpu_args(&hdr, Some(1)).is_none());

        let status = |list: &str| {
            format!(
                "Name:\tavet\nCpus_allowed:\tff\nCpus_allowed_list:\t{list}\nMems_allowed:\t1\n"
            )
        };
        assert_eq!(allowed_cpus(&status("0")), Some(1));
        assert_eq!(allowed_cpus(&status("5")), Some(1));
        assert_eq!(allowed_cpus(&status("0-23")), Some(24));
        assert_eq!(allowed_cpus(&status("0,2,4-7")), Some(6));
        assert_eq!(allowed_cpus("Name:\tavet\n"), None);
    }

    #[test]
    fn svt_av1_essential_turns_its_luminance_bias_off_for_hdr_as_on_a_source_it_reads_itself() {
        let tags = |pairs: &[(&str, &str)]| -> Vec<String> {
            pairs
                .iter()
                .flat_map(|(k, v)| [k.to_string(), v.to_string()])
                .collect()
        };
        let essential = |encoder_params| Config {
            encoder: Some(Encoder::SvtAv1Essential),
            ..cfg(encoder_params)
        };
        let pq = tags(&[("--transfer-characteristics", "16")]);
        let hlg = tags(&[("--transfer-characteristics", "18")]);
        let mastered = tags(&[
            ("--transfer-characteristics", "1"),
            (
                "--mastering-display",
                "G(0.17,0.797)B(0.131,0.046)R(0.708,0.292)WP(0.3127,0.329)L(1000,0.0001)",
            ),
        ]);
        let sdr = tags(&[("--transfer-characteristics", "1")]);
        let off = Some(["--luminance-qp-bias".to_string(), "0".to_string()]);

        assert_eq!(essential_hdr_args(&essential(params(&[])), &pq), off);
        assert_eq!(essential_hdr_args(&essential(params(&[])), &hlg), off);
        assert_eq!(essential_hdr_args(&essential(params(&[])), &mastered), off);
        assert_eq!(essential_hdr_args(&essential(params(&[])), &sdr), None);
        assert_eq!(essential_hdr_args(&essential(params(&[])), &[]), None);
        assert_eq!(
            essential_hdr_args(&essential(params(&[("luminance-qp-bias", 20)])), &pq),
            None
        );
        assert_eq!(essential_hdr_args(&cfg(params(&[])), &pq), None);

        let opts = EncodeOptions {
            hdr_args: pq,
            fps_num: 24,
            fps_den: 1,
            ..Default::default()
        };
        let merged = merged_encoder_args(&essential(params(&[("luminance-qp-bias", 20)])), &opts);
        assert_eq!(arg_value(&merged, "--luminance-qp-bias"), Some("20"));
        assert_eq!(
            merged
                .iter()
                .filter(|a| *a == "--luminance-qp-bias")
                .count(),
            1
        );
        let merged = merged_encoder_args(&essential(params(&[])), &opts);
        assert_eq!(arg_value(&merged, "--luminance-qp-bias"), Some("0"));
    }

    #[test]
    fn the_reference_is_tagged_as_the_encode_is() {
        let args = |pairs: &[(&str, &str)]| -> Vec<String> {
            pairs
                .iter()
                .flat_map(|(k, v)| [k.to_string(), v.to_string()])
                .collect()
        };

        let pq = args(&[
            ("--preset", "6"),
            ("--color-primaries", "9"),
            ("--transfer-characteristics", "16"),
            ("--matrix-coefficients", "9"),
            ("--chroma-sample-position", "2"),
        ]);
        assert_eq!(
            reference_tags(&pq),
            "setparams=range=tv:chroma_location=topleft:color_primaries=9:color_trc=16:colorspace=9"
        );
    }

    #[test]
    fn what_the_encode_leaves_untagged_the_reference_does_too_so_ffvship_guesses_both_alike() {
        let args = |pairs: &[(&str, &str)]| -> Vec<String> {
            pairs
                .iter()
                .flat_map(|(k, v)| [k.to_string(), v.to_string()])
                .collect()
        };
        assert_eq!(
            reference_tags(&args(&[("--crf", "30")])),
            "setparams=range=tv:chroma_location=left"
        );
        assert_eq!(
            reference_tags(&args(&[
                ("--color-range", "1"),
                ("--chroma-sample-position", "1")
            ])),
            "setparams=range=pc:chroma_location=left"
        );
    }

    #[test]
    fn build_encoder_args_includes_params() {
        let config = cfg(params(&[("crf", 28), ("preset", 6)]));
        let opts = EncodeOptions {
            fps_num: 24,
            fps_den: 1,
            ..Default::default()
        };

        let out = PathBuf::from("/tmp/chunk.ivf");
        let args = build_encoder_args(&config, &out, &opts).unwrap();

        let pair = |flag: &str, value: &str| args.windows(2).any(|w| w[0] == flag && w[1] == value);
        assert!(pair("-b", "/tmp/chunk.ivf"));
        assert!(pair("--crf", "28"));
        assert!(pair("--preset", "6"));
    }

    #[test]
    fn auto_keyint_skipped_when_manual() {
        let config = cfg(params(&[("keyint", 240)]));
        let opts = EncodeOptions {
            keyint: Some(120),
            fps_num: 24,
            fps_den: 1,
            ..Default::default()
        };

        let out = PathBuf::from("/tmp/chunk.ivf");
        let args = build_encoder_args(&config, &out, &opts).unwrap();

        let keyint_pos = args.iter().position(|a| a == "--keyint").unwrap();
        assert_eq!(args[keyint_pos + 1], "240");
        assert_eq!(args.iter().filter(|a| *a == "--keyint").count(), 1);
    }

    #[test]
    fn auto_keyint_injected_when_not_manual() {
        let config = cfg(HashMap::new());
        let opts = EncodeOptions {
            keyint: Some(120),
            fps_num: 24,
            fps_den: 1,
            ..Default::default()
        };

        let out = PathBuf::from("/tmp/chunk.ivf");
        let args = build_encoder_args(&config, &out, &opts).unwrap();

        let keyint_pos = args.iter().position(|a| a == "--keyint").unwrap();
        assert_eq!(args[keyint_pos + 1], "120");
    }

    #[test]
    fn a_decode_error_reaches_the_log_and_a_broken_pipe_does_not() {
        let decode = Err(anyhow::anyhow!("FFMS_GetFrame(5000) failed").context("write Y4M frames"));
        assert!(
            feed_failure(decode)
                .unwrap()
                .contains("FFMS_GetFrame(5000)")
        );

        let pipe = Err(
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
                .context("write Y4M frames"),
        );
        assert_eq!(feed_failure(pipe), None);

        assert_eq!(feed_failure(Ok(())), None);
    }

    #[test]
    fn an_encoder_that_rejects_its_arguments_waits_for_an_edit_of_encode_toml_and_a_killed_one_is_retried()
     {
        use std::os::unix::process::ExitStatusExt;
        let exit = |code: i32| ExitStatus::from_raw(code << 8);
        let transient = |e: &anyhow::Error| e.downcast_ref::<crate::job::Transient>().is_some();

        let typo = tool_failure(
            "encoder",
            exit(1),
            "Unprocessed tokens: --prest \nError in configuration, could not begin encoding! ...",
            0,
        );
        assert!(
            !transient(&typo) && format!("{typo:#}").contains("--prest"),
            "got: {typo:#}"
        );
        let too_wide = tool_failure(
            "encoder",
            exit(1),
            "Svt[error]: Source Width must be less than or equal to 16384",
            0,
        );
        assert!(!transient(&too_wide), "got: {too_wide:#}");

        let killed = tool_failure("encoder", ExitStatus::from_raw(9), "Encoding          ", 0);
        assert!(
            transient(&killed) && killed.downcast_ref::<crate::job::Killed>().is_some(),
            "got: {killed:#}"
        );
    }

    #[test]
    fn a_filter_that_dies_before_its_first_frame_is_blamed_and_not_the_starved_encoder() {
        let broken_pipe = "Error submitting a packet to the muxer: Broken pipe";
        assert!(encoder_to_blame(
            false,
            broken_pipe,
            true,
            "Error: EncoderMode must be in the range of [-1-13]"
        ));
        assert!(encoder_to_blame(
            false,
            broken_pipe,
            false,
            "Encoding          \nSvt[error]: bug"
        ));
        assert!(!encoder_to_blame(
            false,
            "No such filter: 'bwdfi'",
            false,
            "Svt[error]: Forced Max Width must be at least 1"
        ));
        assert!(!encoder_to_blame(
            false,
            "Invalid data found when processing input",
            true,
            "Encoding          "
        ));
        assert!(!encoder_to_blame(true, "", true, "Encoding          "));
    }

    #[test]
    fn a_chunk_left_short_is_retried_and_one_with_extra_frames_is_not() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("00001.ivf");
        std::fs::write(&path, b"").unwrap();

        let scene = SceneEntry {
            index: 0,
            start_frame: 0,
            end_frame: 47,
        };
        let err = ensure_complete(&path, &scene).unwrap_err();
        assert!(
            err.downcast_ref::<crate::job::Transient>().is_some(),
            "got: {err:#}"
        );
        assert!(
            format!("{err:#}").contains("0 of its 48 frames"),
            "got: {err:#}"
        );

        let mut ivf = b"DKIF\0\0\x20\0".to_vec();
        ivf.resize(32, 0);
        for pts in 0..49u64 {
            ivf.extend_from_slice(&0u32.to_le_bytes());
            ivf.extend_from_slice(&pts.to_le_bytes());
        }
        std::fs::write(&path, &ivf).unwrap();
        let err = ensure_complete(&path, &scene).unwrap_err();
        assert!(
            err.downcast_ref::<crate::job::Transient>().is_none(),
            "got: {err:#}"
        );
    }

    #[test]
    fn a_mirror_turns_the_deinterlaced_fields_and_not_the_combed_frame() {
        let format = PixelFormat {
            pix_fmt: 0,
            bit_depth: 8,
            subsampling: PixelSubsampling::Yuv422,
        };
        let opts = EncodeOptions {
            deinterlace: Some(crate::interlace::FieldOrder::Tff),
            mirror: Some(Mirror::Vertical),
            scale: Some((320, 180)),
            ..Default::default()
        };
        let chain = filter_chain(&opts, &format);
        assert_eq!(
            &chain[..2],
            ["bwdif=mode=send_frame:parity=tff:deint=all", "vflip"]
        );
        assert!(chain[2].starts_with("scale=320:180"), "{chain:?}");
        assert_eq!(
            filter_chain(
                &EncodeOptions {
                    mirror: Some(Mirror::Horizontal),
                    ..Default::default()
                },
                &PixelFormat {
                    subsampling: PixelSubsampling::Yuv420,
                    ..format
                }
            ),
            ["hflip"]
        );
    }

    #[test]
    fn a_flip_that_moves_sited_chroma_runs_at_full_chroma_resolution() {
        let yuv420 = PixelFormat {
            pix_fmt: 0,
            bit_depth: 10,
            subsampling: PixelSubsampling::Yuv420,
        };
        let flip = |mirror, loc| {
            filter_chain(
                &EncodeOptions {
                    mirror: Some(mirror),
                    chroma_loc: Some(loc),
                    ..Default::default()
                },
                &yuv420,
            )
        };
        assert_eq!(
            flip(Mirror::Horizontal, "left"),
            [
                "scale=iw:ih:in_chroma_loc=left,format=yuv444p10le",
                "hflip",
                "scale=iw:ih:in_chroma_loc=left:out_chroma_loc=left",
                "format=yuv420p10le",
            ]
        );
        assert_eq!(
            flip(Mirror::Vertical, "topleft")[..2],
            [
                "scale=iw:ih:in_chroma_loc=topleft,format=yuv444p10le",
                "vflip"
            ]
        );
        assert_eq!(flip(Mirror::Vertical, "left"), ["vflip"]);
        assert_eq!(flip(Mirror::Horizontal, "center"), ["hflip"]);
        assert!(!Mirror::Vertical.moves_chroma("topleft", PixelSubsampling::Yuv422));
        assert!(Mirror::Horizontal.moves_chroma("left", PixelSubsampling::Yuv422));
    }

    #[test]
    fn auto_hdr_skipped_when_manual_override() {
        let config = cfg(params(&[("color-primaries", 1)]));
        let opts = EncodeOptions {
            hdr_args: vec![
                "--color-primaries".into(),
                "9".into(),
                "--transfer-characteristics".into(),
                "16".into(),
            ],
            fps_num: 24,
            fps_den: 1,
            ..Default::default()
        };

        let args = merged_encoder_args(&config, &opts);
        let pos = args.iter().position(|a| a == "--color-primaries").unwrap();
        assert_eq!(args[pos + 1], "1");
        assert_eq!(args.iter().filter(|a| *a == "--color-primaries").count(), 1);
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--transfer-characteristics" && w[1] == "16")
        );
    }
}
