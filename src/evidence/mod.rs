//! Compiler evidence bound to validated unit results.
//! Missing coverage cannot prove absence. A read-only query never schedules missing compiler work.

pub mod collected;
mod kind;
pub mod rows;
pub mod unused;

pub use kind::{Coverage, KINDS, Kind, SCHEMA};

use crate::{
    digest::B3,
    format::{json::Writer as Json, rustc::Reported, state::persist},
    toolchain::lower::Found,
};

/// The identities and input key of one validated producer.
#[derive(Clone, Debug)]
pub struct Producer {
    /// Toolchain components selected for this unit.
    pub toolchain: B3,
    /// The compiler adapter kind.
    pub compiler: String,
    /// The exact compiler identity.
    pub compiler_identity: B3,
    /// The selected codegen backend.
    pub backend: String,
    /// The component identity that contains the default backend.
    pub backend_identity: B3,
    /// The optional lint or fact collector identity. Its configuration enters the action key.
    pub collector: Option<B3>,
    /// The producer action key, including its invocation and observed inputs.
    pub action: B3,
    /// The digest of the observed input values.
    pub inputs: B3,
    /// The digest of its validated output tree.
    pub output: B3,
}

/// The retained result, or the missing work, of one unit context.
#[derive(Clone, Debug)]
pub struct Record {
    /// The unit ID binds crate, role, target, features, cfgs, and profile.
    pub unit: B3,
    /// The package name.
    pub package: String,
    /// The crate name.
    pub krate: String,
    /// The target triple.
    pub target: String,
    /// A producer whose inputs and outputs validate now.
    pub producer: Option<Producer>,
    /// Why the producer is missing: `producer`, `dependency`, `backend`, `toolchain`, or `result`, which a colon and the
    /// damage of its facts can follow. A producer that failed has `errors`.
    pub missing: Option<String>,
    /// Producers that must complete first, by unit ID and build-script-run status.
    pub needs: Vec<(B3, bool)>,
    /// What the run of this unit found, and its output directory below the store, for a build script.
    pub(crate) run: Option<(Found, String)>,
}

/// The canonical payload of a fact.
#[derive(Debug)]
pub enum Data {
    /// Diagnostics retained by the producer result.
    Diagnostics(Vec<Reported>),
    /// The direct aliases that the unit does not use, from its record of unused externs.
    Unused(Vec<String>),
    /// The items, references and bindings of the fact collector, which the kinds `items` and `references` share.
    Collected(std::sync::Arc<collected::Collected>),
}

/// Positive facts and coverage supplied by a compiler output adapter.
#[derive(Debug)]
pub struct Fact {
    /// The compiler-independent fact kind.
    pub kind: Kind,
    /// The adapter's established coverage.
    pub coverage: Coverage,
    /// The payload supplied by the producer adapter.
    pub data: Data,
}

/// A read-only answer. Diagnostics come from the producer record, without another persistent copy.
#[derive(Debug)]
pub struct Known {
    /// The unit and producer binding.
    pub record: Record,
    /// Facts supplied by the validated producer's adapter.
    pub facts: Vec<Fact>,
}

impl Known {
    /// Coverage for this kind. A suppressible lint never establishes complete coverage.
    #[must_use]
    pub fn coverage(&self, kind: Kind) -> Coverage {
        self.facts
            .iter()
            .find(|fact| fact.kind == kind && self.record.producer.is_some())
            .map_or(Coverage::Missing, |fact| fact.coverage)
    }

    /// Positive compiler diagnostics for this kind.
    pub fn diagnostics(&self, kind: Kind) -> impl Iterator<Item = &Reported> {
        self.facts
            .iter()
            .filter(move |fact| fact.kind == kind && self.record.producer.is_some())
            .flat_map(|fact| match &fact.data {
                Data::Diagnostics(diagnostics) => diagnostics.iter(),
                Data::Unused(_) | Data::Collected(_) => [].iter(),
            })
    }

    /// The unused direct aliases of the unit, when its producer reported them.
    #[must_use]
    pub fn unused(&self) -> Option<&[String]> {
        (self.facts.iter())
            .filter(|_| self.record.producer.is_some())
            .find_map(|fact| match &fact.data {
                Data::Unused(unused) => Some(unused.as_slice()),
                Data::Diagnostics(_) | Data::Collected(_) => None,
            })
    }

