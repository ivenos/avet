use std::path::Path;

use avet_tests::{T, copy, mkdirs, write};
use rstest::rstest;

use crate::t;

fn extension(file: &str) -> &str {
    file.rsplit('.').next().unwrap_or(file)
}

fn concat(parts: &[&Path], whole: &Path) {
    let mut bytes = Vec::new();
    for part in parts {
        bytes.extend(
            std::fs::read(part).unwrap_or_else(|error| panic!("{}: {error}", part.display())),
        );
    }
    write(whole, bytes);
}

// HDR10 source: detected, logged, color_transfer in output file
#[rstest]
fn hdr10(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("hdr10.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: HDR10");
    t.assert_color_transfer(&out, "smpte2084");
    t.assert_color_primaries(&out, "bt2020");
    t.assert_log_contains("HDR metadata incomplete");
}

// HLG source: detected, logged, color_transfer in output file
#[rstest]
fn hlg(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("hlg.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: HLG");
    t.assert_color_transfer(&out, "arib-std-b67");
    t.assert_color_primaries(&out, "bt2020");
}

// svt-av1-hdr encoder binary: encode succeeds with HDR10 source
#[rstest]
fn svt_av1_hdr(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("hdr10.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1-hdr\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_file_nonempty(&out);
    t.assert_log_contains("HDR: HDR10");
}

// SDR source: nothing logged as HDR
#[rstest]
fn sdr(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_not_contains("HDR:");
    t.assert_file_nonempty(&out);
}

// Dolby Vision 8.1 + HDR10+: both carried per frame, across chunks and a crop
#[rstest]
#[case::svt_av1("svt-av1")]
#[case::svt_av1_essential("svt-av1-essential")]
fn dv81_hdr10plus(t: T, #[case] encoder: &str) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv81_hdr10plus.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        format!(
            "encoder = \"{encoder}\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ncrop = true\n[scene_detection]\nextra_split = 24\n"
        ),
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: Dolby Vision profile 8 (carried as AV1 profile 10)");
    t.assert_log_contains("encoding: 2 chunks,");
    t.assert_video_frames(&out, 48);
    t.assert_video_height(&out, 280);
    t.assert_dovi_record(&out, "10,1");
    t.assert_frames_with_side_data(&out, "Dolby Vision Metadata", 48);
    t.assert_hdr10plus_matches(&out, &t.fixture("dv81_hdr10plus.mkv"));
    t.assert_dovi_matches(&out, &t.fixture("dv81_hdr10plus.mkv"));
    t.assert_color_transfer(&out, "smpte2084");
    match encoder {
        "svt-av1-essential" => t.assert_log_contains("luminance-qp-bias=0"),
        _ => t.assert_log_not_contains("luminance-qp-bias"),
    }
    // mkvmerge copies frame 0's metadata OBUs into av1C; avet removes them again.
    let extradata = t
        .ffprobe()
        .args("-v error")
        .arg(&out)
        .args("-select_streams v:0 -show_entries stream=extradata_size -of default=nw=1:nk=1")
        .stdout();
    if !extradata.parse::<i64>().is_ok_and(|bytes| bytes < 100) {
        t.fail(format!(
            "{encoder}: av1C still carries frame metadata: {extradata} bytes"
        ));
    }
}

// Same source with dv = false, scaled: HDR10+ stays, the RPU does not
#[rstest]
fn hdr10plus_only(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv81_hdr10plus.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1-hdr\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ndv    = false\nscale = 180\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("RPU dropped");
    t.assert_video_height(&out, 180);
    t.assert_dovi_record(&out, "");
    t.assert_frames_with_side_data(&out, "Dolby Vision", 0);
    t.assert_hdr10plus_matches(&out, &t.fixture("dv81_hdr10plus.mkv"));
}

