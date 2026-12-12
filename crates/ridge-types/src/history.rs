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

/// How one shape differs from another, field by field.
///
/// This is the single description of a shape change that the reload check
/// and code generation both read, so what the check calls derivable is
/// exactly what the generated code migrates. It never infers a rename: a
/// field that disappears and one that appears are reported as exactly that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDelta {
    /// Old field names absent from the new shape, in old order.
    pub removed: Vec<String>,
    /// New `(name, rendered type)` pairs absent from the old shape, in new
    /// order.
    pub added: Vec<(String, String)>,
    /// Names present in both shapes with a different rendered type, in old
    /// order.
    pub retyped: Vec<String>,
}

impl FieldDelta {
    /// The `(removed, added)` pair when the change is exactly one removed
    /// field and one added field of the same type, at any position: the
    /// shape a rename would have. Callers report it as ambiguous rather than
    /// carry the value across.
    #[must_use]
    pub fn rename_shaped(&self, old: &[(String, String)]) -> Option<(String, String)> {
        let ([gone], [(new_name, new_ty)]) = (self.removed.as_slice(), self.added.as_slice())
        else {
            return None;
        };
        if !self.retyped.is_empty() {
            return None;
        }
        let gone_ty = old.iter().find(|(n, _)| n == gone).map(|(_, t)| t)?;
        (gone_ty == new_ty).then(|| (gone.clone(), new_name.clone()))
    }

    /// Every removed field that shares its type with some added field, and
    /// every added field that shares its type with some removed field: the
    /// pairs any of which could be a rename. `None` when there are none.
    /// Wider than [`Self::rename_shaped`], so a rename made together with
    /// other edits is still caught.
    #[must_use]
    pub fn possible_renames(&self, old: &[(String, String)]) -> Option<(Vec<String>, Vec<String>)> {
        let removed_ty = |name: &String| old.iter().find(|(n, _)| n == name).map(|(_, t)| t);
        let gone: Vec<String> = self
            .removed
            .iter()
            .filter(|r| removed_ty(r).is_some_and(|t| self.added.iter().any(|(_, at)| at == t)))
            .cloned()
            .collect();
        if gone.is_empty() {
            return None;
        }
        let came: Vec<String> = self
            .added
            .iter()
            .filter(|(_, at)| self.removed.iter().any(|r| removed_ty(r) == Some(at)))
            .map(|(n, _)| n.clone())
            .collect();
        Some((gone, came))
    }

    /// Whether a record value of the old shape can be converted with no
    /// user input: only removals, which drop the field.
    #[must_use]
    pub const fn record_derivable(&self) -> bool {
        self.added.is_empty() && self.retyped.is_empty()
    }
}

/// Compare two ordered `(name, rendered type)` shapes.
#[must_use]
pub fn field_delta(old: &[(String, String)], new: &[(String, String)]) -> FieldDelta {
    let removed = old
        .iter()
        .filter(|(n, _)| !new.iter().any(|(nn, _)| nn == n))
        .map(|(n, _)| n.clone())
        .collect();
    let added = new
        .iter()
        .filter(|(n, _)| !old.iter().any(|(on, _)| on == n))
        .cloned()
        .collect();
    let retyped = old
        .iter()
        .filter(|(n, t)| new.iter().any(|(nn, nt)| nn == n && nt != t))
        .map(|(n, _)| n.clone())
        .collect();
    FieldDelta {
        removed,
        added,
        retyped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|(n, t)| ((*n).to_owned(), (*t).to_owned()))
            .collect()
    }

    #[test]
    fn identical_shapes_have_an_empty_delta() {
        let s = shape(&[("name", "Text"), ("age", "Int")]);
        let d = field_delta(&s, &s);
        assert!(d.removed.is_empty() && d.added.is_empty() && d.retyped.is_empty());
        assert!(d.record_derivable());
        assert_eq!(d.rename_shaped(&s), None);
    }

    #[test]
    fn two_removals_are_derivable() {
        let old = shape(&[("a", "Int"), ("name", "Text"), ("b", "Bool")]);
        let new = shape(&[("name", "Text")]);
        let d = field_delta(&old, &new);
        assert_eq!(d.removed, vec!["a".to_owned(), "b".to_owned()]);
        assert!(d.record_derivable());
    }

    #[test]
    fn one_removal_and_one_same_typed_addition_is_rename_shaped_at_any_position() {
        let old = shape(&[("mail", "Text"), ("name", "Text")]);
        let new = shape(&[("name", "Text"), ("email", "Text")]);
        let d = field_delta(&old, &new);
        assert_eq!(
            d.rename_shaped(&old),
            Some(("mail".to_owned(), "email".to_owned()))
        );
        assert!(!d.record_derivable());
    }

    #[test]
    fn one_removal_and_one_differently_typed_addition_is_not_rename_shaped() {
        let old = shape(&[("mail", "Text")]);
        let new = shape(&[("count", "Int")]);
        let d = field_delta(&old, &new);
        assert_eq!(d.rename_shaped(&old), None);
        assert_eq!(d.added, vec![("count".to_owned(), "Int".to_owned())]);
    }

    #[test]
    fn possible_renames_catch_a_rename_made_with_other_edits() {
        let old = shape(&[("count", "Int"), ("label", "Text")]);
        let new = shape(&[("total", "Int"), ("step", "Int"), ("note", "Bool")]);
        let d = field_delta(&old, &new);
        assert_eq!(d.rename_shaped(&old), None);
        assert_eq!(
            d.possible_renames(&old),
            Some((
                vec!["count".to_owned()],
                vec!["total".to_owned(), "step".to_owned()]
            ))
        );
        let unrelated = field_delta(&shape(&[("label", "Text")]), &shape(&[("step", "Int")]));
        assert_eq!(
            unrelated.possible_renames(&shape(&[("label", "Text")])),
            None
        );
    }

    #[test]
    fn a_retype_is_reported_and_not_derivable() {
        let old = shape(&[("age", "Int")]);
        let new = shape(&[("age", "Text")]);
        let d = field_delta(&old, &new);
        assert_eq!(d.retyped, vec!["age".to_owned()]);
        assert!(d.removed.is_empty() && d.added.is_empty());
        assert!(!d.record_derivable());
    }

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
