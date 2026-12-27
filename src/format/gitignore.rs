//! The patterns of a `.gitignore` file (<https://git-scm.com/docs/gitignore>), which `include` and `exclude` of a
//! package and the key `ignore` of rustfmt take. A pattern matches the bytes of a path as Git does with
//! `core.ignoreCase=false`.

/// One pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    steps: Vec<Step>,
    /// Whether it takes a path. `!` at its start gives a path back.
    takes: bool,
    /// Whether a `/` ends it, so it matches only a directory.
    dir: bool,
    /// Whether it matches the path from the directory of its list. Without a `/` before its end, it matches a name at
    /// each depth.
    rooted: bool,
}

/// One step of a pattern through a path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Byte(u8),
    /// `?` or a class: one byte of a name.
    One(Set),
    /// `*`: each number of bytes of one name.
    Star,
    /// The name `**`, or one of more stars, with the `/` behind it: each number of names. As the last name, it takes the
    /// rest of the path.
    Names,
}

/// A set of bytes, with one bit for each.
type Set = [u64; 4];

const fn holds(set: &Set, byte: u8) -> bool {
    set[(byte >> 6) as usize] >> (byte & 63) & 1 == 1
}

fn set(holds: impl Fn(u8) -> bool) -> Set {
    let mut set = Set::default();
    for byte in (0..=u8::MAX).filter(|&byte| holds(byte)) {
        set[usize::from(byte >> 6)] |= 1 << (byte & 63);
    }
    set
}

impl Pattern {
    /// Reads one line of a `.gitignore`. `None` for a line that matches no path: a blank line, a comment, and a line with
    /// an empty name, `.` or `..`, which no path holds. The line `/` names the directory of the list ([`takes`]).
    ///
    /// # Errors
    ///
    /// Why the line is malformed. Git reads such a line as one that matches no path. A brace with no `\` is malformed too:
    /// Cargo and most shells read `{a,b}` as two patterns, and Git reads it as the text of a name.
    pub fn parse(line: &str) -> Result<Option<Self>, &'static str> {
        let line = if line.starts_with('#') { "" } else { trimmed(line) };
        let (text, takes) = line.strip_prefix('!').map_or((line, true), |text| (text, false));
        let (text, dir) = text.strip_suffix('/').map_or((text, false), |text| (text, true));
        let rooted = text.contains('/');
        let text = text.strip_prefix('/').unwrap_or(text);
        let whole = text.is_empty() && dir;
        if !whole && text.split('/').any(|name| matches!(name, "" | "." | "..")) {
            return Ok(None);
        }
        let mut steps = Vec::with_capacity(text.len());
        let mut rest = text.as_bytes();
        while let [first, after @ ..] = rest {
            let (step, after) = match (first, after) {
                (b'*', _) => {
                    let stars = rest.iter().take_while(|&&byte| byte == b'*').count();
                    let whole = stars > 1 && matches!(steps.last(), None | Some(Step::Names | Step::Byte(b'/')));
                    match &rest[stars..] {
                        [] if whole => (Step::Names, &[][..]),
                        [b'/', after @ ..] if whole => (Step::Names, after),
                        after => (Step::Star, after),
                    }
                }
                (b'?', _) => (Step::One(set(|byte| byte != b'/')), after),
                (b'[', _) => class(after)
                    .map(|(set, after)| (Step::One(set), after))
                    .ok_or("a `[` has no `]`, or names no class of characters")?,
                (b'\\', [byte, after @ ..]) => (Step::Byte(*byte), after),
                (b'\\', []) => return Err("a `\\` ends it"),
                (b'{' | b'}', _) => {
                    return Err("Git has no `{a,b}`: write one pattern for each name, or a `\\` before the character");
                }
                (byte, _) => (Step::Byte(*byte), after),
            };
            steps.push(step);
            rest = after;
        }
        Ok(Some(Self {
            steps,
            takes,
            dir,
            rooted,
        }))
    }

    /// Whether it takes a path, and no `!` at its start gives a path back.
    pub(crate) const fn takes(&self) -> bool {
        self.takes
    }

    /// Whether it matches `path`, a directory when `dir`.
    fn matches(&self, path: &str, dir: bool) -> bool {
        let path = match self.rooted {
            true => path,
            false => path.rsplit('/').next().unwrap_or(path),
        };
        (dir || !self.dir) && matches(&self.steps, path.as_bytes())
    }
}

