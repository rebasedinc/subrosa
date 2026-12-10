//! Help text, generated from the surface table.

use std::fmt::Write as _;

use super::{
    args::command_path,
    surface::{Command, Opt, Surface},
    term::{Paint, Style, text_width, wrap},
};
use crate::project::{ManifestKey, ROOT_ONLY, TABLES, TOP};

/// What `sr` is, shown after its name in top-level help (both formats).
pub(super) const TAGLINE: &str = "build and manage Rust projects";

/// The starting commands for this host, shown by bare `sr`.
pub(super) fn start(style: Style, width: usize) -> String {
    let mut out = String::new();
    style.push(&mut out, Paint::Bold, &format!("{} {}", crate::NAME, crate::VERSION));
    out.push('\n');
    let mut group = |title: &str, rows: &[(&str, &str)]| section(&mut out, title, rows, 0, style, width);
    if super::RUN_ONLY {
        group(
            "Test bundles",
            &[
                ("sr test --run-bundle <file>", "Run the tests in a bundle"),
                ("sr ci verify <plan> <record>", "Check shard results against a plan"),
            ],
        );
    } else {
        group(
            "Start a project",
            &[
                ("sr init", "Create a package in this directory"),
                (
                    "sr import --check",
                    "Import and build a private copy of a Cargo project",
                ),
            ],
        );
        group(
            "In a project",
            &[
                ("sr check", "Check types and lints"),
                ("sr run", "Build and run a binary"),
                ("sr test", "Run the tests"),
            ],
        );
    }
    out.push('\n');
    style.push(
        &mut out,
        Paint::Dim,
        &wrap("Run `sr --help` to list commands.", width, ""),
    );
    out.push('\n');
    out
}

/// The full help for `sr --help` or for the innermost of `commands`.
pub(super) fn render(surface: &Surface, commands: &[&Command], version: &str, style: Style, width: usize) -> String {
    let mut out = String::new();
    let path = command_path(commands);
    let command = commands.last();

    match command {
        None => {
            style.push(&mut out, Paint::Bold, &format!("{} {version}", crate::NAME));
            writeln!(out, " — {TAGLINE}").unwrap_or_default();
        }
        Some(command) => {
            style.push(&mut out, Paint::Bold, &path);
            writeln!(out, " — {}", command.summary).unwrap_or_default();
            if !command.detail.is_empty() {
                writeln!(out, "\n{}", wrap(command.detail, width, "")).unwrap_or_default();
            }
        }
    }

    out.push('\n');
    style.push(&mut out, Paint::Bold, "Usage:");
    write!(out, " {path}").unwrap_or_default();
    let subcommands = command.map_or(surface.commands, |command| command.subcommands);
    if !subcommands.is_empty() {
        // `sr ci` and `sr query` also run with no subcommand.
        out.push_str(if matches!(&*path, "sr ci" | "sr query") {
            " [command]"
        } else {
            " <command>"
        });
    }
    out.push_str(" [options]");
    for arg in command.map_or(&[][..], |command| command.args) {
        match (arg.rest, arg.required) {
            (true, _) => write!(out, " [-- <{}>...]", arg.name),
            (false, true) => write!(out, " <{}>", arg.name),
            (false, false) => write!(out, " [{}]", arg.name),
        }
        .unwrap_or_default();
        if arg.many {
            out.push_str("...");
        }
    }
    out.push('\n');

    if !subcommands.is_empty() {
        let mut visible: Vec<&Command> = subcommands.iter().filter(|command| !command.hidden).collect();
        // Every command group shares one column, so summaries line up.
        let name_width = visible.iter().map(|c| text_width(c.name)).max().unwrap_or(0);
        let rows = |commands: &[&Command]| -> Vec<_> { commands.iter().map(|c| (c.name, c.summary)).collect() };
        match command {
            None => {
                // The sort is stable, so each group keeps the order of the table.
                visible.sort_by_key(|command| command.group);
                for group in visible.chunk_by(|a, b| a.group == b.group) {
                    section(
                        &mut out,
                        group[0].group.heading(),
                        &rows(group),
                        name_width,
                        style,
                        width,
                    );
                }
            }
            Some(_) => section(&mut out, "Commands", &rows(&visible), name_width, style, width),
        }
    }

    if let Some(command) = command
        && !command.args.is_empty()
    {
        let rows = command
            .args
            .iter()
            .map(|arg| {
                let summary = if arg.values.is_empty() {
                    arg.summary.to_owned()
                } else {
                    format!("{}: {}", arg.summary, arg.values.join(", "))
                };
                (format!("<{}>", arg.name), summary)
            })
            .collect::<Vec<_>>();
        section(&mut out, "Arguments", &rows, 0, style, width);
    }

    let rows = (command.map_or(&[][..], |command| command.options).iter())
        .chain((surface.global_options.iter()).filter(|opt| {
            commands
                .first()
                .is_none_or(|root| super::surface::applies(root.name, opt))
        }))
        .map(|opt| (option_label(opt), opt.summary))
        .collect::<Vec<_>>();
    section(&mut out, "Options", &rows, 0, style, width);

    out.push('\n');
    let footer = match command {
        None => "Run `sr help <command>` for details. Everything is experimental in 0.x.".to_owned(),
        Some(_) if !subcommands.is_empty() => format!("Run `{path} <command> --help` for details."),
        Some(_) => "Everything is experimental in 0.x.".to_owned(),
    };
    style.push(&mut out, Paint::Dim, &wrap(&footer, width, ""));
    out.push('\n');
    out
}

