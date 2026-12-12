//! Version-history vocabulary shared by the typechecker, lowering, codegen,
//! and the reload snapshot tooling.
//!
//! A shape's runtime identity is its 64-bit shape hash
//! ([`crate::shape::shape_hash`]); the ordinal only orders a type's shapes.
//! The driver reads the history out of the previous build's snapshot and
//! injects it into the pipeline, mirroring how it seeds beam target names, so
//! code generation can emit derived migrations from every recorded shape to
//! the current one.

use rustc_hash::FxHashMap;

/// One versioned shape of a record or of an actor's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionEntry {
    /// Position in the type's sequence of shapes, starting at 1.
    pub ordinal: u32,
    /// Runtime identity: [`crate::shape::shape_hash`] of `shape`.
    pub hash: u64,
    /// Ordered `(field_name, rendered_type)` pairs.
    pub shape: Vec<(String, String)>,
}

/// All known previous shapes of every record and actor state in a workspace.
///
/// Each list is oldest-first and — because it is built from a snapshot —
/// ends with the version that snapshot considered current. An empty history
/// is a fresh build.
#[derive(Debug, Clone, Default)]
pub struct VersionHistory {
    /// `(module_fqn, type_name)` → versions.
    pub records: FxHashMap<(String, String), Vec<VersionEntry>>,
    /// `(module_fqn, actor_name)` → versions.
    pub actors: FxHashMap<(String, String), Vec<VersionEntry>>,
}

impl VersionHistory {
    /// True when no record and no actor carries any history (fresh build).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.actors.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_empty_reflects_records_and_actors() {
        assert!(VersionHistory::default().is_empty());
        let entry = VersionEntry {
            ordinal: 1,
            hash: 111,
            shape: vec![("name".to_owned(), "Text".to_owned())],
        };
        let mut records = VersionHistory::default();
        records
            .records
            .insert(("app.m".to_owned(), "User".to_owned()), vec![entry.clone()]);
        assert!(!records.is_empty());
        let mut actors = VersionHistory::default();
        actors
            .actors
            .insert(("app.m".to_owned(), "Counter".to_owned()), vec![entry]);
        assert!(!actors.is_empty());
    }
}
