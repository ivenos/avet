use anyhow::{Context, Result};
use std::path::Path;

use crate::config::{Config, TargetQualityConfig};
use crate::encode::EncodeOptions;
use crate::resume::TempDir;
use crate::target_quality;

/// The crf under target_quality only seeds the probe search, and avet adds `--lp` on a single CPU.
pub(super) fn fingerprint_args(config: &Config, merged_args: &[String]) -> Vec<String> {
    let mut args = merged_args.to_vec();
    if config.target_quality.is_some() {
        args = without_arg(&args, "--crf");
    }
    if !config.encoder_params.contains_key("lp") {
        args = without_arg(&args, "--lp");
    }
    args
}

/// The args without one `--flag value` pair.
fn without_arg(args: &[String], flag: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut skip = false;
    for (i, a) in args.iter().enumerate() {
        if skip {
            skip = false;
            continue;
        }
        if a == flag && i + 1 < args.len() {
            skip = true;
            continue;
        }
        out.push(a.clone());
    }
    out
}

pub(super) fn profile_fingerprint(
    encoder: Option<crate::config::Encoder>,
    merged_args: &[String],
    opts: &EncodeOptions,
    scene_cfg: &crate::config::SceneDetectionConfig,
    tq: Option<&TargetQualityConfig>,
) -> String {
    // Without `..`, so a new field has to be placed; the skipped ones are in `merged_args` or follow from the source.
    let EncodeOptions {
        hdr_args: _,
        keyint: _,
        chroma_loc: _,
        scale,
        crop,
        deinterlace,
        film_frames,
        fps_num,
        fps_den,
        target_bit_depth,
        dynamic_hdr,
        hdr10plus_frames,
        misread_by_ffvship,
        film_grain,
        apply_film_grain,
        restore_film_grain,
    } = opts;
    let mut parts = vec![
        format!("{encoder:?}"),
        merged_args.join(" "),
        format!("{scale:?}"),
        format!("{crop:?}"),
        format!("{target_bit_depth:?}"),
        // The chunks' IVF time base, which concat_ivf requires to match.
        format!("fps={fps_num}/{fps_den}"),
        format!("scene_detection {}", changed_fields(scene_cfg)),
        tq.map_or_else(String::new, |tq| {
            format!("target_quality {}", changed_fields(tq))
        }),
    ];
    if let Some(order) = deinterlace {
        parts.push(format!("deinterlace={order:?}"));
    }
    if !film_frames.is_empty() {
        parts.push(format!("film_frames={film_frames:?}"));
    }
    if *misread_by_ffvship {
        parts.push("misread_by_ffvship".to_string());
    }
    if film_grain.is_some() {
        parts.push("source_film_grain".to_string());
    }
    if *apply_film_grain {
        parts.push("apply_film_grain".to_string());
    }
    if *restore_film_grain {
        parts.push("restore_film_grain".to_string());
    }
    if dynamic_hdr.any() {
        parts.push(format!("{dynamic_hdr:?}"));
        // The bitstream values and the decoder's fallback are not the same metadata.
        parts.push(format!(
            "hdr10plus_bitstream={}",
            hdr10plus_frames.is_some()
        ));
    }
    format!("{:016x}", crate::resume::stable_hash(&parts.join("|")))
}

/// Only the fields off their default, so a key a later release adds keeps every fingerprint.
fn changed_fields<T: serde::Serialize + Default>(value: &T) -> String {
    let fields = |v: &T| match serde_json::to_value(v) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let default = fields(&T::default());
    fields(value)
        .into_iter()
        .filter(|(key, v)| default.get(key) != Some(v))
        .map(|(key, v)| format!("{key}={v}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A probe killed mid-run leaves its encode behind, and nothing else in the temp dir's
/// housekeeping knows those names.
pub(super) fn sweep_probe_leftovers(dir: &Path, stem: &str) {
    const PREFIXES: [&str; 5] = [
        "probe_",
        "cvvdp_",
        "cambi_",
        target_quality::Reference::PREFIX,
        crate::grain::PREFIX,
    ];

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if PREFIXES.iter().any(|p| name.starts_with(p))
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::debug!("[{stem}] removed {removed} leftover probe file(s)");
    }
}

/// Index and crop cache survive a profile change; they depend only on the source.
pub(super) fn invalidate_stale_cache(temp: &TempDir, fingerprint: &str, stem: &str) -> Result<()> {
    let prev = match std::fs::read_to_string(&temp.fingerprint_path) {
        Ok(prev) => Some(prev),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e).with_context(|| format!("read {}", temp.fingerprint_path.display()));
        }
    };
    if prev.as_deref() == Some(fingerprint) {
        return Ok(());
    }
    if prev.is_some() {
        tracing::warn!("[{stem}] encode profile changed, discarding cached scenes and chunks");
        // A leftover that survives would be resumed under the new fingerprint.
        discard_encode_state(temp)?;
    }
    crate::resume::write_atomic(&temp.fingerprint_path, fingerprint.as_bytes())
}

pub(super) fn discard_encode_state(temp: &TempDir) -> Result<()> {
    discard_file(&temp.scenes_path, temp)?;
    discard_file(&temp.done_path, temp)?;
    discard_file(&temp.tq_path, temp)?;
    if let Err(e) = std::fs::remove_dir_all(&temp.chunks_dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e)
            .with_context(|| format!("discard the stale state in {}", temp.path.display()));
    }
    temp.create_dirs()
}

