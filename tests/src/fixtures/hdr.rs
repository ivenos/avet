use std::path::Path;

use super::{HDR10, ff, join, remove, run};
use crate::case::{Tools, copy, read, write};

const DOVI_JSON: &str = r#"{
  "length": 48,
  "level5": { "active_area_left_offset": 0, "active_area_right_offset": 0,
              "active_area_top_offset": 40, "active_area_bottom_offset": 40 },
  "level6": { "max_display_mastering_luminance": 1000, "min_display_mastering_luminance": 1,
              "max_content_light_level": 1000, "max_frame_average_light_level": 400 },
  "shots": [ { "start": 0, "duration": 1 }, { "start": 1, "duration": 2 }, { "start": 3, "duration": 3 },
             { "start": 6, "duration": 4 }, { "start": 10, "duration": 6 }, { "start": 16, "duration": 8 },
             { "start": 24, "duration": 11 }, { "start": 35, "duration": 13 } ]
}
"#;

fn hdr10plus_json(frames: u32) -> String {
    let mut json =
        String::from(r#"{"JSONInfo":{"HDR10plusProfile":"B","Version":"1.0"},"SceneInfo":["#);
    for i in 0..frames {
        if i > 0 {
            json.push(',');
        }
        json.push_str(r#"{"BezierCurveData":{"Anchors":[143,298,447,592,731,864,891,917,938],"KneePointX":164,"KneePointY":240},"#);
        json.push_str(&format!(
            r#""LuminanceParameters":{{"AverageRGB":{},"LuminanceDistributions":{{"DistributionIndex":[1,5,10,25,50,75,90,95,99],"#,
            100 + i
        ));
        json.push_str(r#""DistributionValues":[0,6080,92,1,4,107,726,1784,5843]},"MaxScl":[7768,6589,6912]},"#);
        json.push_str(&format!(
            r#""NumberOfWindows":1,"TargetedSystemDisplayMaximumLuminance":400,"SceneFrameIndex":{i},"SceneId":0,"SequenceFrameIndex":{i}}}"#
        ));
    }
    json.push_str(&format!(
        r#"],"SceneInfoSummary":{{"SceneFirstFrameIndex":[0],"SceneFrameNumbers":[{frames}]}},"#
    ));
    json.push_str(r#""ToolInfo":{"Tool":"hdr10plus_tool","Version":"1.7.2"}}"#);
    json
}

pub fn dolby_vision(dir: &Path, tools: &Tools) -> Result<(), String> {
    // fel_orig.bin is a test asset from quietvoid/dovi_tool 2.3.4, MIT.
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fel_orig.bin"),
        &dir.join("fel.bin"),
    );

    write(&dir.join("dovi.json"), DOVI_JSON);
    run(
        "rpu81.bin",
        tools
            .cmd("dovi_tool")
            .args("generate -j dovi.json -p 8.1 -o rpu81.bin"),
    )?;
    run(
        "rpu84.bin",
        tools
            .cmd("dovi_tool")
            .args("generate -j dovi.json -p 8.4 -o rpu84.bin"),
    )?;
    run(
        "rpu5.bin",
        tools
            .cmd("dovi_tool")
            .args("generate -j dovi.json -p 5 -o rpu5.bin"),
    )?;

    // dovi_tool cannot generate profile 7, so a disc RPU from its own test assets stands in.
    write(
        &dir.join("duplicate.json"),
        "{ \"duplicate\": [{ \"source\": 0, \"offset\": 0, \"length\": 47 }] }\n",
    );
    run(
        "rpu7.bin",
        tools
            .cmd("dovi_tool")
            .args("editor -i fel.bin -j duplicate.json -o rpu7.bin"),
    )?;

    write(&dir.join("hdr10plus.json"), hdr10plus_json(48));

    eprintln!("  dv81_hdr10plus.mkv");
    run(
        "dv81.hevc",
        tools
            .cmd("dovi_tool")
            .args("inject-rpu -i dv_base.hevc --rpu-in rpu81.bin -o dv81.hevc"),
    )?;
    run(
        "dv81_hdr10plus.hevc",
        tools
            .cmd("hdr10plus_tool")
            .args("inject -i dv81.hevc -j hdr10plus.json -o dv81_hdr10plus.hevc"),
    )?;
    run(
        "dv81_hdr10plus.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o dv81_hdr10plus.mkv --default-duration 0:24fps dv81_hdr10plus.hevc"),
    )?;

    eprintln!("  hdr10plus_anchors.mkv");
    write(
        &dir.join("hdr10plus_anchors.json"),
        read(&dir.join("hdr10plus.json")).replace("917,938", "917,500"),
    );
    run(
        "hdr10plus_anchors.hevc",
        tools
            .cmd("hdr10plus_tool")
            .args("inject -i dv81.hevc -j hdr10plus_anchors.json -o hdr10plus_anchors.hevc"),
    )?;
    run(
        "hdr10plus_anchors.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o hdr10plus_anchors.mkv --default-duration 0:24fps hdr10plus_anchors.hevc"),
    )?;

    eprintln!("  dv81_shifted.mkv");
    write(
        &dir.join("shift.json"),
        "{ \"remove\": [\"0\"], \"duplicate\": [{ \"source\": 46, \"offset\": 47, \"length\": 1 }] }\n",
    );
    run(
        "rpu81_shifted.bin",
        tools
            .cmd("dovi_tool")
            .args("editor -i rpu81.bin -j shift.json -o rpu81_shifted.bin"),
    )?;
    run(
        "dv81_shifted.hevc",
        tools
            .cmd("dovi_tool")
            .args("inject-rpu -i dv_base.hevc --rpu-in rpu81_shifted.bin -o dv81_shifted.hevc"),
    )?;
    run(
        "dv81_shifted.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o dv81_shifted.mkv --default-duration 0:24fps dv81_shifted.hevc"),
    )?;

    eprintln!("  dv81_late_rpu.mkv");
    join(dir, &["dv_lead.hevc", "dv81.hevc"], "dv81_late.hevc")?;
    run(
        "dv81_late_rpu.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o dv81_late_rpu.mkv --default-duration 0:24fps dv81_late.hevc"),
    )?;

    eprintln!("  dv84.mkv");
    run(
        "dv84.hevc",
        tools
            .cmd("dovi_tool")
            .args("inject-rpu -i dv_hlg.hevc --rpu-in rpu84.bin -o dv84.hevc"),
    )?;
    run(
        "dv84.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o dv84.mkv --default-duration 0:24fps dv84.hevc"),
    )?;

    eprintln!("  dv5.mkv");
    run(
        "dv5.hevc",
        tools
            .cmd("dovi_tool")
            .args("inject-rpu -i dv_base.hevc --rpu-in rpu5.bin -o dv5.hevc"),
    )?;
    run(
        "dv5.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o dv5.mkv --default-duration 0:24fps dv5.hevc"),
    )?;

    eprintln!("  dv7_fel.mkv");
    run(
        "dv_el_rpu.hevc",
        tools
            .cmd("dovi_tool")
            .args("inject-rpu -i dv_el.hevc --rpu-in rpu7.bin -o dv_el_rpu.hevc"),
    )?;
    run(
        "dv7.hevc",
        tools
            .cmd("dovi_tool")
            .args("mux --bl dv_base.hevc --el dv_el_rpu.hevc -o dv7.hevc"),
    )?;
    run(
        "dv7_fel.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o dv7_fel.mkv --default-duration 0:24fps dv7.hevc"),
    )?;

    // x265's --dhdr10-opt writes HDR10+ only where it changes; here it stops after 24 frames.
    eprintln!("  hdr10plus_sparse.mkv");
    write(&dir.join("hdr10plus24.json"), hdr10plus_json(24));
    run(
        "hdr10plus_first.hevc",
        tools
            .cmd("hdr10plus_tool")
            .args("inject -i hdr10plus_part24.hevc -j hdr10plus24.json -o hdr10plus_first.hevc"),
    )?;
    join(
        dir,
        &["hdr10plus_first.hevc", "hdr10plus_part72.hevc"],
        "hdr10plus_sparse.hevc",
    )?;
    run(
        "hdr10plus_sparse.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o hdr10plus_sparse.mkv --default-duration 0:24fps hdr10plus_sparse.hevc"),
    )?;

    remove(
        dir,
        &[
            "dovi.json",
            "hdr10plus.json",
            "hdr10plus_anchors.json",
            "hdr10plus_anchors.hevc",
            "hdr10plus24.json",
            "duplicate.json",
            "shift.json",
            "fel.bin",
            "rpu81.bin",
            "rpu81_shifted.bin",
            "rpu84.bin",
            "rpu5.bin",
            "rpu7.bin",
            "dv_base.hevc",
            "dv_hlg.hevc",
            "dv_el.hevc",
            "dv_el_rpu.hevc",
            "dv81.hevc",
            "dv81_hdr10plus.hevc",
            "dv81_shifted.hevc",
            "dv84.hevc",
            "dv5.hevc",
            "dv7.hevc",
            "dv_lead.hevc",
            "dv81_late.hevc",
            "hdr10plus_part24.hevc",
            "hdr10plus_part72.hevc",
            "hdr10plus_first.hevc",
            "hdr10plus_sparse.hevc",
        ],
    );
    Ok(())
}