/// The command reference page, as Markdown: the help of `sr`, then of each command that help lists, in the
/// order of help. Each help is plain text at a width of 80, as `sr <command> --help` prints it.
pub(super) fn commands(surface: &Surface) -> String {
    let mut out =
        "# Command reference\n\nsubrosa writes this page from its surface table (`sr debug reference commands`).\n"
            .to_owned();
    for (path, _, help) in command_helps(surface) {
        writeln!(out, "\n## `{path}`\n\n```text\n{help}```").unwrap_or_default();
    }
    out
}

/// The path, the summary, and the help of `sr`, then of each visible command below it, in the order of help.
fn command_helps(surface: &Surface) -> Vec<(String, String, String)> {
    let mut out = vec![(
        command_path(&[]),
        TAGLINE.to_owned(),
        render(surface, &[], crate::VERSION, Style { color: false }, 80),
    )];
    collect_helps(surface, &mut Vec::new(), surface.commands, &mut out);
    out
}

/// Appends the help of each visible command of `commands`, each followed by the commands below it.
fn collect_helps<'s>(
    surface: &Surface,
    path: &mut Vec<&'s Command>,
    commands: &'s [Command],
    out: &mut Vec<(String, String, String)>,
) {
    for command in commands.iter().filter(|command| !command.hidden) {
        path.push(command);
        let help = render(surface, path, crate::VERSION, Style { color: false }, 80);
        out.push((command_path(path), command.summary.to_owned(), help));
        collect_helps(surface, path, command.subcommands, out);
        path.pop();
    }
}

/// The diagnostic page, as Markdown: the title and the explanation of each code, as `sr explain` gives them.
pub(super) fn codes(surface: &Surface) -> String {
    let mut out =
        "# Diagnostic codes\n\nsubrosa writes this page from its surface table (`sr debug reference codes`). \
                   `sr explain <code>` gives one entry.\n"
            .to_owned();
    for code in surface.codes {
        writeln!(out, "\n## {}\n\n{}", code.title(), code.explanation).unwrap_or_default();
    }
    out
}

