use std::path::PathBuf;

const HEADERS: &str = "
#include <libavcodec/avcodec.h>
#include <libavcodec/bsf.h>
#include <libavformat/avformat.h>
#include <libavutil/display.h>
#include <libavutil/film_grain_params.h>
#include <libavutil/hdr_dynamic_metadata.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <libavutil/sha.h>
#include <libswscale/swscale.h>
";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let mut includes = Vec::new();
    // AVCodecParameters has its side data since FFmpeg 6.1, libavcodec 60.31.
    for (library, version) in [
        ("libavformat", "60.16"),
        ("libavcodec", "60.31"),
        ("libswscale", "7.5"),
        ("libavutil", "58.29"),
    ] {
        let found = pkg_config::Config::new()
            .atleast_version(version)
            .probe(library)
            .unwrap_or_else(|e| panic!("{e}"));
        includes.extend(found.include_paths);
    }

    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    bindgen::Builder::default()
        .header_contents("ffmpeg.h", HEADERS)
        .clang_args(includes.iter().map(|p| format!("-I{}", p.display())))
        .allowlist_function("(av|avcodec|avformat|avio|sws|swscale|avutil)_.*")
        .allowlist_type("AV.*|Sws.*")
        .allowlist_var("(AV|AVFMT|AVSEEK|FF_THREAD|PARSER_FLAG|SWS)_.*")
        // A field can hold a value newer than the headers, which a Rust enum must not.
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .generate_comments(false)
        .generate()
        .expect("generate the FFmpeg bindings")
        .write_to_file(out.join("ffmpeg.rs"))
        .expect("write the FFmpeg bindings");
}