pub fn containers(avet: &Tools) -> Result<(), String> {
    eprintln!("  dv81_hdr10plus.m2ts");
    run(
        "dv81_hdr10plus.m2ts",
        ff(avet).args("-i dv81_hdr10plus.mkv -c copy -f mpegts dv81_hdr10plus.m2ts"),
    )?;

    eprintln!("  dv81_hdr10plus.mp4");
    run(
        "dv81_hdr10plus.mp4",
        ff(avet).args(
            "-i dv81_hdr10plus.mkv -c copy -tag:v hvc1 -strict unofficial dv81_hdr10plus.mp4",
        ),
    )?;

    eprintln!("  dv5_norecord.mp4");
    run(
        "dv5_norecord.mp4",
        ff(avet).args("-i dv5.mkv -c copy -tag:v hvc1 dv5_norecord.mp4"),
    )?;

    eprintln!("  dv81_second_stream.mkv");
    run(
        "dv81_second_stream.mkv",
        ff(avet).args(
            "-i hdr10.mkv -i dv81_hdr10plus.mkv -map 0:v:0 -map 1:v:0 -c copy dv81_second_stream.mkv",
        ),
    )?;
    Ok(())
}

// Dolby Vision whose RPUs stop after frame 47, and HDR10 with HDR10+ recorded from mid-GOP.
pub fn late_sources(avet: &Tools) -> Result<(), String> {
    for (start, end) in [("0", "48"), ("48", "72")] {
        let name = format!("rpu_stops_{start}.hevc");
        run(
            &name,
            ff(avet)
                .args("-f lavfi -i testsrc2=size=640x280:rate=24 -vf")
                .arg(format!("trim=start_frame={start}:end_frame={end},setpts=PTS-STARTPTS,pad=640:360:0:40:black,format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc"))
                .args("-c:v libx265 -preset ultrafast -x265-params")
                .arg(format!("log-level=error:bframes=4:keyint=24:scenecut=0:{HDR10}"))
                .arg(&name),
        )?;
    }
    run(
        "gop_base.hevc",
        ff(avet)
            .args("-f lavfi -i testsrc2=size=320x180:rate=50 -frames:v 200 -pix_fmt yuv420p10le")
            .args("-c:v libx265 -preset ultrafast -x265-params")
            .arg(format!("log-level=error:keyint=100:min-keyint=100:scenecut=0:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:{HDR10}"))
            .arg("gop_base.hevc"),
    )?;
    Ok(())
}