// Dolby Vision 5, by its record or by its RPU alone: refused, with dv = false too
#[rstest]
fn dv5(
    t: T,
    #[values("false", "true")] dv: &str,
    #[values("dv5.mkv", "dv5_norecord.mp4")] source: &str,
) {
    let (i, o) = t.folders();
    copy(
        &t.fixture(source),
        &i.join(format!("p/test.{}", extension(source))),
    );
    write(
        &i.join("p/encode.toml"),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ndv = {dv}\n"
        ),
    );
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains("has an IPT base layer");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_file_exists(&o.join(".avet_test/.failed"));
}

// Dolby Vision 8.4 on HLG: profile 10.4
#[rstest]
fn dv84(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv84.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_not_contains("HDR metadata incomplete");
    t.assert_color_transfer(&out, "arib-std-b67");
    t.assert_dovi_record(&out, "10,4");
    t.assert_frames_with_side_data(&out, "Dolby Vision Metadata", 48);
}

// Dolby Vision 7 FEL, base and enhancement layer in one track: profile 10.1
#[rstest]
fn dv7(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv7_fel.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: Dolby Vision profile 7 (carried as AV1 profile 10)");
    t.assert_video_height(&out, 360);
    t.assert_video_frames(&out, 48);
    t.assert_dovi_record(&out, "10,1");
    t.assert_frames_with_side_data(&out, "Dolby Vision Metadata", 48);
    // The fixture's RPU maps chroma for the enhancement layer, which the output doesn't have.
    let mapped = t.dovi_fields(&out).iter().position(|frame| {
        frame.contains("mapping_idc_name=mmr") || !frame.contains("nlq_method_idc_name=none")
    });
    if let Some(frame) = mapped {
        t.fail(format!(
            "frame {frame} still has the mapping of the enhancement layer"
        ));
    }
}

// Dolby Vision 7 with dv = false: the HDR10 base layer alone
#[rstest]
fn dv7_without_dv(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv7_fel.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ndv  = false\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("RPU dropped");
    t.assert_color_transfer(&out, "smpte2084");
    t.assert_dovi_record(&out, "");
    t.assert_frames_with_side_data(&out, "Dolby Vision", 0);
}

// Dolby Vision at 8 bits: the base layer alone, as AV1 has it in 10 bits only
#[rstest]
fn dv_at_8_bits(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv81_hdr10plus.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nbit_depth = 8\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("RPU dropped");
    t.assert_video_pix_fmt(&out, "yuv420p");
    t.assert_dovi_record(&out, "");
    t.assert_frames_with_side_data(&out, "Dolby Vision", 0);
}

// The same Dolby Vision + HDR10+ stream from MPEG-TS and MP4
#[rstest]
#[case::m2ts("m2ts")]
#[case::mp4("mp4")]
fn dv_container(t: T, #[case] ext: &str) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let source = t.fixture(&format!("dv81_hdr10plus.{ext}"));
    copy(&source, &i.join(format!("p/test.{ext}")));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_video_frames(&out, 48);
    t.assert_dovi_record(&out, "10,1");
    t.assert_frames_with_side_data(&out, "Dolby Vision Metadata", 48);
    t.assert_dovi_matches(&out, &source);
    t.assert_hdr10plus_matches(&out, &source);
}

// video = copy: the source's Dolby Vision and HDR10+ pass through untouched
#[rstest]
fn video_copy(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv81_hdr10plus.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "[avet]\nvideo = \"copy\"\ndv    = false\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_video_codec(&out, "hevc");
    t.assert_dovi_record(&out, "8,1");
    t.assert_dovi_matches(&out, &t.fixture("dv81_hdr10plus.mkv"));
    t.assert_frames_with_side_data(&out, "SMPTE2094-40", 48);
}

// HDR10+ that stops: the last value carries on behind a seek and past an MP4 cut
#[rstest]
fn sparse_hdr10plus(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("hdr10plus_sparse.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[scene_detection]\nextra_split = 24\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR10+: reading it from the bitstream");
    t.assert_log_contains("encoding: 4 chunks,");
    t.assert_video_frames(&out, 96);
    t.assert_frames_with_side_data(&out, "SMPTE2094-40", 96);
    t.assert_hdr10plus_matches(&out, &t.fixture("hdr10plus_sparse.mkv"));
}