/// What the list `patterns` says about `path`, a directory when `dir`, from the directory of the list with `/`: `true`
/// when it takes the path, and `false` when a `!` gives it back. The last pattern that matches the path decides, or else
/// the last one that matches the nearest directory above it, as Cargo and rustfmt read a list. The directory of the list
/// is the last of them, so `/` and `*/` take each path. In a `.gitignore`, Git asks no pattern about that directory, and
/// gives no file back below a directory that it ignores. `None` when no pattern matches the path or a directory above it.
#[must_use]
pub fn takes(patterns: &[Pattern], path: &str, dir: bool) -> Option<bool> {
    let (mut place, mut dir) = (path, dir);
    loop {
        if let Some(pattern) = patterns.iter().rev().find(|pattern| pattern.matches(place, dir)) {
            return Some(pattern.takes);
        }
        if place.is_empty() {
            return None;
        }
        (place, dir) = (place.rsplit_once('/').map_or("", |(above, _)| above), true);
    }
}

/// The lines that give back each path that `line` takes, in a list after it: `!<line>`, and one for the paths below a
/// directory that it takes. Without the second one, an earlier pattern for a file there decides ([`takes`]).
#[must_use]
pub fn given_back(line: &str) -> Vec<String> {
    let line = trimmed(line);
    let name = line.strip_suffix('/').unwrap_or(line);
    let place = if name.is_empty() || name.contains('/') {
        ""
    } else {
        "**/"
    };
    let below = (!name.ends_with("/**")).then(|| format!("!{place}{name}/**"));
    [format!("!{line}")].into_iter().chain(below).collect()
}

/// Each pattern of `line` with its text, as Cargo and rustfmt read a line: `{a,b}` is one pattern for each name.
///
/// # Errors
///
/// Why the line is malformed, or has no form in a `.gitignore`.
pub fn expanded(line: &str) -> Result<Vec<(String, Pattern)>, &'static str> {
    let texts = alternatives(line)
        .ok_or("a `{` has no `}`, or a `/` before it, or the line stands for more than 1,024 patterns")?;
    let mut patterns = Vec::with_capacity(texts.len());
    for text in texts {
        if let Some(pattern) = Pattern::parse(&text)? {
            patterns.push((text, pattern));
        }
    }
    Ok(patterns)
}

/// Each pattern that `text` stands for when `{a,b}` is one pattern for each name. The crate `ignore`, which Cargo and
/// rustfmt use, takes no empty name from `{,a}`. `None` for a `{` with no `}`, for a `/` between them, which gives each
/// name another place, and for more than 1,024 patterns.
fn alternatives(text: &str) -> Option<Vec<String>> {
    let (mut done, mut pending) = (Vec::new(), vec![text.to_owned()]);
    while let Some(text) = pending.pop() {
        let Some((before, mut names, after)) = braces(&text)? else {
            done.push(text);
            continue;
        };
        names.retain(|name| !name.is_empty());
        if names.is_empty() {
            names.push("");
        }
        // The last one goes first, so each pattern keeps its place in the list.
        pending.extend(names.iter().rev().map(|name| format!("{before}{name}{after}")));
        if done.len() + pending.len() > 1024 {
            return None;
        }
    }
    Some(done)
}

/// A text with braces: the text before its first `{` with no `\`, each name up to the `}` of it, and the text behind.
type Braces<'t> = (&'t str, Vec<&'t str>, &'t str);

/// The first braces of `text`. `None` for a `{` with no `}`, or with a `/` before it.
#[expect(
    clippy::option_option,
    reason = "a text with no `{` and one with no `}` are two answers"
)]
fn braces(text: &str) -> Option<Option<Braces<'_>>> {
    let (mut open, mut start, mut depth, mut class) = (0, 0, 0_usize, false);
    let mut names = Vec::new();
    let mut bytes = text.bytes().enumerate();
    while let Some((at, byte)) = bytes.next() {
        match byte {
            b'\\' => drop(bytes.next()),
            b']' => class = false,
            _ if class => {}
            b'[' => class = true,
            b'{' => {
                depth += 1;
                if depth == 1 {
                    (open, start) = (at, at + 1);
                }
            }
            b',' | b'}' if depth == 1 => {
                names.push(text.get(start..at)?);
                start = at + 1;
                if byte == b'}' {
                    return Some(Some((text.get(..open)?, names, text.get(start..)?)));
                }
            }
            b'}' => depth = depth.saturating_sub(1),
            b'/' if depth > 0 => return None,
            _ => {}
        }
    }
    (depth == 0).then_some(None)
}

/// `line` with no space at its end, other than one behind a `\`.
fn trimmed(line: &str) -> &str {
    let text = line.trim_end_matches(' ');
    let slashes = text.len() - text.trim_end_matches('\\').len();
    let kept = usize::from(slashes % 2 == 1 && text.len() < line.len());
    line.split_at(text.len() + kept).0
}

