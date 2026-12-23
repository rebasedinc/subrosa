//! Release-only adapter for the pinned compiler. Never link compiler libraries into sr.
#![feature(rustc_private)]
extern crate rustc_driver;
extern crate rustc_interface;
extern crate rustc_middle;
extern crate rustc_public;

#[path = "../src/format/base64.rs"]
pub mod base64;

use rustc_public::{
    CrateDef,
    mir::{
        TerminatorKind,
        mono::{Instance, InstanceKind},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::ControlFlow,
    process::ExitCode,
};

fn collect(units: &BTreeMap<&str, &str>) -> ControlFlow<(), BTreeSet<String>> {
    let mut rows = BTreeSet::new();
    let mut bytes = 0;
    let mut add = |line: String| {
        let length = line.len() + 1;
        if rows.insert(line) {
            bytes += length;
            if rows.len() > 65_536 || bytes > 32 * 1024 * 1024 {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    };
    let function = |path: String| {
        let (name, _) = path.split_once("::")?;
        let unit = units.get(name)?;
        (path.len() <= 4096 && !path.chars().any(char::is_control))
            .then(|| format!("{unit} {}", base64::encode(path.as_bytes())))
    };
    if let Some(entry) = rustc_public::entry_fn().and_then(|item| function(item.name())) {
        add(format!("- - {entry}"))?;
    }
    for item in rustc_public::all_local_items() {
        if item.kind() != rustc_public::ItemKind::Fn {
            continue;
        }
        let Ok(instance) = Instance::try_from(item) else {
            continue;
        };
        let Some(caller) = function(instance.def.name()) else {
            continue;
        };
        let Some(body) = instance.body() else { continue };
        for block in &body.blocks {
            let TerminatorKind::Call { func, .. } = &block.terminator.kind else {
                continue;
            };
            let Ok(ty) = func.ty(body.locals()) else { continue };
            let kind = ty.kind();
            let Some((def, args)) = kind.fn_def() else { continue };
            let Ok(target) = Instance::resolve(def, args) else {
                continue;
            };
            if target.kind == InstanceKind::Item
                && !target.is_foreign_item()
                && let Some(callee) = function(target.def.name())
            {
                add(format!("{caller} {callee}"))?;
            }
        }
    }
    ControlFlow::Continue(rows)
}

fn main() -> ExitCode {
    use std::io::Write;
    let args = std::env::args().collect::<Vec<_>>();
    let Some(separator) = args.iter().position(|s| s == "--").filter(|&i| i > 1) else {
        return ExitCode::FAILURE;
    };
    let mut units = BTreeMap::new();
    for key in &args[1..separator] {
        let Some((name, unit)) = key.split_once('=') else {
            return ExitCode::FAILURE;
        };
        if unit.len() != 64
            || !unit.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || units.insert(name, unit).is_some()
        {
            return ExitCode::FAILURE;
        }
    }
    let mut command = vec![args[0].clone()];
    command.extend_from_slice(&args[separator + 1..]);
    let Ok(rows) = rustc_public::run!(&command, || collect(&units)) else {
        return ExitCode::FAILURE;
    };
    let mut out = std::io::stdout().lock();
    for row in rows {
        if writeln!(out, "{row}").is_err() {
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
