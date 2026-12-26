use anyhow::{Context, Result, bail};
use std::io::Write;
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::av1::{FilmGrain, GrainModel};
use crate::ffms2::{self, Flip, GrainMode, Index, Options, PixelFormat, PixelLayout};

#[derive(Debug, Default, Clone)]
pub struct FrameHdrMetadata {
    pub dovi_rpu: Option<Vec<u8>>,
    pub hdr10plus: Option<Vec<u8>>,
}

/// crop=W:H:X:Y, applied in the Y4M pipe so the encoder only sees the cropped frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub w: u32,
    pub h: u32,
    pub x: u32,
    pub y: u32,
}

impl Crop {
    pub fn from_str(s: &str) -> Option<Self> {
        let s = s.trim_start_matches("crop=");
        let p: Vec<&str> = s.split(':').collect();
        if p.len() != 4 {
            return None;
        }
        Some(Crop {
            w: p[0].parse().ok()?,
            h: p[1].parse().ok()?,
            x: p[2].parse().ok()?,
            y: p[3].parse().ok()?,
        })
    }

    /// Even edges, inside the source. The single check; Y4M pointer arithmetic,
    /// half-sized chroma and FFVship's edge offsets all rely on it.
    pub fn normalized(self, src_w: u32, src_h: u32) -> Option<Self> {
        let c = Crop {
            w: self.w & !1,
            h: self.h & !1,
            x: self.x & !1,
            y: self.y & !1,
        };
        if c.w == 0 || c.h == 0 {
            return None;
        }
        if c.x.checked_add(c.w)? > src_w || c.y.checked_add(c.h)? > src_h {
            return None;
        }
        Some(c)
    }

    /// A Y4M reader takes the chroma size from the header, rounded up.
    fn chroma(self) -> Self {
        Crop {
            w: self.w.div_ceil(2),
            h: self.h.div_ceil(2),
            x: self.x / 2,
            y: self.y / 2,
        }
    }

    pub fn to_filter(self) -> String {
        format!("crop={}:{}:{}:{}", self.w, self.h, self.x, self.y)
    }

    /// Smallest rectangle containing both, so no sample's content is cut away.
    pub fn union(self, other: Self) -> Self {
        // Runs on raw cropdetect output, before `normalized` rejects anything.
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self
            .x
            .saturating_add(self.w)
            .max(other.x.saturating_add(other.w));
        let bottom = self
            .y
            .saturating_add(self.h)
            .max(other.y.saturating_add(other.h));
        Crop {
            w: right - x,
            h: bottom - y,
            x,
            y,
        }
    }
}

#[cfg(test)]
mod crop_tests;

/// The 4:2:0 format frames are read in, at 8 or 10 bits.
#[derive(Debug, Clone, Copy)]
pub struct FrameFormat {
    pub pixel_format: PixelFormat,
    pub bit_depth: u32,
}

impl FrameFormat {
    fn with_depth(depth: u8) -> Result<Self> {
        let name = match depth {
            8 => "yuv420p",
            10 => "yuv420p10le",
            _ => bail!("no pixel format available for 4:2:0 at {depth}-bit"),
        };
        Ok(FrameFormat {
            pixel_format: PixelFormat::from_name(name)
                .with_context(|| format!("FFmpeg does not know {name}"))?,
            bit_depth: depth.into(),
        })
    }

    fn of_source(format: PixelFormat) -> Result<Self> {
        if let Some(layout) = format.layout()
            && layout.plain_yuv
            && is_420(&layout)
            && matches!(layout.depth, 8 | 10)
        {
            return Ok(FrameFormat {
                pixel_format: format,
                bit_depth: layout.depth,
            });
        }
        let video = match format.name() {
            Some(name) => format!("is {name}"),
            None => "has an unknown pixel format".to_string(),
        };
        bail!(
            "the video {video}, and avet takes 4:2:0 at 8 or 10 bits only: convert the source to yuv420p or yuv420p10le first"
        )
    }

    pub fn y4m_colorspace(&self) -> &'static str {
        if self.bit_depth > 8 { "420p10" } else { "420" }
    }

    pub fn bytes_per_sample(&self) -> usize {
        if self.bit_depth > 8 { 2 } else { 1 }
    }
}

pub fn output_depth(decoded: &FrameFormat, target_bit_depth: Option<u8>) -> u8 {
    target_bit_depth.unwrap_or(decoded.bit_depth as u8)
}

pub fn conversion_note(decoded: &FrameFormat, target_bit_depth: Option<u8>) -> Option<String> {
    let depth = output_depth(decoded, target_bit_depth);
    (u32::from(depth) != decoded.bit_depth).then(|| {
        format!(
            "bit-depth conversion: {}-bit to {depth}-bit",
            decoded.bit_depth
        )
    })
}

pub fn pixel_layout_of(name: &str) -> Option<PixelLayout> {
    PixelFormat::from_name(name)?.layout()
}