/// The page of the manifest keys, as Markdown: the keys of each table of `subrosa.toml`, then each legacy form
/// with its code, its removal, and the way of subrosa.
pub(super) fn manifest_keys(surface: &Surface) -> String {
    let mut out = "# Manifest keys\n\nsubrosa writes this page from the key tables of `subrosa.toml` \
                   (`sr debug reference manifest-keys`).\n"
        .to_owned();
    keys(&mut out, "The top level", TOP, ROOT_ONLY);
    for &(heading, table) in TABLES {
        keys(&mut out, heading, table, &[]);
    }
    out.push_str(
        "\n## Legacy forms\n\nsubrosa takes a legacy form of Cargo for 12 months. Each use warns with its code, and \
         `sr fix` or the way below replaces it.\n\n| Form | Code | Removal | The way of subrosa |\n| --- | --- | --- | --- |\n",
    );
    for legacy in surface.legacy {
        let mut way = legacy.way.to_owned();
        if let Some(first) = way.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        writeln!(
            out,
            "| {} | {} | The first release 12 months after {} | {way}. |",
            legacy.form, legacy.code, legacy.since
        )
        .unwrap_or_default();
    }
    out
}

/// Appends the section `heading`: each key of `keys` with what it sets and its values. Each key of `root_only` names
/// that only the root manifest takes it.
fn keys(out: &mut String, heading: &str, keys: &[ManifestKey], root_only: &[&str]) {
    writeln!(out, "\n## {heading}\n\n| Key | What it sets |\n| --- | --- |").unwrap_or_default();
    for key in keys {
        let mut text = key.summary.to_owned();
        if !key.values.is_empty() {
            let values: Vec<String> = key.values.iter().map(|value| format!("`{value}`")).collect();
            write!(text, " Values: {}.", values.join(", ")).unwrap_or_default();
        }
        if root_only.contains(&key.name) {
            text.push_str(" Only the root manifest takes it.");
        }
        writeln!(out, "| `{}` | {text} |", key.name).unwrap_or_default();
    }
}

/// The page of the machine configuration, as Markdown: the order of the sources of a value, then each key with
/// its environment variable and what it sets.
pub(super) fn configuration(surface: &Surface) -> String {
    let mut out = "# Configuration\n\nsubrosa writes this page from its surface table \
                   (`sr debug reference configuration`).\n\n\
                   Each key configures the machine, not the project. A value comes from the first of these sources that \
                   sets it:\n\n\
                   1. `--set <key>=<value>`, for one command\n\
                   2. the environment variable of the key\n\
                   3. the machine configuration file\n\
                   4. the default\n\n\
                   The machine configuration file is `subrosa/config.toml` in the configuration directory of the user: \
                   `~/Library/Application Support` on macOS, `%APPDATA%` on Windows, and `$XDG_CONFIG_HOME` or \
                   `~/.config` on each other host. `sr query config` shows the value of each key, and its JSON output also gives \
                   the source of each value.\n\n\
                   | Key | Variable | What it sets |\n| --- | --- | --- |\n"
        .to_owned();
    for key in surface.keys {
        let var = key.env.map_or_else(String::new, |var| format!("`{var}`"));
        writeln!(out, "| `{}` | {var} | {}. |", key.name, key.summary).unwrap_or_default();
    }
    out
}

/// The page of the environment variables, as Markdown: each variable of the surface table, then the variable
/// of each configuration key.
pub(super) fn environment(surface: &Surface) -> String {
    let mut out = "# Environment variables\n\nsubrosa writes this page from its surface table \
                   (`sr debug reference environment`). It gives each variable that `sr` reads, and each variable that \
                   it sets for an extension, for build-time code, or for a test.\n\n| Variable | What it does |\n| --- | --- |\n"
        .to_owned();
    for var in surface.env {
        writeln!(out, "| `{}` | {}. |", var.name, var.summary).unwrap_or_default();
    }
    for key in surface.keys {
        if let Some(var) = key.env {
            writeln!(
                out,
                "| `{var}` | Sets the configuration key [`{}`](configuration.md). |",
                key.name
            )
            .unwrap_or_default();
        }
    }
    out
}

