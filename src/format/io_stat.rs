//! Linux cgroup I/O counters for a measured workload.

/// Total bytes read and written across devices in Linux `io.stat`.
#[must_use]
pub fn read(text: &str) -> Option<[u64; 2]> {
    text.lines().try_fold([0u64; 2], |[read, written], line| {
        let field = |name: &str| {
            line.split_ascii_whitespace()
                .find_map(|word| word.strip_prefix(name))?
                .parse::<u64>()
                .ok()
        };
        Some([
            read.checked_add(field("rbytes=")?)?,
            written.checked_add(field("wbytes=")?)?,
        ])
    })
}