pub fn is_420(layout: &PixelLayout) -> bool {
    (layout.log2_chroma_w, layout.log2_chroma_h) == (1, 1)
}

pub fn not_yuv(layout: &PixelLayout) -> bool {
    layout.rgb || layout.components <= 2
}

/// libavutil keeps the multipliers and offsets less 128 and 256; what the bitstream leaves out reads as 0.
fn coded_film_grain(p: &ffms2::FilmGrain) -> FilmGrain {
    let lag = p.ar_coeff_lag.clamp(0, 3) as usize;
    let luma_coeffs = 2 * lag * (lag + 1);
    let coded = |coeffs: &[i8], n: usize, coded: bool| {
        let mut out = vec![0; n];
        if coded {
            out[..coeffs.len().min(n)].copy_from_slice(&coeffs[..coeffs.len().min(n)]);
        }
        out
    };
    let chroma_coded = luma_coeffs + usize::from(!p.y_points.is_empty());
    let chroma = |plane: usize| {
        let points = p.uv_points[plane].clone();
        let coeffs = coded(
            &p.ar_coeffs_uv[plane][..chroma_coded],
            luma_coeffs + 1,
            !points.is_empty() || p.chroma_scaling_from_luma,
        );
        let mult = if points.is_empty() {
            (0, 0, 0)
        } else {
            (
                (p.uv_mult[plane] + 128).clamp(0, 255) as u8,
                (p.uv_mult_luma[plane] + 128).clamp(0, 255) as u8,
                (p.uv_offset[plane] + 256).clamp(0, 511) as u16,
            )
        };
        (points, coeffs, mult)
    };
    let (cb_points, ar_coeffs_cb, (cb_mult, cb_luma_mult, cb_offset)) = chroma(0);
    let (cr_points, ar_coeffs_cr, (cr_mult, cr_luma_mult, cr_offset)) = chroma(1);
    FilmGrain {
        seed: p.seed as u16,
        model: GrainModel {
            ar_coeff_lag: lag as u8,
            ar_coeff_shift: p.ar_coeff_shift as u8,
            grain_scale_shift: p.grain_scale_shift as u8,
            scaling_shift: p.scaling_shift as u8,
            chroma_scaling_from_luma: p.chroma_scaling_from_luma,
            overlap: p.overlap,
            cb_mult,
            cb_luma_mult,
            cb_offset,
            cr_mult,
            cr_luma_mult,
            cr_offset,
            ar_coeffs_y: coded(&p.ar_coeffs_y, luma_coeffs, !p.y_points.is_empty()),
            y_points: p.y_points.clone(),
            cb_points,
            cr_points,
            ar_coeffs_cb,
            ar_coeffs_cr,
        },
    }
}

#[derive(Clone)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub sar_num: u32,
    pub sar_den: u32,
    pub num_frames: u32,
    pub format: FrameFormat,
    pub rotated_or_mirrored: bool,
    pub misread_by_ffvship: bool,
}

pub struct VideoSource {
    video: ffms2::VideoSource,
    pub info: VideoInfo,
    pub decoded: FrameFormat,
}

#[derive(Default, Clone, Copy)]
pub struct OpenOpts {
    pub target_bit_depth: Option<u8>,
    pub apply_film_grain: bool,
    pub decode_threads: Option<u16>,
}

impl VideoSource {
    pub fn open(source_file: &Path, index_file: &Path, opts: OpenOpts) -> Result<Self> {
        let index = Index::load(index_file)?;
        let options = Options {
            grain: if opts.apply_film_grain {
                GrainMode::Apply
            } else {
                GrainMode::Export
            },
            threads: opts.decode_threads.unwrap_or(1),
        };
        let mut video = ffms2::VideoSource::open(source_file, &index, options)?;

        let first = video.frame(0)?;
        let (width, height) = (first.width(), first.height());
        let decoded = FrameFormat::of_source(first.format())?;
        let depth = output_depth(&decoded, opts.target_bit_depth);
        let format = if u32::from(depth) == decoded.bit_depth {
            decoded
        } else {
            FrameFormat::with_depth(depth)?
        };
        video.set_output(format.pixel_format, width, height)?;

        let p = video.properties();
        let info = VideoInfo {
            width,
            height,
            fps_num: p.frame_rate.0 as u32,
            fps_den: p.frame_rate.1 as u32,
            sar_num: p.sample_aspect_ratio.0.max(0) as u32,
            sar_den: p.sample_aspect_ratio.1.max(1) as u32,
            num_frames: p.frame_count as u32,
            format,
            rotated_or_mirrored: p.flip != Flip::None || p.rotation != 0,
            misread_by_ffvship: index.is_misread_by_ffms2(),
        };
        Ok(VideoSource {
            video,
            info,
            decoded,
        })
    }

    pub fn timestamps_ms(&self) -> Vec<f64> {
        self.video.timestamps_ms().collect()
    }

