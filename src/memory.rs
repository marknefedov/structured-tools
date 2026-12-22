//! How much memory is left, counting container limits.

pub struct Memory {
    pub free: u64,
    pub total: u64,
}

impl Memory {
    /// Little enough that a compiler could be killed for lack of it.
    pub fn short(&self) -> bool {
        self.free < (self.total / 4).min(2 << 30)
    }
}

#[cfg(target_os = "linux")]
pub fn read() -> Option<Memory> {
    use std::fs::read_to_string;
    use std::path::Path;

    let field = |text: &str, name: &str| -> Option<u64> {
        let line = text.lines().find(|l| l.starts_with(name))?;
        line[name.len()..].split_whitespace().next()?.parse().ok()
    };
    let info = read_to_string("/proc/meminfo").ok()?;
    let mut out = Memory {
        free: field(&info, "MemAvailable:")? << 10,
        total: field(&info, "MemTotal:")? << 10,
    };
    // Version 2 has one line, "0::/path". Version 1 names the controller.
    let groups = read_to_string("/proc/self/cgroup").unwrap_or_default();
    for line in groups.lines() {
        let mut parts = line.splitn(3, ':').skip(1);
        let (Some(kind), Some(path)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (base, limit, usage, cache) = match kind {
            "" => ("", "memory.max", "memory.current", "inactive_file "),
            "memory" => (
                "/memory",
                "memory.limit_in_bytes",
                "memory.usage_in_bytes",
                "total_inactive_file ",
            ),
            _ => continue,
        };
        let base = format!("/sys/fs/cgroup{base}");
        for dir in Path::new(path.trim_start_matches('/')).ancestors() {
            let read = |name: &str| read_to_string(Path::new(&base).join(dir).join(name)).ok();
            let number = |name: &str| read(name)?.trim().parse::<u64>().ok();
            let Some(limit) = number(limit).filter(|&n| n < out.total) else {
                continue;
            };
            let cached = read("memory.stat").and_then(|t| field(&t, cache));
            let used = number(usage)
                .unwrap_or(0)
                .saturating_sub(cached.unwrap_or(0));
            out.total = limit;
            out.free = out.free.min(limit.saturating_sub(used));
        }
    }
    Some(out)
}

#[cfg(not(target_os = "linux"))]
pub fn read() -> Option<Memory> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_and_large_machines() {
        let memory = |free: u64, total: u64| Memory {
            free: free << 20,
            total: total << 20,
        };
        assert!(memory(1400, 6144).short());
        assert!(!memory(1700, 6144).short());
        assert!(!memory(3000, 65536).short());
        assert!(memory(1900, 65536).short());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn reads_this_machine() {
        let memory = read().unwrap();
        assert!(memory.total > 1 << 28 && memory.free <= memory.total);
    }
}
