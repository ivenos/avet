use std::path::{Path, PathBuf};

pub fn calculate(
    source: (u32, u32),
    output: (u32, u32),
    stem: &str,
    threads_per_worker: usize,
) -> usize {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let ram_gb = available_ram_gib();
    let megapixels = |(w, h): (u32, u32)| f64::from(w) * f64::from(h) / 1_000_000.0;

    let Split {
        workers,
        by_cpu,
        by_ram,
        ram_per_worker,
    } = split(
        cpu_cores,
        ram_gb,
        megapixels(source),
        megapixels(output),
        threads_per_worker,
    );

    tracing::info!(
        "[{stem}] workers: {workers} \
         ({cpu_cores} cores at lp {threads_per_worker} allow {by_cpu}, \
         {ram_gb:.0} GiB at {ram_per_worker:.1} GiB each allow {by_ram}{})",
        if by_cpu.min(by_ram) == 0 {
            ", and one always runs"
        } else {
            ""
        }
    );

    workers
}

struct Split {
    workers: usize,
    by_cpu: usize,
    by_ram: usize,
    ram_per_worker: f64,
}

fn split(
    cpu_cores: usize,
    ram_gb: f64,
    source_megapixels: f64,
    output_megapixels: f64,
    threads_per_worker: usize,
) -> Split {
    // Peak of one worker with SVT-AV1-Essential at preset 0 and target_quality, plus a margin.
    const BASE_RAM: f64 = 1.0;
    const DECODE_RAM: f64 = 0.3;
    const ENCODE_RAM: f64 = 1.7;

    let by_cpu = cpu_cores / threads_per_worker;
    let ram_per_worker = BASE_RAM + source_megapixels * DECODE_RAM + output_megapixels * ENCODE_RAM;
    let by_ram = (ram_gb / ram_per_worker).floor() as usize;
    Split {
        workers: by_cpu.min(by_ram).max(1),
        by_cpu,
        by_ram,
        ram_per_worker,
    }
}

pub fn available_ram_gib() -> f64 {
    let host = meminfo_available_gib().unwrap_or(1.0);
    match cgroup_available_gib(Path::new("/sys/fs/cgroup"), &own_cgroup_paths()) {
        Some(limit) => host.min(limit),
        None => host,
    }
}

fn meminfo_available_gib() -> Option<f64> {
    std::fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find(|l| l.starts_with("MemAvailable:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u64>().ok())
        .map(|kb| kb as f64 / 1_048_576.0)
}

/// /proc/meminfo reports host RAM inside a container, and the limit can sit on any
/// ancestor rather than the mount root, so every level is read and the tightest wins.
fn cgroup_available_gib(
    root: &Path,
    own: &std::collections::HashMap<String, String>,
) -> Option<f64> {
    let v2 = cgroup_dirs(root, own.get("").map(String::as_str))
        .filter_map(|dir| headroom(&dir.join("memory.max"), &dir.join("memory.current")));
    let v1_root = root.join("memory");
    let v1 = cgroup_dirs(&v1_root, own.get("memory").map(String::as_str)).filter_map(|dir| {
        headroom(
            &dir.join("memory.limit_in_bytes"),
            &dir.join("memory.usage_in_bytes"),
        )
    });

    v2.chain(v1).reduce(f64::min)
}

/// Keyed by controller; v2's unified hierarchy is the empty string (`0::/path`).
fn own_cgroup_paths() -> std::collections::HashMap<String, String> {
    parse_cgroup_paths(&std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default())
}

fn parse_cgroup_paths(text: &str) -> std::collections::HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ':');
            let _id = parts.next()?;
            let controllers = parts.next()?;
            let path = parts.next()?;
            Some((controllers.to_string(), path.to_string()))
        })
        .collect()
}