/// The bytes of a name that the class behind a `[` takes, and the text behind its `]`. `None` when it has no end, and
/// for a name of characters such as `[:digit:]` that POSIX does not have.
fn class(text: &[u8]) -> Option<(Set, &[u8])> {
    let (negated, mut rest) = match text {
        [b'!' | b'^', rest @ ..] => (true, rest),
        _ => (false, text),
    };
    let (mut taken, mut first) = (Set::default(), true);
    let mut add = |other: Set| {
        for (bits, other) in taken.iter_mut().zip(other) {
            *bits |= other;
        }
    };
    loop {
        rest = match rest {
            [b']', rest @ ..] if !first => {
                return Some((set(|byte| byte != b'/' && holds(&taken, byte) != negated), rest));
            }
            [b'[', b':', named @ ..]
                if let Some(end) = named.iter().position(|&byte| byte == b']')
                    && let Some(name) = named[..end].strip_suffix(b":") =>
            {
                add(characters(name)?);
                &named[end + 1..]
            }
            _ => {
                let (low, mut after) = member(rest)?;
                let mut high = low;
                if let [b'-', end @ ..] = after
                    && !matches!(end, [] | [b']', ..])
                {
                    (high, after) = member(end)?;
                }
                // Git takes the first character of a range also when the range ends before it.
                add(set(|byte| byte == low || (low..=high).contains(&byte)));
                after
            }
        };
        first = false;
    }
}

/// The first byte of `text`, or the one behind its `\`, and the text behind it.
fn member(text: &[u8]) -> Option<(u8, &[u8])> {
    match text {
        [b'\\', byte, rest @ ..] | [byte, rest @ ..] => Some((*byte, rest)),
        [] => None,
    }
}

/// The bytes of the class `[:<name>:]` of POSIX, as Git reads them.
fn characters(name: &[u8]) -> Option<Set> {
    Some(match name {
        b"alnum" => set(|byte| byte.is_ascii_alphanumeric()),
        b"alpha" => set(|byte| byte.is_ascii_alphabetic()),
        b"blank" => set(|byte| matches!(byte, b' ' | b'\t')),
        b"cntrl" => set(|byte| byte.is_ascii_control()),
        b"digit" => set(|byte| byte.is_ascii_digit()),
        b"graph" => set(|byte| byte.is_ascii_graphic()),
        b"lower" => set(|byte| byte.is_ascii_lowercase()),
        b"print" => set(|byte| matches!(byte, b' '..=b'~')),
        b"punct" => set(|byte| byte.is_ascii_punctuation()),
        b"space" => set(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r')),
        b"upper" => set(|byte| byte.is_ascii_uppercase()),
        b"xdigit" => set(|byte| byte.is_ascii_hexdigit()),
        _ => return None,
    })
}

/// The steps behind a `*` or a `**`, and the part of the path that it did not take yet.
type Resume<'m> = Option<(&'m [Step], &'m [u8])>;

/// Whether `steps` match the whole of `path`. A mismatch goes back to the last `*` of the name, then to the last `**`:
/// an earlier one can take nothing that the last one cannot take.
fn matches(steps: &[Step], path: &[u8]) -> bool {
    let (mut left, mut rest) = (steps, path);
    // The last `*` and the last `**`.
    let (mut star, mut names): (Resume<'_>, Resume<'_>) = (None, None);
    loop {
        match (left, rest) {
            ([], []) | ([Step::Names], _) => return true,
            ([Step::Names, after @ ..], _) => {
                (left, star, names) = (after, None, Some((after, rest)));
                continue;
            }
            ([Step::Star, after @ ..], _) => {
                (left, star) = (after, Some((after, rest)));
                continue;
            }
            ([Step::Byte(step), after @ ..], [byte, next @ ..]) if step == byte => {
                (left, rest) = (after, next);
                continue;
            }
            ([Step::One(set), after @ ..], [byte, next @ ..]) if holds(set, *byte) => {
                (left, rest) = (after, next);
                continue;
            }
            _ => {}
        }
        if let Some((after, [byte, next @ ..])) = star
            && *byte != b'/'
        {
            (left, rest, star) = (after, next, Some((after, next)));
        } else if let Some((after, held)) = names
            && let Some(end) = held.iter().position(|&byte| byte == b'/')
        {
            let next = &held[end + 1..];
            (left, rest, star, names) = (after, next, None, Some((after, next)));
        } else {
            return false;
        }
    }
}

#[cfg(test)]
mod tests;
