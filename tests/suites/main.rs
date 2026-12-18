use avet_tests::T;
use rstest::fixture;

mod audio;
mod config;
mod containers;
mod copy;
mod crop;
mod daemon;
mod encode;
mod geometry;
mod hdr;
mod integrity;
mod job;
mod pixels;
mod resume;
mod scanner;
mod scene;
mod selftest;
mod soundtracks;
mod status;
mod subtitle;
mod target_quality;
mod timing;
mod titles;
mod tools;

#[fixture]
fn t() -> T {
    T::new()
}
