//! The encoding of each plan record that the engine keeps.

use super::{
    profile::Codegen,
    units::{Cause, Docs, DomainSet, DomainSets, Input, Listed, Lto, Place, Request, Role, Unit, Units},
};
use crate::{
    digest::Sink,
    format::state::{Decoder, Persist, Writer, persist},
    project::{DEBUG, LTO, OPT_LEVEL, PANIC},
};

persist!(Request {
    tool,
    packages,
    project_defaults,
    kinds,
    each_kind,
    crates,
    target,
    profile,
    features,
    all_features,
    default_features,
    isolated,
    fixtures,
    tests,
    once,
    selected,
    msrv,
    sanitizer,
    docs,
    deps
});

persist!(Docs {
    packages,
    deps,
    private
});

impl<T> Persist for Listed<T> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.digest.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            digest: Persist::decode(d)?,
            items: None,
        })
    }
}

impl Persist for Place {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Member => e.tag(0),
            Self::Path => e.tag(1),
            Self::Store { registry, identity } => {
                e.tag(2);
                registry.encode(e);
                identity.encode(e);
            }
            Self::Git { record, cargo } => {
                e.tag(3);
                record.encode(e);
                cargo.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Member),
            1 => Some(Self::Path),
            2 => Some(Self::Store {
                registry: Persist::decode(d)?,
                identity: Persist::decode(d)?,
            }),
            3 => Some(Self::Git {
                record: Persist::decode(d)?,
                cargo: Persist::decode(d)?,
            }),
            _ => None,
        }
    }
}

impl Persist for Role {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.tag(*self as u8);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Host),
            1 => Some(Self::Target),
            2 => Some(Self::Lint),
            _ => None,
        }
    }
}

impl Persist for Cause {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Request => e.tag(0),
            Self::Feature(feature) => {
                e.tag(1);
                feature.encode(e);
            }
            Self::Entry { from, dep, by } => {
                e.tag(2);
                from.encode(e);
                dep.encode(e);
                by.encode(e);
            }
            Self::Domain { from, dep } => {
                e.tag(3);
                from.encode(e);
                dep.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Request),
            1 => Some(Self::Feature(Persist::decode(d)?)),
            2 => Some(Self::Entry {
                from: Persist::decode(d)?,
                dep: Persist::decode(d)?,
                by: Persist::decode(d)?,
            }),
            3 => Some(Self::Domain {
                from: Persist::decode(d)?,
                dep: Persist::decode(d)?,
            }),
            _ => None,
        }
    }
}

impl Persist for Input {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Link { name, unit } => {
                e.tag(0);
                name.encode(e);
                unit.encode(e);
            }
            Self::Run(unit) => {
                e.tag(1);
                unit.encode(e);
            }
            Self::Exe(unit) => {
                e.tag(2);
                unit.encode(e);
            }
            Self::File { name, unit } => {
                e.tag(3);
                name.encode(e);
                unit.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Link {
                name: Persist::decode(d)?,
                unit: Persist::decode(d)?,
            }),
            1 => Some(Self::Run(Persist::decode(d)?)),
            2 => Some(Self::Exe(Persist::decode(d)?)),
            3 => Some(Self::File {
                name: Persist::decode(d)?,
                unit: Persist::decode(d)?,
            }),
            _ => None,
        }
    }
}

/// The unit ID takes each setting in place of the profile name.
impl Persist for Codegen {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.str(self.opt_level);
        e.str(self.debug);
        e.option(self.split_debuginfo.as_ref(), |e, layout| e.str(layout));
        e.str(self.lto);
        self.codegen_units.encode(e);
        e.str(self.panic.expect("planned units have a target panic strategy"));
        self.strip.encode(e);
        self.overflow_checks.encode(e);
        self.debug_assertions.encode(e);
        self.frame_pointers.encode(e);
        self.rustflags.encode(e);
        self.linker.encode(e);
        self.coverage.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            opt_level: d.word(OPT_LEVEL)?,
            debug: d.word(DEBUG)?,
            split_debuginfo: d.option(|d| d.word(crate::project::SPLIT_DEBUGINFO))?,
            lto: d.word(LTO)?,
            codegen_units: Persist::decode(d)?,
            panic: Some(d.word(PANIC)?),
            strip: Persist::decode(d)?,
            overflow_checks: Persist::decode(d)?,
            debug_assertions: Persist::decode(d)?,
            frame_pointers: Persist::decode(d)?,
            rustflags: Persist::decode(d)?,
            linker: Persist::decode(d)?,
            coverage: Persist::decode(d)?,
        })
    }
}