/// The cgroup directory for `rel` under `root`, then each ancestor up to `root` itself.
fn cgroup_dirs(root: &Path, rel: Option<&str>) -> impl Iterator<Item = PathBuf> {
    let root = root.to_path_buf();
    let mut dirs = vec![root.clone()];

    // The path is absolute inside its hierarchy, so joining it verbatim discards `root`.
    let mut current = root;
    for part in rel.unwrap_or("").split('/').filter(|p| !p.is_empty()) {
        current = current.join(part);
        dirs.push(current.clone());
    }
    dirs.into_iter()
}

fn headroom(limit_path: &Path, usage_path: &Path) -> Option<f64> {
    // Unlimited is "max" on v2 (fails to parse) and a near-u64::MAX sentinel on v1.
    let limit: u64 = std::fs::read_to_string(limit_path)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if limit >= u64::MAX / 2 {
        return None;
    }
    let usage: u64 = std::fs::read_to_string(usage_path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);

    // The page cache is charged here and reclaimed only under pressure.
    let reclaimable = reclaimable_bytes(limit_path);
    let used = usage.saturating_sub(reclaimable);
    Some(limit.saturating_sub(used) as f64 / 1_073_741_824.0)
}

/// File-backed pages in the same cgroup, which the kernel can drop on demand.
fn reclaimable_bytes(limit_path: &Path) -> u64 {
    let Some(stat) = limit_path.parent().map(|d| d.join("memory.stat")) else {
        return 0;
    };
    let Ok(text) = std::fs::read_to_string(stat) else {
        return 0;
    };
    // v1 has the same names with `total_` in front for the cgroup and those below it.
    let sum = |names: [&str; 2]| -> Option<u64> {
        let values: Vec<u64> = text
            .lines()
            .filter_map(|l| {
                let (key, value) = l.split_once(' ')?;
                names.contains(&key).then(|| value.trim().parse().ok())?
            })
            .collect();
        (!values.is_empty()).then(|| values.iter().sum())
    };
    sum(["total_active_file", "total_inactive_file"])
        .or_else(|| sum(["active_file", "inactive_file"]))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: f64 = 1920.0 * 1080.0 / 1e6;
    const UHD: f64 = 3840.0 * 2160.0 / 1e6;

    #[test]
    fn workers_split_by_cores_and_by_ram_whichever_allows_fewer() {
        assert_eq!(split(24, 64.0, HD, HD, 6).workers, 4);
        assert_eq!(split(24, 96.0, UHD, UHD, 6).workers, 4);
        assert_eq!(split(24, 20.0, UHD, UHD, 6).workers, 1);
        assert_eq!(split(24, 20.0, HD, HD, 6).workers, 3);
        assert_eq!(split(2, 64.0, HD, HD, 6).workers, 1);
        assert_eq!(split(24, 0.5, HD, HD, 6).workers, 1);
    }

    #[test]
    fn a_source_scaled_down_gets_the_ram_budget_of_its_output() {
        const SCOPE_HD: f64 = 1920.0 * 804.0 / 1e6;

        assert_eq!(split(24, 19.0, UHD, SCOPE_HD, 6).workers, 3);
        assert_eq!(split(24, 19.0, UHD, UHD, 6).workers, 1);
    }

    #[test]
    fn the_ram_per_worker_covers_the_peaks_measured_at_preset_0() {
        // GiB of one worker's processes at once, SVT-AV1-Essential preset 0 with target_quality on 24 threads.
        let measured = [
            ((3840, 2160), (1920, 804), 5.08),
            ((3840, 2160), (3840, 1606), 11.87),
            ((1920, 804), (1916, 802), 3.48),
        ];
        let mp = |(w, h): (u32, u32)| f64::from(w) * f64::from(h) / 1e6;
        for (source, output, peak) in measured {
            let estimate = split(24, 64.0, mp(source), mp(output), 6).ram_per_worker;
            assert!(
                estimate > peak,
                "{source:?} -> {output:?}: {estimate:.2} GiB"
            );
        }
    }

    #[test]
    fn workers_at_least_one() {
        assert!(calculate((1920, 1080), (1920, 1080), "test", 6) >= 1);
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
            format!("anon {GIB}\nactive_file {GIB}\ninactive_file {GIB}\n"),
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
}