    pub fn has_field_packets(&self) -> bool {
        self.video.has_field_packets()
    }

    pub fn decode_positions(&self) -> (Vec<usize>, usize) {
        self.video.decode_positions()
    }

    /// The film grain of frames `start..=end`, which is not in the pictures.
    pub fn film_grain(&mut self, start: u64, end: u64) -> Result<Vec<Option<FilmGrain>>> {
        (start..=end)
            .map(|n| {
                let frame = self.video.frame(n as usize)?;
                Ok(frame.film_grain().as_ref().map(coded_film_grain))
            })
            .collect()
    }

    pub fn write_y4m_range<W: Write>(
        &mut self,
        writer: &mut W,
        start: u64,
        end: u64,
        crop: Option<Crop>,
        mut hdr_metadata: Option<&mut Vec<FrameHdrMetadata>>,
    ) -> Result<()> {
        let info = &self.info;
        let sar = if info.sar_num > 0 && info.sar_den > 0 {
            format!("{}:{}", info.sar_num, info.sar_den)
        } else {
            "0:0".to_string()
        };
        let whole = Crop {
            w: info.width,
            h: info.height,
            x: 0,
            y: 0,
        };
        if let Some(c) = crop
            && c.normalized(info.width, info.height) != Some(c)
        {
            bail!(
                "crop {}:{}:{}:{} does not fit source {}x{} (or has odd edges)",
                c.w,
                c.h,
                c.x,
                c.y,
                info.width,
                info.height
            );
        }
        let c = crop.unwrap_or(whole);

        writeln!(
            writer,
            "YUV4MPEG2 W{} H{} F{}:{} Ip A{sar} C{}",
            c.w,
            c.h,
            info.fps_num,
            info.fps_den,
            info.format.y4m_colorspace()
        )
        .context("write Y4M header")?;

        let sample = info.format.bytes_per_sample();
        let chroma = c.chroma();
        for n in start..=end {
            let frame = self
                .video
                .frame(n as usize)
                .with_context(|| format!("decode frame {n}"))?;
            writer.write_all(b"FRAME\n").context("write FRAME marker")?;
            if let Some(out) = hdr_metadata.as_deref_mut() {
                out.push(FrameHdrMetadata {
                    dovi_rpu: frame.dolby_vision_rpu().map(<[u8]>::to_vec),
                    hdr10plus: frame
                        .hdr10_plus()
                        .with_context(|| format!("read frame {n}"))?,
                });
            }
            for (i, part) in [c, chroma, chroma].into_iter().enumerate() {
                let plane = frame
                    .plane(i)
                    .with_context(|| format!("frame {n} has no plane {i}"))?;
                let left = part.x as usize * sample;
                let bytes = part.w as usize * sample;
                for row in plane
                    .data
                    .chunks(plane.stride)
                    .skip(part.y as usize)
                    .take(part.h as usize)
                {
                    writer
                        .write_all(&row[left..left + bytes])
                        .context("write frame plane")?;
                }
            }
        }
        writer.flush().context("flush Y4M")
    }
}

fn build_index(source_file: &Path) -> Result<Index> {
    let secs = crate::ext::whole_file_timeout(source_file, 3600);
    let deadline = Instant::now() + Duration::from_secs(secs);
    Index::build(source_file, |_, _| {
        if Instant::now() < deadline {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    })
    .with_context(|| format!("index {}", source_file.display()))
}

fn joined_clips(source_file: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "the timestamps of {} jump back, as in clips joined without a remux, and the sound would drift from the picture: remux it with ffmpeg first",
        source_file.display()
    )
}

/// mkvmerge copies a video that starts over with the times it has.
pub fn check_copied_times(source_file: &Path) -> Result<()> {
    if build_index(source_file)?.jumps_back() {
        return Err(joined_clips(source_file));
    }
    Ok(())
}

pub fn packets_path(index_file: &Path) -> std::path::PathBuf {
    index_file.with_extension("packets")
}

pub fn write_index(source_file: &Path, index_file: &Path) -> Result<()> {
    let index = build_index(source_file)?;
    if index.jumps_back() && !index.has_only_video() {
        return Err(joined_clips(source_file));
    }
    anyhow::ensure!(
        !index.has_lone_fields(),
        "{} is HEVC that has each field as a picture of its own, which can't be deinterlaced: join the fields with ffmpeg's weave filter first",
        source_file.display()
    );

    // Scratch name: the next run would read a partial file as "reusing existing index".
    let tmp = index_file.with_extension("ffindex.part");
    if let Err(e) = index.save(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    crate::resume::write_atomic(
        &packets_path(index_file),
        &serde_json::to_vec(index.packets())?,
    )?;
    std::fs::rename(&tmp, index_file)
        .with_context(|| format!("rename {} to {}", tmp.display(), index_file.display()))
}

#[cfg(test)]
mod tests;