pub(super) fn discard_file(path: &Path, temp: &TempDir) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("discard the stale state in {}", temp.path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SceneDetectionConfig;
    use crate::hdr::DynamicHdr;
    use crate::source::Crop;

    fn opts() -> EncodeOptions {
        EncodeOptions {
            fps_num: 24,
            fps_den: 1,
            ..Default::default()
        }
    }

    #[test]
    fn fingerprint_changes_with_profile() {
        use crate::config::Encoder;
        let args = vec!["--crf".to_string(), "28".to_string()];
        let sc = SceneDetectionConfig::default();
        let enc = Some(Encoder::SvtAv1);
        let base = profile_fingerprint(enc, &args, &opts(), &sc, None);

        assert_eq!(base, profile_fingerprint(enc, &args, &opts(), &sc, None));

        // Resuming across a switch would merge one binary's chunks into the other's.
        assert_ne!(
            base,
            profile_fingerprint(Some(Encoder::SvtAv1Hdr), &args, &opts(), &sc, None)
        );

        let args2 = vec!["--crf".to_string(), "30".to_string()];
        assert_ne!(base, profile_fingerprint(enc, &args2, &opts(), &sc, None));

        let mut o = opts();
        o.scale = Some((1920, 1080));
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let tq = crate::config::TargetQualityConfig {
            jod: 9.6,
            ..Default::default()
        };
        assert_ne!(
            base,
            profile_fingerprint(enc, &args, &opts(), &sc, Some(&tq))
        );
        let higher = crate::config::TargetQualityConfig {
            jod: 9.7,
            ..Default::default()
        };
        assert_ne!(
            profile_fingerprint(enc, &args, &opts(), &sc, Some(&tq)),
            profile_fingerprint(enc, &args, &opts(), &sc, Some(&higher))
        );

        let mut o = opts();
        o.dynamic_hdr = DynamicHdr {
            hdr10plus: true,
            dolby_vision: false,
        };
        let hdr10plus = profile_fingerprint(enc, &args, &o, &sc, None);
        assert_ne!(base, hdr10plus);
        o.dynamic_hdr.dolby_vision = true;
        assert_ne!(hdr10plus, profile_fingerprint(enc, &args, &o, &sc, None));

        // Falling back to the decoder's values must not resume onto bitstream chunks.
        let mut o = opts();
        o.dynamic_hdr = DynamicHdr {
            hdr10plus: true,
            dolby_vision: false,
        };
        o.hdr10plus_frames = Some(crate::hevc::Hdr10PlusFrames::default());
        assert_ne!(hdr10plus, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.fps_den = 2;
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.misread_by_ffvship = true;
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.apply_film_grain = true;
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.crop = Some(Crop {
            w: 1920,
            h: 800,
            x: 0,
            y: 140,
        });
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.target_bit_depth = Some(10);
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.deinterlace = Some(crate::interlace::FieldOrder::Tff);
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.restore_film_grain = true;
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));
    }

    #[test]
    fn the_lp_avet_adds_on_a_single_cpu_leaves_the_fingerprint_as_it_was() {
        let strings = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
        let on_one_cpu = strings(&["--crf", "28", "--lp", "1"]);

        let config = Config::from_str_for_test("encoder = \"svt-av1\"\n").unwrap();
        assert_eq!(
            fingerprint_args(&config, &on_one_cpu),
            strings(&["--crf", "28"])
        );

        let config =
            Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\nlp = 1\n").unwrap();
        assert_eq!(fingerprint_args(&config, &on_one_cpu), on_one_cpu);
    }

    #[test]
    fn a_changed_profile_discards_scenes_chunks_and_target_quality_results() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        invalidate_stale_cache(&temp, "old", "t").unwrap();
        let chunk = temp.chunks_dir.join("00001.ivf");
        for path in [&temp.scenes_path, &temp.done_path, &temp.tq_path, &chunk] {
            std::fs::write(path, "x").unwrap();
        }

        invalidate_stale_cache(&temp, "old", "t").unwrap();
        assert!(temp.tq_path.exists());
        assert!(chunk.exists());

        invalidate_stale_cache(&temp, "new", "t").unwrap();
        for path in [&temp.scenes_path, &temp.done_path, &temp.tq_path, &chunk] {
            assert!(!path.exists(), "{} survived", path.display());
        }
    }

    #[test]
    fn a_restart_sweeps_what_a_killed_measurement_left_behind() {
        let dir = tempfile::TempDir::new().unwrap();
        let leftovers = [
            "probe_00001_30.ivf",
            "cvvdp_00001_30.json",
            "cambi_00001_30.json",
            "reference_00001.mkv",
            "grain_00001.ivf",
        ];
        for name in leftovers {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        let scenes = dir.path().join("scenes.json");
        std::fs::write(&scenes, "[]").unwrap();

        sweep_probe_leftovers(dir.path(), "t");

        for name in leftovers {
            assert!(!dir.path().join(name).exists(), "{name} survived");
        }
        assert!(scenes.exists());
    }

    #[test]
    fn a_key_at_its_default_leaves_the_fingerprint_as_it_was() {
        // What a release adding a key looks like to a job already in flight.
        assert_eq!(changed_fields(&SceneDetectionConfig::default()), "");
        let sc = SceneDetectionConfig {
            min_scene_len: 12,
            speed: crate::config::SceneDetectionSpeedConfig::Fast,
            ..Default::default()
        };
        assert_eq!(changed_fields(&sc), r#"min_scene_len=12,speed="fast""#);

        let tq = crate::config::TargetQualityConfig {
            jod: 9.6,
            max_cambi: Some(5.0),
            ..Default::default()
        };
        assert_eq!(changed_fields(&tq), "jod=9.6,max_cambi=5.0");
    }
}
