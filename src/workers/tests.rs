use super::*;
use crate::ffms2::{PixelFormat, PixelSubsampling};

fn info(w: u32, h: u32) -> VideoInfo {
    VideoInfo {
        width: w,
        height: h,
        fps_num: 24,
        fps_den: 1,
        sar_num: 1,
        sar_den: 1,
        num_frames: 100,
        pixel_format: PixelFormat {
            pix_fmt: 0,
            bit_depth: 10,
            subsampling: PixelSubsampling::Yuv420,
        },
        orientation: Default::default(),
    }
}

#[test]
fn workers_split_by_cores_and_by_ram_whichever_allows_fewer() {
    const HD: f64 = 1920.0 * 1080.0 / 1e6;
    const UHD: f64 = 3840.0 * 2160.0 / 1e6;

    assert_eq!(split(24, 64.0, HD, 6).workers, 4);
    assert_eq!(split(24, 64.0, UHD, 6).workers, 4);
    assert_eq!(split(24, 20.0, UHD, 6).workers, 1);
    assert_eq!(split(24, 20.0, HD, 6).workers, 4);
    assert_eq!(split(2, 64.0, HD, 6).workers, 1);
    assert_eq!(split(24, 0.5, HD, 6).workers, 1);
}

#[test]
fn workers_at_least_one() {
    let i = info(1920, 1080);
    assert!(calculate(&i, "test", 6) >= 1);
}

#[test]
fn cgroup_lookup_walks_from_the_root_down_to_the_process_own_group() {
    // Docker's default namespace maps the process to "/".
    let dirs: Vec<_> = cgroup_dirs(Path::new("/sys/fs/cgroup"), Some("/")).collect();
    assert_eq!(dirs, vec![PathBuf::from("/sys/fs/cgroup")]);

    // A systemd unit or a k8s pod carries the limit on an ancestor.
    let dirs: Vec<_> = cgroup_dirs(
        Path::new("/sys/fs/cgroup"),
        Some("/system.slice/avet.service"),
    )
    .collect();
    assert_eq!(
        dirs,
        vec![
            PathBuf::from("/sys/fs/cgroup"),
            PathBuf::from("/sys/fs/cgroup/system.slice"),
            PathBuf::from("/sys/fs/cgroup/system.slice/avet.service"),
        ]
    );

    let dirs: Vec<_> = cgroup_dirs(Path::new("/sys/fs/cgroup"), None).collect();
    assert_eq!(dirs, vec![PathBuf::from("/sys/fs/cgroup")]);
}

#[test]
fn the_tightest_cgroup_limit_less_its_reclaimable_page_cache_is_the_available_ram() {
    const GIB: u64 = 1 << 30;
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let write = |rel: &str, text: String| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let own = |v2: &str, v1: &str| parse_cgroup_paths(&format!("0::{v2}\n4:memory:{v1}\n"));

    assert_eq!(cgroup_available_gib(root, &own("/", "/")), None);

    write("memory.max", "max\n".into());
    assert_eq!(cgroup_available_gib(root, &own("/", "/")), None);
    write(
        "memory/memory.limit_in_bytes",
        "9223372036854771712\n".into(),
    );
    assert!(cgroup_available_gib(root, &own("/", "/")).is_none_or(|gib| gib > 1e9));

    write("a/memory.max", format!("{}\n", 8 * GIB));
    write("a/memory.current", format!("{}\n", 3 * GIB));
    write(
        "a/memory.stat",
        format!("anon {GIB}\ninactive_file {}\n", 2 * GIB),
    );
    assert_eq!(cgroup_available_gib(root, &own("/a", "/")), Some(7.0));

    write("a/b/memory.max", format!("{}\n", 5 * GIB));
    write("a/b/memory.current", format!("{}\n", 2 * GIB));
    assert_eq!(cgroup_available_gib(root, &own("/a/b", "/")), Some(3.0));

    write(
        "memory/docker/memory.limit_in_bytes",
        format!("{}\n", 4 * GIB),
    );
    write(
        "memory/docker/memory.usage_in_bytes",
        format!("{}\n", 3 * GIB),
    );
    write(
        "memory/docker/memory.stat",
        format!("total_inactive_file {GIB}\n"),
    );
    assert_eq!(
        cgroup_available_gib(root, &own("/a/b", "/docker")),
        Some(2.0)
    );
}

#[test]
fn own_cgroup_paths_reads_both_hierarchies() {
    let map = parse_cgroup_paths("0::/system.slice/avet.service\n4:memory:/docker/abc123\n");
    assert_eq!(
        map.get("").map(String::as_str),
        Some("/system.slice/avet.service")
    );
    assert_eq!(
        map.get("memory").map(String::as_str),
        Some("/docker/abc123")
    );
}
