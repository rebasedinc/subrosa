//! Dep-info files of rustc (`--emit=dep-info`): the inputs that one compile read.
//!
//! A file has Make rules. The first rule names an output and, after `: `, each path that the compile read. Only
//! spaces in paths are escaped, with a backslash. Windows separators remain unchanged. rustc adds comments for `env!`
//! and `option_env!` variables. Set variables use `# env-dep:NAME=VALUE`. Unset variables use `# env-dep:NAME`. A
//! name or value escapes `\` as `\\`, a line feed as `\n`, and a carriage return as `\r`. Other lines carry nothing
//! that a key needs.

/// What one compile read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DepInfo {
    /// Each path of the first rule, in its order.
    pub paths: Vec<String>,
    /// Each variable, with its value when it was set, in the order of the file.
    pub env: Vec<(String, Option<String>)>,
}

/// Reads a dep-info file. `None` when a path ends in an escape with no path after it, or a variable has an unknown
/// escape.
#[must_use]
pub fn parse(text: &str) -> Option<DepInfo> {
    let mut info = DepInfo::default();
    let mut rule = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# env-dep:") {
            let (name, value) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(unescape(value)?)),
                None => (rest, None),
            };
            info.env.push((unescape(name)?, value));
        } else if !rule && let Some((_, paths)) = line.split_once(": ") {
            rule = true;
            let mut words = paths.split(' ').filter(|word| !word.is_empty());
            while let Some(word) = words.next() {
                let mut path = word.to_owned();
                while path.ends_with('\\') {
                    path.pop();
                    path.push(' ');
                    path.push_str(words.next()?);
                }
                info.paths.push(path);
            }
        }
    }
    Some(info)
}

/// A name or value of `# env-dep`, without its escapes.
fn unescape(text: &str) -> Option<String> {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        plain.push(match c {
            '\\' => match chars.next()? {
                '\\' => '\\',
                'n' => '\n',
                'r' => '\r',
                _ => return None,
            },
            c => c,
        });
    }
    Some(plain)
}

#[cfg(test)]
mod tests;
