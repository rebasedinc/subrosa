//! The same ordered plan drives native execution, restart, coverage and reproduction.
use super::{Writer, bench, root};
use crate::run;
use std::{collections::BTreeSet, process::Command};

const HOSTS: [&str; 4] = ["linux-x64", "linux-arm64", "windows-x64", "macos-arm64"];
const GROUPS: &[(&str, &[&str])] = &[
    ("cold", &["build", "check", "test", "doc", "release"]),
    ("edits", &["leaf", "deep", "edit-check", "edit-test"]),
    ("trees", &["build", "tree-2", "tree-edit", "tree-8"]),
    ("resolve", &["lock", "locked", "update"]),
    ("warm", &["warm-build", "warm-check", "warm-test", "warm-doc"]),
];

// Local workflows share their starting state with the full plan. They never expand "all".
const SESSION: &[&str] = &[
    "build",
    "leaf",
    "deep",
    "edit-again",
    "undo",
    "redo",
    "switch-away",
    "switch-back",
];
const LOCAL: &[(&str, &[&str])] = &[
    ("session", SESSION),
    ("developer", &["saved"]),
    ("requests", &["tree-1", "tree-8-same", "tree-8"]),
    (
        "agents",
        &[
            "tree-2",
            "tree-edit",
            "tree-edit-again",
            "tree-next",
            "tree-5",
            "tree-8",
        ],
    ),
    ("feedback", &["fail-check", "fix-check", "clippy", "edit-clippy"]),
    ("workspace", &["workspace-test", "warm-workspace-test"]),
    ("deps", &["add-dep", "remove-dep"]),
    ("native", &["native-build", "native-edit"]),
    ("team", &["team-release"]),
];
const TOOLS: &[&str] = &["sccache", "kache", "mbx", "mitts"];

fn prerequisites(phase: &str) -> &'static [&'static str] {
    match phase {
        "tree-2" | "tree-5" | "warm-build" => &["build"],
        "tree-edit" => &["build", "tree-2"],
        "tree-edit-again" => &["build", "tree-2", "tree-edit"],
        "tree-next" => &["build", "tree-2", "tree-edit", "tree-edit-again"],
        "warm-check" | "edit-check" => &["check"],
        "warm-test" | "edit-test" => &["test"],
        "warm-doc" => &["doc"],
        "fail-check" => &["check", "edit-check"],
        "fix-check" => &["check", "edit-check", "fail-check"],
        "native-edit" => &["native-build"],
        "edit-clippy" => &["clippy"],
        "warm-workspace-test" => &["workspace-test"],
        "add-dep" => &["locked"],
        "remove-dep" => &["locked", "add-dep"],
        _ => SESSION.iter().position(|&p| p == phase).map_or(&[], |i| &SESSION[..i]),
    }
}

fn select<'a>(input: &str, kind: &str, choices: &[&'a str]) -> Result<BTreeSet<&'a str>, String> {
    let mut selected = BTreeSet::new();
    for name in input.split(',') {
        if name == "all" {
            selected.extend(choices);
        } else if let Some(choice) = choices.iter().find(|&&choice| choice == name) {
            selected.insert(*choice);
        } else if kind == "comparison"
            && let Some((_, group)) = GROUPS.iter().chain(LOCAL).find(|(key, _)| *key == name)
        {
            selected.extend(*group);
        } else if kind == "comparison"
            && let Some(phase) = LOCAL.iter().flat_map(|(_, phases)| *phases).find(|p| **p == name)
        {
            selected.insert(*phase);
        } else {
            return Err(format!("unknown or empty {kind} '{name}' in '{input}'"));
        }
    }
    Ok(selected)
}