impl Persist for Unit {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.id.encode(e);
        self.package.encode(e);
        self.dir.encode(e);
        self.place.encode(e);
        self.krate.encode(e);
        self.kind.encode(e);
        self.crate_types.encode(e);
        self.set.encode(e);
        self.path.encode(e);
        self.edition.encode(e);
        self.role.encode(e);
        self.compiler.encode(e);
        self.triple.encode(e);
        self.harness.encode(e);
        self.codegen.encode(e);
        self.features.encode(e);
        self.cfg.encode(e);
        self.inputs.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            id: Persist::decode(d)?,
            package: Persist::decode(d)?,
            dir: Persist::decode(d)?,
            place: Persist::decode(d)?,
            krate: Persist::decode(d)?,
            kind: Persist::decode(d)?,
            crate_types: Persist::decode(d)?,
            set: Persist::decode(d)?,
            path: Persist::decode(d)?,
            edition: Persist::decode(d)?,
            role: Persist::decode(d)?,
            compiler: Persist::decode(d)?,
            triple: Persist::decode(d)?,
            harness: Persist::decode(d)?,
            codegen: Persist::decode(d)?,
            lto: Lto::Object,
            features: Persist::decode(d)?,
            cfg: Persist::decode(d)?,
            inputs: Persist::decode(d)?,
        })
    }
}

impl Persist for Units {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.profile.encode(e);
        self.codegen.encode(e);
        self.units.encode(e);
        self.source_files.encode(e);
        self.generators.encode(e);
        self.roots.encode(e);
        self.doctests.encode(e);
        self.waiting.encode(e);
        self.ignored.encode(e);
        self.replaced.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let units = Self {
            profile: Persist::decode(d)?,
            codegen: Persist::decode(d)?,
            units: Persist::decode(d)?,
            source_files: Persist::decode(d)?,
            generators: Persist::decode(d)?,
            roots: Persist::decode(d)?,
            doctests: Persist::decode(d)?,
            waiting: Persist::decode(d)?,
            ignored: Persist::decode(d)?,
            replaced: Persist::decode(d)?,
        };
        let count = units.units.len();
        if units.units.iter().enumerate().any(|(at, unit)| {
            unit.codegen.index() >= units.codegen.len() || unit.inputs.iter().any(|input| input.unit().index() >= at)
        }) || units.generators.iter().any(|(index, _, _)| {
            units
                .units
                .get(index.index())
                .is_none_or(|unit| unit.kind != crate::project::CrateKind::Bin || unit.harness)
        }) || units.roots.iter().any(|root| root.index() >= count)
            || units
                .doctests
                .iter()
                .any(|(lib, inputs)| lib.index() >= count || inputs.iter().any(|input| input.unit().index() >= count))
        {
            return None;
        }
        let mut names = crate::model::hash::FastSet::default();
        for (owner, source, file) in &units.source_files {
            let inputs = &units.units.get(owner.index())?.inputs;
            if !inputs
                .iter()
                .any(|edge| matches!(edge, Input::Link { unit, .. } if unit == source))
                || !names.insert((owner.index(), &file.name))
            {
                return None;
            }
        }
        units.with_lto()
    }
}

persist!(DomainSets { sets });

persist!(DomainSet {
    dir,
    place,
    role,
    triple,
    given,
    features,
    cfg
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Interner, sys::rt::Runtime};

    /// The state reader refuses a root or doctest outside the unit table even when the plan disables LTO.
    #[test]
    fn a_stored_plan_rejects_unknown_units_without_lto() {
        Runtime::new().unwrap().run(async |runtime| {
            let mut names = Interner::new(runtime.graph());
            let profile = names.intern_str("dev").unwrap();
            let mut read = |tail: &[u8]| {
                // Profile, zero codegen settings, zero units, zero file bindings, then roots, doctests, waiting, ignored, and replaced.
                let bytes = [&b"\x03dev\0\0\0"[..], tail].concat();
                Units::decode(&mut Decoder::with_budget(&bytes, runtime.buffers(), &mut names))
            };
            assert_eq!(read(&[0, 0, 0, 0, 0]), Some(Units::none(profile)));
            assert_eq!(read(&[1, 0, 0, 0, 0, 0]), None);
            assert_eq!(read(&[0, 1, 0, 0, 0, 0, 0]), None);
        });
    }
}
