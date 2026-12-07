//! The `.gitmodules` reader. It reads git configuration as `git config --file` does, with no process.
//!
//! The syntax: a section `[name]` or `[name "subsection"]`, whose name folds to lower case, with `\` before a
//! character of a subsection that it keeps. The old form `[name.subsection]` folds whole. A key of letters, digits,
//! and `-`, which folds too, and `= value`, or no value. Values trim outer whitespace, remove quotes, and otherwise
//! retain characters. Interprets `\n`, `\t`, `\b`, `\\`, and `\"` escapes. A trailing `\` continues the value on the
//! next line. `#` and `;` outside quotes start a comment. A byte order mark may start the text, and a carriage return
//! before a newline is no part of a line. git 2.56.0 is the oracle (`tests/fixtures/gitmodules/make.py`).

/// One `submodule` section: its name, and the last value of each key that subrosa reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    /// The name of the section.
    pub name: String,
    /// `path`: the path of its gitlink.
    pub path: Option<String>,
    /// `url`: where its repository is.
    pub url: Option<String>,
    /// `update`, which `none` turns off.
    pub update: Option<String>,
}

/// Each `submodule` section of `text`, in the order of its first header. A key with no value counts as absent.
///
/// # Errors
///
/// The rule that the text breaks.
pub fn read(text: &[u8]) -> Result<Vec<Module>, &'static str> {
    let text = String::from_utf8_lossy(text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text)).replace("\r\n", "\n");
    let mut chars = text.chars().peekable();
    let mut modules: Vec<Module> = Vec::new();
    let mut section: Option<(String, Option<String>)> = None;
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '#' | ';' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '[' => section = Some(header(&mut chars)?),
            c if c.is_ascii_alphabetic() => {
                let mut key = c.to_ascii_lowercase().to_string();
                while let Some(&c) = chars.peek().filter(|c| c.is_ascii_alphanumeric() || **c == '-') {
                    key.push(c.to_ascii_lowercase());
                    chars.next();
                }
                while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
                let value = match chars.next() {
                    None | Some('\n') => None,
                    Some('=') => Some(value(&mut chars)?),
                    Some(_) => return Err("a key is not followed by `=`"),
                };
                let Some((name, Some(subsection))) = &section else {
                    continue;
                };
                if name != "submodule" {
                    continue;
                }
                let at = match modules.iter().position(|module| module.name == *subsection) {
                    Some(at) => at,
                    None => {
                        modules.push(Module {
                            name: subsection.clone(),
                            ..Module::default()
                        });
                        modules.len() - 1
                    }
                };
                let module = &mut modules[at];
                match key.as_str() {
                    "path" => module.path = value,
                    "url" => module.url = value,
                    "update" => module.update = value,
                    _ => {}
                }
            }
            _ => return Err("a line starts with a character that starts no key"),
        }
    }
    Ok(modules)
}

/// The name and the subsection of a section header, after its `[`.
fn header(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<(String, Option<String>), &'static str> {
    let mut name = String::new();
    loop {
        match chars.next() {
            Some(']') => break,
            Some(' ' | '\t') => {
                while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
                if chars.next() != Some('"') {
                    return Err("a section header has no quoted subsection after its space");
                }
                let mut subsection = String::new();
                loop {
                    match chars.next() {
                        None | Some('\n') => return Err("a subsection has no end"),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            None | Some('\n') => return Err("a subsection has no end"),
                            Some(c) => subsection.push(c),
                        },
                        Some(c) => subsection.push(c),
                    }
                }
                if chars.next() != Some(']') {
                    return Err("a section header has no `]` after its subsection");
                }
                return Ok((name, Some(subsection)));
            }
            Some(c) if c.is_ascii_alphanumeric() || c == '-' || c == '.' => name.push(c.to_ascii_lowercase()),
            _ => return Err("a section header holds a character that a name cannot hold"),
        }
    }
    Ok(match name.split_once('.') {
        Some((name, subsection)) => (name.to_owned(), Some(subsection.to_owned())),
        None => (name, None),
    })
}

/// A value after its `=`, to the end of its line.
fn value(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<String, &'static str> {
    let (mut value, mut quoted, mut comment, mut spaces) = (String::new(), false, false, String::new());
    loop {
        let Some(c) = chars.next().filter(|&c| c != '\n') else {
            return match quoted {
                true => Err("a value has no closing quote"),
                false => Ok(value),
            };
        };
        if comment {
            continue;
        }
        if c.is_whitespace() && !quoted {
            if !value.is_empty() {
                spaces.push(c);
            }
            continue;
        }
        if !quoted && (c == '#' || c == ';') {
            comment = true;
            continue;
        }
        value.push_str(&std::mem::take(&mut spaces));
        match c {
            '\\' => match chars.next() {
                Some('\n') => {}
                Some('t') => value.push('\t'),
                Some('b') => value.push('\u{8}'),
                Some('n') => value.push('\n'),
                Some(c @ ('\\' | '"')) => value.push(c),
                _ => return Err("a value holds an escape that git does not read"),
            },
            '"' => quoted = !quoted,
            c => value.push(c),
        }
    }
}