/// The files of the website for the reference page `name`, each with its path below the site directory. A page of
/// many entries, the commands and the codes, becomes a folder with one file for each entry, and an index.
pub(super) fn site(surface: &Surface, name: &str) -> Vec<(String, String)> {
    let folder = |title: &str, rows: Vec<(String, String, String, String, String)>, intro: &str| {
        let mut index = format!("{intro}\n\n| {title} | What it is |\n| --- | --- |\n");
        let mut files = vec![(format!("{name}/meta.json"), format!("{{\"title\": \"{title}\"}}\n"))];
        for (slug, label, title, summary, body) in rows {
            writeln!(index, "| [{label}](/docs/reference/{name}/{slug}) | {summary} |").unwrap_or_default();
            files.push((format!("{name}/{slug}.mdx"), site_page(&title, &summary, &body)));
        }
        files.push((format!("{name}/index.mdx"), site_page(title, intro, &index)));
        files
    };
    match name {
        "commands" => folder(
            "Commands",
            command_helps(surface)
                .into_iter()
                .map(|(path, summary, help)| {
                    (
                        path.replace(' ', "-"),
                        format!("`{path}`"),
                        path,
                        summary,
                        format!("```text\n{help}```\n"),
                    )
                })
                .collect(),
            "Each command and option of `sr`.",
        ),
        "codes" => folder(
            "Diagnostic codes",
            surface
                .codes
                .iter()
                .map(|code| {
                    let slug = code.code.to_ascii_lowercase();
                    (
                        slug,
                        code.code.to_owned(),
                        code.title(),
                        code.summary.to_owned(),
                        format!("{}\n", code.explanation),
                    )
                })
                .collect(),
            "Each code, its cause, and its fix. `sr explain <code>` gives one entry.",
        ),
        _ => {
            let (page, description) = match name {
                "manifest-keys" => (
                    manifest_keys(surface),
                    "Each key of subrosa.toml, and each legacy form with its removal.",
                ),
                "configuration" => (
                    configuration(surface),
                    "Each key of the machine configuration, and its environment variable.",
                ),
                _ => (
                    environment(surface),
                    "Each variable that sr reads, and each variable that it sets.",
                ),
            };
            let (title, body) = page.split_once('\n').unwrap_or((&page, ""));
            let body = body.replace("](configuration.md)", "](/docs/reference/configuration)");
            vec![(
                format!("{name}.mdx"),
                site_page(title.trim_start_matches("# "), description, &body),
            )]
        }
    }
}

/// A page of the website: the frontmatter, then the body. A quoted value keeps a colon in a title.
fn site_page(title: &str, description: &str, body: &str) -> String {
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    format!(
        "---\ntitle: {}\ndescription: {}\n---\n{}",
        quote(title),
        quote(description),
        body
    )
}

/// `-h, --help` or `    --format <format>`: short names line up.
fn option_label(opt: &Opt) -> String {
    let short = opt
        .short
        .map_or_else(|| "    ".to_owned(), |short| format!("-{short}, "));
    let value = opt.value.map_or_else(String::new, |value| format!(" <{value}>"));
    format!("{short}--{}{value}", opt.long)
}

/// A heading and two aligned columns. Names are at least `min_name_width` wide,
/// and summaries wrap under themselves.
fn section(
    out: &mut String,
    heading: &str,
    rows: &[(impl AsRef<str>, impl AsRef<str>)],
    min_name_width: usize,
    style: Style,
    width: usize,
) {
    if rows.is_empty() {
        return;
    }
    out.push('\n');
    style.push(out, Paint::Bold, heading);
    out.push('\n');
    let name_width = rows
        .iter()
        .map(|(name, _)| text_width(name.as_ref()))
        .max()
        .unwrap_or(0)
        .max(min_name_width);
    let indent = format!("\n{}", " ".repeat(2 + name_width + 2));
    // Each line of a summary starts after the names, so the summary wraps in the columns that are left.
    let room = width.saturating_sub(indent.len() - 1).max(20);
    for (name, summary) in rows {
        let name = name.as_ref();
        out.push_str("  ");
        out.push_str(name);
        out.push_str(&" ".repeat(name_width - text_width(name) + 2));
        out.push_str(&wrap(summary.as_ref(), room, "").replace('\n', &indent));
        out.push('\n');
    }
}
