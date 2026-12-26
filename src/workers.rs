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
mod tests;