fn plan(projects: &str, phases: &str, hosts: &str, against: Option<&str>) -> Result<String, String> {
    let corpus: Vec<_> = bench::CORPUS
        .iter()
        .filter_map(|p| p.scope.as_ref().map(|s| (p, s)))
        .collect();
    let projects = select(
        projects,
        "project",
        &corpus.iter().map(|(p, _)| p.name).collect::<Vec<_>>(),
    )?;
    let hosts = select(hosts, "host", &HOSTS)?;
    let mut seen = BTreeSet::new();
    let mut order: Vec<_> = GROUPS
        .iter()
        .flat_map(|(g, phases)| phases.iter().map(|p| (*g, *p)))
        .filter(|(_, p)| seen.insert(*p))
        .collect();
    let phases = select(phases, "comparison", &seen.iter().copied().collect::<Vec<_>>())?;
    let tools = against
        .map(|s| select(s, "tool", TOOLS))
        .transpose()?
        .unwrap_or_default();
    let extra = !phases.is_subset(&seen) || !tools.is_empty();
    if extra && hosts.len() != 1 {
        return Err("select one local host for additional comparisons".into());
    }
    if !tools.is_empty()
        && phases
            .iter()
            .any(|p| matches!(*p, "lock" | "update" | "locked" | "add-dep" | "remove-dep"))
    {
        return Err("compiler caches do not resolve dependencies".into());
    }
    if (phases.contains("native-build") || phases.contains("native-edit")) && projects != BTreeSet::from(["ripgrep"]) {
        return Err("the pinned native build uses ripgrep with PCRE2".into());
    }
    let flags = if tools.is_empty() {
        String::new()
    } else {
        format!(" --against {}", tools.iter().copied().collect::<Vec<_>>().join(","))
    };
    if extra {
        order.extend(
            LOCAL
                .iter()
                .flat_map(|(g, phases)| phases.iter().map(|p| (*g, *p)))
                .filter(|(_, p)| seen.insert(*p)),
        );
    }
    // Keep a cold root and its descendants together. Warm reuse must precede the first write.
    let roots: Vec<_> = order
        .iter()
        .filter_map(|&(_, p)| prerequisites(p).is_empty().then_some(p))
        .collect();
    order.sort_by_key(|&(group, phase)| {
        let root = prerequisites(phase).first().copied().unwrap_or(phase);
        (
            roots.iter().position(|&p| p == root),
            phase != root,
            group != "warm",
            phase.starts_with("tree-"),
        )
    });
    let steps: BTreeSet<_> = phases
        .iter()
        .copied()
        .chain(phases.iter().flat_map(|p| prerequisites(p).iter().copied()))
        .collect();
    let pin = run::pinned_toolchain()?.channel;
    let mut w = Writer::new();
    w.object_start();
    w.key("pairs");
    w.u64((projects.len() * hosts.len() * phases.len() * (1 + tools.len())) as u64);
    w.key("hosts");
    w.array_start();
    for host in HOSTS.into_iter().filter(|host| hosts.contains(host)) {
        w.object_start();
        w.key("host");
        w.string(host);
        if extra {
            w.key("local");
            w.bool(true);
            w.key("against");
            w.array_start();
            for name in &tools {
                w.string(name);
            }
            w.array_end();
        }
        w.key("jobs");
        w.u64(8);
        w.key("minimum_ram_gib");
        w.u64(16);
        w.key("projects");
        w.array_start();
        let mut estimate = 0;
        let mut disk = 0;
        for (index, &(p, s)) in corpus
            .iter()
            .enumerate()
            .filter(|(_, (p, _))| projects.contains(p.name))
        {
            w.object_start();
            for (key, value) in [
                ("project", p.name),
                ("revision", s.revision.unwrap_or(p.rev)),
                ("url", p.url),
                ("lock", s.lock),
                ("compiler", if s.compiler.is_empty() { &pin } else { s.compiler }),
                ("product", s.product),
                ("packages", s.packages),
                ("features", s.features),
                ("leaf", s.leaf),
                ("deep", s.deep),
                ("dependency", s.dependency),
                ("unicode_ident", s.update),
            ] {
                w.key(key);
                w.string(value);
            }
            w.key("test");
            w.array_start();
            for case in s.test {
                w.string(case);
            }
            w.array_end();
            let space = if phases.is_subset(&BTreeSet::from(["lock", "locked", "update", "add-dep", "remove-dep"])) {
                6
            } else {
                let copies = if steps.contains("tree-5") {
                    9
                } else if steps.contains("tree-next") {
                    4
                } else if steps.contains("tree-2") {
                    3
                } else {
                    1
                };
                let peak = if phases.contains("tree-8") || phases.contains("tree-8-same") {
                    9
                } else {
                    0
                };
                s.gib * peak.max(copies * (tools.len() as u64 + 2) + 1)
            };
            disk = disk.max(space);
            w.key("disk_gib");
            w.u64(space);
            w.key("steps");
            w.array_start();
            for (turn, &(group, phase)) in order.iter().enumerate().filter(|(_, (_, p))| steps.contains(p)) {
                let minutes = match phase {
                    "tree-5" | "tree-8" | "tree-8-same" => s.minutes * 12,
                    "release" | "team-release" => s.minutes * 4,
                    "locked" | "lock" | "update" | "add-dep" | "remove-dep" => 2,
                    "workspace-test" | "saved" => s.minutes * 4,
                    _ if phase.starts_with("warm-") => 1,
                    _ => s.minutes,
                };
                estimate += minutes + (minutes * tools.len() as u64).div_ceil(2);
                let mut arms = vec!["cargo", "sr"];
                arms.extend(&tools);
                let rotate = (index + turn) % arms.len();
                arms.rotate_left(rotate);
                w.object_start();
                for (key, value) in [("group", group), ("comparison", phase), ("first", arms[0])] {
                    w.key(key);
                    w.string(value);
                }
                if !tools.is_empty() {
                    w.key("order");
                    w.array_start();
                    for name in &arms {
                        w.string(name);
                    }
                    w.array_end();
                }
                w.key("score");
                w.bool(phases.contains(phase));
                w.key("prerequisites");
                w.array_start();
                for dep in prerequisites(phase) {
                    w.string(dep);
                }
                w.array_end();
                w.key("estimate_minutes");
                w.u64(minutes);
                w.key("deadline_seconds");
                w.u64((minutes * 180).max(300));
                w.key("reproduce");
                let local = if extra { " --local" } else { "" };
                w.string(&format!("cargo xtask lab run {} {phase} {host}{local}{flags}", p.name));
                w.object_end();
            }
            w.array_end();
            w.object_end();
        }
        w.array_end();
        w.key("disk_gib");
        w.u64(disk);
        w.key("estimate_minutes");
        w.u64(estimate);
        w.key("deadline_minutes");
        w.u64(30 + estimate * 3);
        w.object_end();
    }
    w.array_end();
    w.object_end();
    Ok(w.finish())
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let [projects, phases, hosts, flags @ ..] = args else {
        return Err(
            "usage: cargo xtask lab run PROJECTS COMPARISONS HOSTS [--plan] [--local] [--against TOOLS]".into(),
        );
    };
    let mut local = false;
    let mut preview = false;
    let mut against = None;
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--against" if against.is_none() => {
                against = Some(flags.next().ok_or("missing tools after --against")?.as_str());
            }
            "--plan" if !preview => preview = true,
            "--local" if !local => local = true,
            _ => return Err(format!("unknown or repeated lab option {flag}")),
        }
    }
    let document = plan(projects, phases, hosts, against)?;
    if preview {
        println!("{document}");
        return Ok(());
    }
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = python("benches/benchmark-host.py");
    let id = subrosa::digest::B3::of(document.as_bytes());
    command.env("SUBROSA_BENCH_PLAN", id.hex().digits(16));
    command.arg(executable).args([projects, phases, hosts]);
    if let Some(tools) = against {
        command.args(["--against", tools]);
    }
    if local {
        command.arg("--local");
    }
    // The caller must not return on interruption until the driver releases its children and host lock.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().to_string())
    }
    #[cfg(not(unix))]
    run::step("native comparisons", &mut command)
}