#[rstest]
fn sparse_hdr10plus_cut(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let cut = t.dir.join("cut.mp4");
    t.ff()
        .args("-ss 0.5 -i")
        .arg(t.fixture("hdr10plus_sparse.mkv"))
        .args("-map 0:v:0 -c copy")
        .arg(&cut)
        .output();
    let discarded = t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries packet=flags -of csv=p=0")
        .arg(&cut)
        .stdout()
        .lines()
        .filter(|line| line.contains('D'))
        .count();
    if discarded == 0 {
        t.fail("the cut MP4 has no discarded pictures to test with");
    }
    copy(&cut, &i.join("p/test.mp4"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[scene_detection]\nextra_split = 24\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR10+: reading it from the bitstream");
    t.assert_log_not_contains("using the decoder's values");
    t.assert_hdr10plus_matches(&out, &cut);
}

// No RPU on the very first picture: the output still carries a Dolby Vision record, and frame 0 the RPU of frame 1
#[rstest]
fn dv_late_rpu(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv81_late_rpu.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ndv = true\n[scene_detection]\nextra_split = 24\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("the first frame has no readable Dolby Vision RPU");
    t.assert_video_frames(&out, 49);
    t.assert_dovi_record(&out, "10,1");
    t.assert_frames_with_side_data(&out, "Dolby Vision Metadata", 49);
    let rest = t.dir.join("rest.hevc");
    let first = t.dir.join("first.hevc");
    let expected = t.dir.join("expected.hevc");
    let reference = t.dir.join("expected.mkv");
    t.ff()
        .arg("-i")
        .arg(t.fixture("dv81_late_rpu.mkv"))
        .args("-map 0:v:0 -c copy -bsf:v")
        .arg(r"noise=drop=eq(n\,0)")
        .arg(&rest)
        .output();
    t.ff()
        .arg("-i")
        .arg(&rest)
        .args("-frames:v 1 -c copy")
        .arg(&first)
        .output();
    concat(&[&first, &rest], &expected);
    t.mkvmerge()
        .args("-q -o")
        .arg(&reference)
        .args("--default-duration 0:24fps")
        .arg(&expected)
        .output();
    t.assert_dovi_matches(&out, &reference);
}

// a damaged HDR10+ cache is read from the bitstream again, not swapped for the decoder's values
#[rstest]
fn damaged_hdr10plus_cache(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let out = o.join("test.mkv");
    mkdirs(&i.join("p"));
    mkdirs(&o.join(".avet_test"));
    copy(&t.fixture("hdr10plus_sparse.mkv"), &i.join("p/test.mkv"));
    write(&o.join(".avet_test/hdr10plus.json"), "{\"frames\": [");
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[scene_detection]\nextra_split = 24\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("reading HDR10+ from the bitstream again");
    t.assert_frames_with_side_data(&out, "SMPTE2094-40", 96);
}

// HLG as some cameras write it, BT.2020 in the VUI and HLG in an alternative transfer SEI
#[rstest]
fn hlg_sei(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let source = i.join("p/test.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 24 -pix_fmt yuv420p10le")
        .args("-c:v libx265 -preset ultrafast")
        .args("-x265-params log-level=error:colorprim=bt2020:transfer=bt2020-10:colormatrix=bt2020nc:atc-sei=18")
        .arg(&source)
        .output();
    if t.stream_value(&source, "v:0", "stream=color_transfer") != "bt2020-10" {
        t.fail("HLG SEI: the source's VUI is not BT.2020");
    }
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: HLG");
    t.assert_color_transfer(&out, "arib-std-b67");
}

// Dolby Vision RPUs that stop mid-chunk: the frames after them carry none
#[rstest]
fn dv_rpu_stops(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("dv81_rpu_stops.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ndv = true\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("encoding: 1 chunk,");
    t.assert_log_contains("24 of 72 frames have no Dolby Vision metadata");
    t.assert_video_frames(&out, 72);
    t.assert_frames_with_side_data(&out, "Dolby Vision Metadata", 48);
}

// HDR10 and HDR10+ in an M2TS cut mid-GOP with a stream copy, whose first 48 packets decode nothing
#[rstest]
fn hdr10plus_cut(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let cut = t.dir.join("cut.m2ts");
    let source = i.join("p/test.m2ts");
    t.ff()
        .arg("-i")
        .arg(t.fixture("hdr10plus_gop.mkv"))
        .args("-ss 0.4 -c copy -copyinkf -mpegts_m2ts_mode 1")
        .arg(&cut)
        .output();
    copy(&cut, &source);
    let decoded = t
        .ffprobe()
        .args("-v quiet -select_streams v:0 -read_intervals %+#48 -show_frames -show_entries frame=pts -of csv=p=0")
        .arg(&source)
        .stdout()
        .lines()
        .count();
    if decoded != 0 {
        t.fail(format!(
            "HDR10+ cut: the first 48 packets decode {decoded} frames"
        ));
    }
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&i, &o).scene_repair().must_run(&out, 120);
    t.assert_log_contains("HDR: HDR10+");
    t.assert_log_not_contains("HDR metadata incomplete");
    t.assert_hdr_static_match(&out, &t.fixture("hdr10plus_gop.mkv"));
    t.assert_frames_with_side_data(
        &out,
        "SMPTE2094-40",
        t.packet_count(&out).parse().unwrap_or(usize::MAX),
    );
    t.assert_hdr10plus_matches(&out, &cut);
}

// HDR10+ in an M2TS whose timestamps start over
#[rstest]
fn hdr10plus_restarting_timestamps(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let part = t.dir.join("part.m2ts");
    let source = t.dir.join("both.m2ts");
    t.ff()
        .arg("-i")
        .arg(t.fixture("hdr10plus_sparse.mkv"))
        .args("-map 0:v:0 -c copy -mpegts_m2ts_mode 1")
        .arg(&part)
        .output();
    concat(&[&part, &part], &source);
    copy(&source, &i.join("p/test.m2ts"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_not_contains("using the decoder's values");
    t.assert_hdr10plus_matches(&out, &source);
}

// HDR10+ from the fourth second on, past the first 48 packets: detected and carried
#[rstest]
fn hdr10plus_late(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let lead = t.dir.join("lead.hevc");
    let plus = t.dir.join("plus.hevc");
    let all = t.dir.join("all.hevc");
    let source = t.dir.join("late.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=640x360:rate=24 -frames:v 72")
        .args("-vf format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc")
        .args("-c:v libx265 -preset ultrafast -x265-params")
        .arg("log-level=error:bframes=4:keyint=24:scenecut=0:hdr10=1:max-cll=1000,400:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)")
        .arg(&lead)
        .output();
    t.ff()
        .arg("-i")
        .arg(t.fixture("hdr10plus_sparse.mkv"))
        .args("-map 0:v:0 -c copy")
        .arg(&plus)
        .output();
    concat(&[&lead, &plus], &all);
    t.mkvmerge()
        .args("-q -o")
        .arg(&source)
        .args("--default-duration 0:24fps")
        .arg(&all)
        .output();
    copy(&source, &i.join("p/test.mkv"));
    let early = t
        .ffprobe()
        .args("-v error -select_streams v:0 -read_intervals %+#48 -show_frames -show_entries frame_side_data=side_data_type -of csv=p=0")
        .arg(&source)
        .stdout();
    if early.contains("SMPTE2094-40") {
        t.fail("HDR10+ late: the first 48 packets carry HDR10+");
    }
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: HDR10+");
    t.assert_video_frames(&out, 168);
    t.assert_frames_with_side_data(&out, "SMPTE2094-40", 96);
    t.assert_hdr10plus_matches(&out, &source);
}

// HDR10 whose Matroska Colour element holds only the matrix: the primaries come from the VUI
#[rstest]
fn hdr10_colour(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let source = i.join("p/test.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 24 -pix_fmt yuv420p10le")
        .args("-c:v libx265 -preset ultrafast")
        .args("-x265-params log-level=error:hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:max-cll=1000,400:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)")
        .args("-color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc")
        .arg(&source)
        .output();
    // Since FFmpeg 9.1 (7c2853dfc1), ffprobe fills each colour field the container leaves unset from the bitstream.
    if t.ffprobe()
        .args("-v error -nofind_stream_info -select_streams v:0 -show_entries stream=color_primaries -of default=nw=1:nk=1")
        .arg(&source)
        .stdout()
        != "unknown"
    {
        t.fail("HDR10 colour: the source stream has its primaries");
    }
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: HDR10");
    t.assert_color_primaries(&out, "bt2020");
    t.assert_color_transfer(&out, "smpte2084");
}

// HDR10 at bit_depth = 8 is encoded with a warning
#[rstest]
fn hdr10_8bit(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&t.fixture("hdr10.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nbit_depth = 8\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("[test] HDR: HDR10 is encoded at bit_depth = 8, which shows banding");
    t.assert_video_pix_fmt(&out, "yuv420p");
}

// Dolby Vision in a second video stream, as on a UHD Blu-ray: the base layer alone, and the log says so
#[rstest]
#[case::dv_true("true")]
#[case::dv_false("false")]
fn two_streams(t: T, #[case] dv: &str) {
    let layers = t.fixture("dv81_second_stream.mkv");
    if t.stream_value(&layers, "v:1", "stream_side_data=dv_profile") != "8" {
        t.fail("two streams: the second has no Dolby Vision record");
    }

    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    copy(&layers, &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ndv = {dv}\n"
        ),
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_dovi_record(&out, "");
    if dv == "true" {
        t.assert_log_contains(
            "HDR: Dolby Vision is in a separate video stream: only the base layer is encoded",
        );
    } else {
        t.assert_log_not_contains("separate video stream");
    }
}

fn refused_for(t: &T, message: &str) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 55\n",
    );
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains(message);
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_file_exists(&o.join(".avet_test/.failed"));
}

// a matrix outside BT.601, BT.709 and BT.2020 fails, as the supported sources leave it out; gbr on 4:2:0 is one SVT-AV1 refuses
#[rstest]
#[case::gbr("0", "gbr")]
#[case::ycgco("8", "ycgco")]
#[case::bt2020c("10", "bt2020c")]
#[case::ictcp("14", "ictcp")]
#[case::ycgco_ro("17", "ycgco-ro")]
fn matrix(t: T, #[case] code: &str, #[case] name: &str) {
    let (i, _) = t.folders();
    t.ff()
        .args("-f lavfi -i testsrc2=size=256x144:rate=24 -frames:v 24 -pix_fmt yuv420p10le")
        .args("-c:v libx265 -preset ultrafast")
        .args("-x265-params log-level=error:keyint=24:scenecut=0:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc")
        .args("-bsf:v")
        .arg(format!("hevc_metadata=matrix_coefficients={code}"))
        .arg(i.join("p/test.mkv"))
        .output();
    refused_for(&t, &format!("the video has the {name} color matrix"));
}

fn hevc_parts(t: &T, params_a: &str, frames_a: u32, params_b: &str, frames_b: u32) {
    let (i, _) = t.folders();
    let part = |name: &str, params: &str, frames: u32| {
        let file = t.dir.join(name);
        t.ff()
            .args("-f lavfi -i testsrc2=size=256x144:rate=24 -frames:v")
            .arg(frames.to_string())
            .args("-pix_fmt yuv420p10le -c:v libx265 -preset ultrafast -x265-params")
            .arg(format!(
                "log-level=error:keyint=24:scenecut=0:bframes=0:{params}"
            ))
            .arg(&file)
            .output();
        file
    };
    let a = part("a.hevc", params_a, frames_a);
    let b = part("b.hevc", params_b, frames_b);
    let all = t.dir.join("all.hevc");
    concat(&[&a, &b], &all);
    t.mkvmerge()
        .args("-q -o")
        .arg(i.join("p/test.mkv"))
        .args("--default-duration 0:24fps")
        .arg(&all)
        .output();
}

// SDR frames followed by PQ, the last parameter set in the stream header
#[rstest]
fn matrix_change(t: T) {
    hevc_parts(
        &t,
        "colorprim=bt709:transfer=bt709:colormatrix=bt709",
        60,
        "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        24,
    );
    refused_for(
        &t,
        "color matrix changes inside the video, from bt709 to bt2020nc",
    );
}

// a change after the first 5 s of a Matroska file with H.264 without B-frames, which only the later sampled points read
#[rstest]
fn matrix_change_late(t: T) {
    let (i, _) = t.folders();
    let part = |name: &str, frames: &str, tags: &str| {
        let file = t.dir.join(name);
        t.ff()
            .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v")
            .arg(frames)
            .args("-c:v libx264 -preset ultrafast -pix_fmt yuv420p -x264-params")
            .arg(format!("keyint=24:scenecut=0:repeat-headers=1:{tags}"))
            .arg(&file)
            .output();
        file
    };
    let a = part(
        "a.h264",
        "192",
        "colorprim=bt709:transfer=bt709:colormatrix=bt709",
    );
    let b = part(
        "b.h264",
        "96",
        "colorprim=bt470bg:transfer=smpte170m:colormatrix=bt470bg",
    );
    let all = t.dir.join("all.h264");
    concat(&[&a, &b], &all);
    t.mkvmerge()
        .args("-q -o")
        .arg(i.join("p/test.mkv"))
        .args("--default-duration 0:24fps")
        .arg(&all)
        .output();
    refused_for(
        &t,
        "color matrix changes inside the video, from bt709 to bt470bg",
    );
}

// the transfer alone goes from SDR to PQ
#[rstest]
fn transfer_change(t: T) {
    hevc_parts(
        &t,
        "colorprim=bt2020:transfer=bt2020-10:colormatrix=bt2020nc",
        60,
        "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        24,
    );
    refused_for(
        &t,
        "transfer changes inside the video, from bt2020-10 to smpte2084",
    );
}

// limited range followed by full range, nothing else different
#[rstest]
fn range_change(t: T) {
    let (i, _) = t.folders();
    for (name, range, full, offset) in [("a", "tv", "off", "0"), ("b", "pc", "on", "2")] {
        t.ff()
            .args("-f lavfi -i color=white:size=320x180:rate=24:d=2 -vf")
            .arg(format!("scale=out_range={range},format=yuv420p"))
            .arg("-color_range")
            .arg(range)
            .args("-c:v libx264 -preset ultrafast -bf 2 -x264-params")
            .arg(format!(
                "scenecut=0:keyint=24:repeat-headers=1:colorprim=bt709:transfer=bt709:colormatrix=bt709:fullrange={full}"
            ))
            .args("-f mpegts -output_ts_offset")
            .arg(offset)
            .arg(t.dir.join(format!("{name}.ts")))
            .output();
    }
    concat(
        &[&t.dir.join("a.ts"), &t.dir.join("b.ts")],
        &i.join("p/test.ts"),
    );
    refused_for(&t, "color range changes inside the video, from tv to pc");
}

// SD followed by HD with key frames 2 s apart, none of them right after a sampled point
#[rstest]
fn matrix_change_long_gop(t: T) {
    let (i, _) = t.folders();
    for (name, size, frames, offset, tags) in [
        (
            "sd",
            "720x576",
            "160",
            "0",
            "colorprim=bt470bg:transfer=smpte170m:colormatrix=bt470bg",
        ),
        (
            "hd",
            "1280x720",
            "303",
            "6.4",
            "colorprim=bt709:transfer=bt709:colormatrix=bt709",
        ),
    ] {
        t.ff()
            .args("-f lavfi -i")
            .arg(format!("testsrc2=size={size}:rate=25"))
            .arg("-frames:v")
            .arg(frames)
            .args("-c:v libx264 -preset veryfast -bf 3 -pix_fmt yuv420p -x264-params")
            .arg(format!(
                "keyint=50:min-keyint=50:scenecut=0:repeat-headers=1:{tags}"
            ))
            .args("-f mpegts -output_ts_offset")
            .arg(offset)
            .arg(t.dir.join(format!("{name}.ts")))
            .output();
    }
    concat(
        &[&t.dir.join("sd.ts"), &t.dir.join("hd.ts")],
        &i.join("p/test.ts"),
    );
    refused_for(
        &t,
        "color matrix changes inside the video, from bt470bg to bt709",
    );
}

// a range the first frames leave open and the later ones give as full
#[rstest]
fn range_open_then_full(t: T) {
    let (i, _) = t.folders();
    for (name, range, full, seconds, offset) in
        [("a", "tv", "off", "2", "0"), ("b", "pc", "on", "8", "2")]
    {
        t.ff()
            .args("-f lavfi -i")
            .arg(format!("color=white:size=320x180:rate=24:d={seconds}"))
            .arg("-vf")
            .arg(format!("scale=out_range={range},format=yuv420p"))
            .args("-c:v libx264 -preset ultrafast -x264-params")
            .arg(format!(
                "scenecut=0:keyint=24:repeat-headers=1:fullrange={full}"
            ))
            .args("-f mpegts -output_ts_offset")
            .arg(offset)
            .arg(t.dir.join(format!("{name}.ts")))
            .output();
    }
    let source = i.join("p/test.ts");
    concat(&[&t.dir.join("a.ts"), &t.dir.join("b.ts")], &source);
    if t.stream_value(&source, "v:0", "stream=color_range") != "unknown" {
        t.fail("open range fixture: the stream gives a range");
    }
    refused_for(&t, "the video is full range");
}

// HLG named by an alternative transfer SEI on the first key frames only: frames decoded after a seek show the VUI
#[rstest]
fn hlg_sei_keyframes(t: T) {
    let tags = "colorprim=bt2020:transfer=bt2020-10:colormatrix=bt2020nc";
    hevc_parts(&t, &format!("{tags}:atc-sei=18:pic-struct=0"), 48, tags, 48);
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let out = o.join("test.mkv");
    let source = i.join("p/test.mkv");
    let transfers = |interval: &str| {
        t.ffprobe()
            .args("-v error -select_streams v:0 -read_intervals")
            .arg(interval)
            .args("-show_entries frame=color_transfer -of csv=p=0")
            .arg(&source)
            .stdout()
    };
    if transfers("%+#1").replace([',', '\n'], "") != "arib-std-b67" {
        t.fail("SEI fixture: the first frame is not HLG");
    }
    if !transfers("3%+#6").contains("bt2020-10") {
        t.fail("SEI fixture: the frames after a seek carry the SEI too");
    }
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 55\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_contains("HDR: HLG");
    t.assert_color_transfer(&out, "arib-std-b67");
    t.assert_video_frames(&out, 96);
}

// a container tag that disagrees with every frame is not a change inside the video
#[rstest]
fn container_tag(t: T) {
    let (i, o) = t.folders();
    let out = o.join("test.mkv");
    let video = t.dir.join("v.h264");
    t.ff()
        .args("-f lavfi -i testsrc2=size=256x144:rate=24 -frames:v 48 -pix_fmt yuv420p")
        .args("-c:v libx264 -preset ultrafast")
        .args("-x264-params keyint=24:scenecut=0:colorprim=bt709:transfer=bt709:colormatrix=bt709")
        .arg(&video)
        .output();
    t.mkvmerge()
        .args("-q -o")
        .arg(i.join("p/test.mkv"))
        .args("--default-duration 0:24fps --color-matrix-coefficients 0:6 --color-transfer-characteristics 0:6")
        .arg(&video)
        .output();
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 55\n",
    );
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_log_not_contains("changes inside the video");
}
