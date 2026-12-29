//! Linux cgroup I/O counters for a measured workload.

/// Total bytes read and written across devices in Linux `io.stat`.
/// Linux omits both byte counters on an idle device. Policy fields can still follow the device number.
#[must_use]
pub fn read(text: &str) -> Option<[u64; 2]> {
    if text.len() > super::admission::MAX_BYTES {
        return None;
    }
    text.lines().try_fold([0u64; 2], |mut totals, line| {
        let mut fields = line.split_ascii_whitespace();
        let (major, minor) = fields.next()?.split_once(':')?;
        super::decimal(major)?;
        super::decimal(minor)?;
        let mut seen = [false; 2];
        for field in fields {
            let (key, value) = field.split_once('=')?;
            let index = match key {
                "rbytes" => 0,
                "wbytes" => 1,
                _ if key.is_empty() || value.is_empty() => return None,
                _ => continue,
            };
            if seen[index] {
                return None;
            }
            seen[index] = true;
            totals[index] = totals[index].checked_add(super::decimal(value)?)?;
        }
        (seen[0] == seen[1]).then_some(totals)
    })
}