pub fn late(dir: &Path, tools: &Tools) -> Result<(), String> {
    eprintln!("  dv81_rpu_stops.mkv");
    write(&dir.join("rpu_stops.json"), "{ \"length\": 48 }\n");
    run(
        "rpu_stops.bin",
        tools
            .cmd("dovi_tool")
            .args("generate -j rpu_stops.json -p 8.1 -o rpu_stops.bin"),
    )?;
    run(
        "rpu_stops_rpu.hevc",
        tools
            .cmd("dovi_tool")
            .args("inject-rpu -i rpu_stops_0.hevc --rpu-in rpu_stops.bin -o rpu_stops_rpu.hevc"),
    )?;
    join(
        dir,
        &["rpu_stops_rpu.hevc", "rpu_stops_48.hevc"],
        "rpu_stops.hevc",
    )?;
    run(
        "dv81_rpu_stops.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o dv81_rpu_stops.mkv --default-duration 0:24fps rpu_stops.hevc"),
    )?;

    eprintln!("  hdr10plus_gop.mkv");
    write(&dir.join("gop.json"), hdr10plus_json(200));
    run(
        "gop_plus.hevc",
        tools
            .cmd("hdr10plus_tool")
            .args("inject -i gop_base.hevc -j gop.json -o gop_plus.hevc"),
    )?;
    run(
        "hdr10plus_gop.mkv",
        tools
            .cmd("mkvmerge")
            .args("-q -o hdr10plus_gop.mkv --default-duration 0:50fps gop_plus.hevc"),
    )?;

    remove(
        dir,
        &[
            "rpu_stops.json",
            "rpu_stops.bin",
            "rpu_stops_0.hevc",
            "rpu_stops_48.hevc",
            "rpu_stops_rpu.hevc",
            "rpu_stops.hevc",
            "gop.json",
            "gop_base.hevc",
            "gop_plus.hevc",
        ],
    );
    Ok(())
}
