use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::case::{Cmd, Output, Tools, docker, image, mkdirs, owner, read, write};

mod basic;
mod bitstream;
mod content;
mod hdr;
mod real_world;

const TOOLS_DOCKERFILE: &str = include_str!("../tools.Dockerfile");

const PATTERN: &str = "geq=lum=128+60*sin(X/9+N*1.7)+50*cos(Y/7-N*1.1):cb=128+60*sin(X/40+Y/90+N*0.05):cr=128+60*cos(Y/30-X/70-N*0.04)";
const FLASH: &str = r"drawbox=w=iw:h=ih:color=white:t=fill:enable=eq(mod(n\,48)\,12)";
const BEEP: &str = r"0.5*sin(2*PI*1000*t)*lt(mod(t-0.5\,2)\,0.05)*gte(t\,0.5)";
const HDR10: &str = "hdr10=1:max-cll=1000,400:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)";
const H264: &str = "-c:v libx264 -qp 2 -x264-params keyint=12:min-keyint=12:bframes=3:b-pyramid=normal:open-gop=1:scenecut=0";

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// The folder of the fixtures. The first call generates them, unless those of this image and this generator are there.
pub fn dir() -> PathBuf {
    DIR.get_or_init(|| {
        let dir = std::env::var_os("AVET_TEST_FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target/fixtures"));
        if let Err(error) = ensure(&dir) {
            panic!("fixtures: {error}");
        }
        dir
    })
    .clone()
}

fn tools_image() -> String {
    std::env::var("TOOLS_IMAGE")
        .ok()
        .filter(|image| !image.is_empty())
        .unwrap_or_else(|| "avet:fixture-tools".to_string())
}

fn key() -> Result<String, String> {
    let inspect = docker()
        .args("image inspect -f {{.Id}}")
        .arg(image())
        .output();
    if !inspect.ok {
        return Err(format!(
            "image {} not found, build it with `docker build -t {} .`",
            image(),
            image()
        ));
    }
    // FNV-1a, which gives the same value with every toolchain.
    let hash = [
        inspect.text().as_bytes(),
        TOOLS_DOCKERFILE.as_bytes(),
        include_bytes!("case.rs"),
        include_bytes!("fixtures.rs"),
        include_bytes!("fixtures/basic.rs"),
        include_bytes!("fixtures/bitstream.rs"),
        include_bytes!("fixtures/content.rs"),
        include_bytes!("fixtures/hdr.rs"),
        include_bytes!("fixtures/real_world.rs"),
        include_bytes!("../assets/fel_orig.bin"),
    ]
    .iter()
    .flat_map(|part| part.iter().copied().chain([0]))
    .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    Ok(format!("{hash:016x}"))
}

fn set_writable(dir: &Path, writable: bool) {
    let _ = std::fs::set_permissions(
        dir,
        std::fs::Permissions::from_mode(if writable { 0o755 } else { 0o555 }),
    );
}

fn ensure(dir: &Path) -> Result<(), String> {
    let key = key()?;
    let marker = dir.join(".key");
    mkdirs(dir.parent().ok_or("the fixtures folder has no parent")?);
    let lock = std::fs::File::create(dir.with_extension("lock"))
        .map_err(|error| format!("lock: {error}"))?;
    lock.lock().map_err(|error| format!("lock: {error}"))?;
    if read(&marker) == key {
        return Ok(());
    }
    let run = std::env::var("NEXTEST_RUN_ID").unwrap_or_default();
    let failed = dir.with_extension("failed");
    if !run.is_empty() && read(&failed).lines().next() == Some(run.as_str()) {
        return Err(format!(
            "generating them failed earlier in this run: {}",
            read(&failed).lines().skip(1).collect::<Vec<_>>().join(" ")
        ));
    }
    eprintln!("generating the fixtures in {}", dir.display());
    set_writable(dir, true);
    let _ = std::fs::remove_dir_all(dir);
    mkdirs(dir);
    if let Err(error) = generate(dir) {
        write(&failed, format!("{run}\n{error}\n"));
        return Err(error);
    }
    write(&marker, key);
    set_writable(dir, false);
    Ok(())
}

/// Writes every fixture into DIR, with ffmpeg and mkvmerge from the avet image and the Dolby Vision and HDR10+ tools from the tools image.
fn generate(dir: &Path) -> Result<(), String> {
    let build = docker()
        .args("build -q -t")
        .arg(tools_image())
        .arg("-")
        .stdin(TOOLS_DOCKERFILE)
        .output();
    if !build.ok {
        return Err(format!(
            "building {} failed: {}",
            tools_image(),
            build.stderr.trim()
        ));
    }
    let user = owner(dir);
    let avet = Tools::start(&image(), Some(&user), &[(dir, false)], dir);
    let tools = Tools::start(&tools_image(), Some(&user), &[(dir, false)], dir);
    basic::generate(dir, &avet)?;
    hdr::dolby_vision(dir, &tools)?;
    hdr::containers(&avet)?;
    content::generate(dir, &avet)?;
    real_world::generate(dir, &avet)?;
    hdr::late_sources(&avet)?;
    hdr::late(dir, &tools)?;
    // docker exec runs its commands with umask 0, so the files they write are writable for everyone.
    for entry in std::fs::read_dir(dir)
        .map_err(|error| error.to_string())?
        .flatten()
    {
        let _ = std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(0o644));
    }
    Ok(())
}

fn run(fixture: &str, cmd: Cmd) -> Result<Output, String> {
    let output = cmd.output();
    if output.ok {
        Ok(output)
    } else {
        Err(format!("{fixture}: {}", output.stderr.trim()))
    }
}

fn ff(avet: &Tools) -> Cmd {
    avet.cmd("ffmpeg")
        .args("-nostdin -y -hide_banner -loglevel error")
}

fn pattern(size: &str, rate: &str, pix_fmt: &str) -> String {
    format!("nullsrc=size={size}:rate={rate},{PATTERN},{FLASH},format={pix_fmt}")
}

fn tones(frequencies: &[u32]) -> String {
    frequencies
        .iter()
        .map(|frequency| format!("0.4*sin(2*PI*{frequency}*t)"))
        .collect::<Vec<_>>()
        .join("|")
}

fn load(dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    std::fs::read(dir.join(name)).map_err(|error| format!("{name}: {error}"))
}

fn join(dir: &Path, parts: &[&str], name: &str) -> Result<(), String> {
    let mut joined = Vec::new();
    for part in parts {
        joined.extend(load(dir, part)?);
    }
    write(&dir.join(name), joined);
    Ok(())
}

fn remove(dir: &Path, names: &[&str]) {
    for name in names {
        let _ = std::fs::remove_file(dir.join(name));
    }
}