fn python(script: &str) -> Command {
    let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
    command.current_dir(root()).arg(script);
    command
}

#[cfg(test)]
mod tests {
    use super::plan;
    use crate::oracle::Json;

    /// The second checkout must keep the split debug links without sharing writable files with the original store.
    #[test]
    fn a_private_snapshot_preserves_debug_links() -> Result<(), String> {
        crate::run::step(
            "restore a private benchmark store",
            super::python("-B").arg("benches/test_benchmark_snapshot.py"),
        )
    }

    /// A restart keeps the accepted build. A test run can have the same name as its compile and double the count.
    #[test]
    fn resume_keeps_the_accepted_build() -> Result<(), String> {
        let text = plan("ripgrep", "build,leaf", "macos-arm64", Some("kache"))?;
        crate::run::step(
            "resume a comparison",
            super::python("-B").args(["benches/test_benchmark.py", &text]),
        )
    }

    /// The export can combine the target clauses of one dependency. A lost target still changes the locked graph.
    #[test]
    fn export_keeps_the_target_union() -> Result<(), String> {
        crate::run::step(
            "compare the targets of a locked dependency",
            super::python("-B").arg("benches/test_benchmark_graph.py"),
        )
    }

    /// A deep reproduction keeps the same dependency edit and tool order. Scoring either preparation distorts the comparison.
    #[test]
    fn deep_reproduction_keeps_the_leaf_edit() -> Result<(), String> {
        let text = plan("hd-lang", "deep,deep", "macos-arm64", None)?;
        let parsed = Json::parse(&text)?;
        let steps = parsed.get("hosts").items()[0].get("projects").items()[0]
            .get("steps")
            .items();
        let observed: Vec<_> = steps
            .iter()
            .map(|step| {
                (
                    step.get("comparison").text(),
                    matches!(step.get("score"), Json::Bool(true)),
                )
            })
            .collect();
        assert_eq!(observed, [("build", false), ("leaf", false), ("deep", true)]);
        let deep = &steps[2];
        let deps: Vec<_> = deep.get("prerequisites").items().iter().map(Json::text).collect();
        assert_eq!(deps, ["build", "leaf"]);
        assert_eq!(
            deep.get("reproduce").text(),
            "cargo xtask lab run hd-lang deep macos-arm64"
        );
        let full = Json::parse(&plan("all", "all", "all", None)?)?;
        let entry = full
            .get("hosts")
            .items()
            .iter()
            .flat_map(|host| host.get("projects").items())
            .flat_map(|project| project.get("steps").items())
            .find(|step| step.get("reproduce") == deep.get("reproduce"));
        assert_eq!(entry, Some(deep));
        Ok(())
    }