    /// The facts of the collector, when the producer of the unit loaded it.
    #[must_use]
    pub fn collected(&self) -> Option<&std::sync::Arc<collected::Collected>> {
        (self.facts.iter())
            .filter(|_| self.record.producer.is_some())
            .find_map(|fact| match &fact.data {
                Data::Collected(collected) => Some(collected),
                Data::Diagnostics(_) | Data::Unused(_) => None,
            })
    }

    /// Writes what a fact of `kind` depends on: this unit, its producer with the inputs, and the coverage. `sr query
    /// evidence` gives the whole record of the unit.
    #[cfg(feature = "editor")]
    pub(crate) fn write_source(&self, w: &mut Json, kind: Kind) {
        let digest = |w: &mut Json, digest: Option<&B3>| match digest {
            Some(digest) => w.string(digest.hex().digits(64)),
            None => w.null(),
        };
        let producer = self.record.producer.as_ref();
        w.object_start();
        w.key("unit");
        digest(w, Some(&self.record.unit));
        w.key("crate");
        w.string(&self.record.krate);
        w.key("producer");
        digest(w, producer.map(|producer| &producer.action));
        w.key("inputs");
        digest(w, producer.map(|producer| &producer.inputs));
        w.key("coverage");
        w.string(self.coverage(kind).name());
        w.key("missing");
        match &self.record.missing {
            Some(reason) => w.string(reason),
            None => w.null(),
        }
        w.object_end();
    }

    /// One canonical JSON record for the requested kinds.
    #[must_use]
    pub fn json(&self, kinds: &[Kind]) -> String {
        let record = &self.record;
        let mut w = Json::new();
        w.object_start();
        w.key("type");
        w.string("evidence");
        w.key("schema");
        w.u64(u64::from(SCHEMA));
        w.key("unit");
        w.string(record.unit.hex().digits(64));
        for (name, value) in [
            ("package", &record.package),
            ("crate", &record.krate),
            ("target", &record.target),
        ] {
            w.key(name);
            w.string(value);
        }
        w.key("producer");
        match &record.producer {
            Some(producer) => producer.json(&mut w),
            None => w.null(),
        }
        w.key("facts");
        w.array_start();
        for &kind in kinds {
            w.object_start();
            w.key("kind");
            w.string(kind.name());
            w.key("coverage");
            w.string(self.coverage(kind).name());
            w.key("diagnostics");
            w.array_start();
            for diagnostic in self.diagnostics(kind) {
                w.raw(diagnostic.json());
            }
            w.array_end();
            if let Some(unused) = self.unused().filter(|_| kind == Kind::UnusedExterns) {
                w.key("unused");
                w.array_start();
                for alias in unused {
                    w.string(alias);
                }
                w.array_end();
            }
            match (kind, self.collected()) {
                (Kind::Items, Some(collected)) => {
                    w.key("items");
                    collected.write_items(&mut w);
                }
                (Kind::References, Some(collected)) => {
                    w.key("references");
                    collected.write_references(&mut w);
                }
                _ => {}
            }
            w.object_end();
        }
        w.array_end();
        w.key("missing");
        w.object_start();
        w.key("reason");
        match &record.missing {
            Some(reason) => w.string(reason),
            None => w.null(),
        }
        w.key("producers");
        w.array_start();
        for (unit, run) in &record.needs {
            w.object_start();
            w.key("unit");
            w.string(unit.hex().digits(64));
            w.key("run");
            w.bool(*run);
            w.object_end();
        }
        w.array_end();
        w.key("kinds");
        w.array_start();
        for &kind in kinds {
            if self.coverage(kind) != Coverage::Complete {
                w.string(kind.name());
            }
        }
        w.array_end();
        w.object_end();
        w.object_end();
        w.finish()
    }
}

impl Producer {
    fn json(&self, w: &mut Json) {
        w.object_start();
        w.key("compiler");
        w.string(&self.compiler);
        w.key("backend");
        w.string(&self.backend);
        for (name, digest) in [
            ("toolchain", &self.toolchain),
            ("compiler-identity", &self.compiler_identity),
            ("backend-identity", &self.backend_identity),
            ("action", &self.action),
            ("inputs", &self.inputs),
            ("output", &self.output),
        ] {
            w.key(name);
            w.string(digest.hex().digits(64));
        }
        w.key("collector");
        match &self.collector {
            Some(digest) => w.string(digest.hex().digits(64)),
            None => w.null(),
        }
        w.object_end();
    }
}

persist!(Producer {
    toolchain,
    compiler,
    compiler_identity,
    backend,
    backend_identity,
    collector,
    action,
    inputs,
    output
});

persist!(Record {
    unit,
    package,
    krate,
    target,
    producer,
    missing,
    needs,
    run
});
