//! Portable fact kinds and coverage.

/// The evidence schema. Its kind tags remain fixed.
pub const SCHEMA: u32 = 1;

macro_rules! kinds {
    ($($kind:ident => $name:literal),+ $(,)?) => {
        /// A portable fact kind, in schema order.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Kind {
            $(#[doc = $name] $kind),+
        }

        /// Canonical names in schema order.
        pub const KINDS: &[&str] = &[$($name),+];

        impl Kind {
            /// The fact kind with this canonical name.
            #[must_use]
            pub fn named(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$kind),)+
                    _ => None,
                }
            }
        }
    };
}

kinds! {
    UnusedExterns => "unused-externs",
    CheckCfg => "check-cfg",
    UnreachablePub => "unreachable-pub",
    DeadCode => "dead-code",
    EnvReads => "env-reads",
    UnsafeSites => "unsafe-sites",
    LoadedExterns => "loaded-externs",
    Items => "items",
    References => "references",
    Retentions => "retentions",
    MacroProvenance => "macro-provenance",
}

impl Kind {
    /// The canonical name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        KINDS[self as usize]
    }

    /// The native fact kinds that a query requests by default.
    #[must_use]
    pub fn t0() -> Vec<Self> {
        vec![
            Self::UnusedExterns,
            Self::CheckCfg,
            Self::UnreachablePub,
            Self::DeadCode,
            Self::EnvReads,
            Self::UnsafeSites,
        ]
    }
}

/// What a producer establishes for one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// All required facets are established for this unit context.
    Complete,
    /// Positive facts are known. Absence remains unverified.
    Partial,
    /// No validated facts of this kind are available.
    Missing,
}

impl Coverage {
    /// The canonical coverage name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Missing => "missing",
        }
    }
}