    /// A shared first build supplies both groups. Repeating it or warming after an edit changes the starting state.
    #[test]
    fn overlapping_groups_share_the_first_build() -> Result<(), String> {
        let plan = Json::parse(&plan("ripgrep", "trees,cold,warm-build,leaf", "linux-arm64", None)?)?;
        let project = &plan.get("hosts").items()[0].get("projects").items()[0];
        let order: Vec<_> = project
            .get("steps")
            .items()
            .iter()
            .map(|s| s.get("comparison").text())
            .collect();
        assert_eq!(
            order,
            [
                "build",
                "warm-build",
                "leaf",
                "tree-2",
                "tree-edit",
                "check",
                "test",
                "doc",
                "release",
                "tree-8"
            ]
        );
        Ok(())
    }
    /// Each tool must make both edits in checkout two before the next checkout starts.
    /// A repeated first build would also give Subrosa a warm store. Each cold request needs a separate store.
    #[test]
    fn local_tools_share_one_build_and_the_same_edits() -> Result<(), String> {
        let text = plan(
            "ripgrep",
            "session,agents,requests,developer",
            "macos-arm64",
            Some("kache,sccache,kache"),
        )?;
        let plan = Json::parse(&text)?;
        let steps = plan.get("hosts").items()[0].get("projects").items()[0]
            .get("steps")
            .items();
        let order: Vec<_> = steps.iter().map(|s| s.get("comparison").text()).collect();
        assert_eq!(
            order,
            [
                "build",
                "leaf",
                "deep",
                "edit-again",
                "undo",
                "redo",
                "switch-away",
                "switch-back",
                "tree-2",
                "tree-edit",
                "tree-edit-again",
                "tree-next",
                "tree-5",
                "tree-8",
                "saved",
                "tree-1",
                "tree-8-same",
            ]
        );
        for request in &steps[steps.len() - 4..] {
            assert!(request.get("prerequisites").items().is_empty());
        }
        for step in steps {
            let mut tools: Vec<_> = step.get("order").items().iter().map(Json::text).collect();
            assert_eq!(tools[0], step.get("first").text());
            tools.sort_unstable();
            assert_eq!(tools, ["cargo", "kache", "sccache", "sr"]);
        }
        Ok(())
    }
}
