//! Compatibility classification of a change set.

use ridge_types::CapabilitySet;

use crate::diff::{ChangeSet, ModuleChange, SymbolChange};
use crate::render::capability_name;
use ridge_types::history::field_delta;

/// The reload verdict for one changed symbol or module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Reload applies with no state work.
    Compatible,
    /// Reload applies; the compiler derives the migration (dropped fields,
    /// added actor state starting at its initial value).
    AutoMigrate { note: String },
    /// Reload cannot apply; reason is user-facing.
    Incompatible { reason: String },
}

/// One row of the check report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolVerdict {
    /// Module FQN the change belongs to.
    pub module: String,
    /// Symbol name (module FQN again for module-level rows).
    pub symbol: String,
    /// The compatibility verdict.
    pub verdict: Verdict,
}

/// The full `reload --check` report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// One verdict per change, in diff order.
    pub verdicts: Vec<SymbolVerdict>,
}

impl CheckReport {
    /// True when nothing is `Incompatible`.
    #[must_use]
    pub fn is_reloadable(&self) -> bool {
        self.verdicts
            .iter()
            .all(|v| !matches!(v.verdict, Verdict::Incompatible { .. }))
    }
}

/// Classifies every change. Deterministic output order (input order).
#[must_use]
pub fn check(cs: &ChangeSet) -> CheckReport {
    let mut verdicts = Vec::new();
    for m in &cs.modules {
        match m {
            ModuleChange::Added { fqn } => verdicts.push(SymbolVerdict {
                module: fqn.clone(),
                symbol: fqn.clone(),
                verdict: Verdict::Compatible,
            }),
            ModuleChange::Removed {
                fqn,
                had_public_symbols,
            } => {
                let verdict = if *had_public_symbols {
                    Verdict::Incompatible {
                        reason: format!("module `{fqn}` with public symbols was removed"),
                    }
                } else {
                    Verdict::Compatible
                };
                verdicts.push(SymbolVerdict {
                    module: fqn.clone(),
                    symbol: fqn.clone(),
                    verdict,
                });
            }
            ModuleChange::Changed { fqn, symbols } => {
                for s in symbols {
                    verdicts.push(SymbolVerdict {
                        module: fqn.clone(),
                        symbol: change_name(s).to_string(),
                        verdict: classify(s),
                    });
                }
            }
        }
    }
    CheckReport { verdicts }
}

/// The symbol name carried by any `SymbolChange` variant.
fn change_name(c: &SymbolChange) -> &str {
    match c {
        SymbolChange::Added { name }
        | SymbolChange::Removed { name, .. }
        | SymbolChange::FnSignatureChanged { name, .. }
        | SymbolChange::FnConstraintsChanged { name, .. }
        | SymbolChange::FnCapsChanged { name, .. }
        | SymbolChange::ConstChanged { name, .. }
        | SymbolChange::RecordShapeChanged { name, .. }
        | SymbolChange::UnionVariantsChanged { name, .. }
        | SymbolChange::AliasChanged { name, .. }
        | SymbolChange::ActorStateChanged { name, .. }
        | SymbolChange::ActorHandlersChanged { name, .. }
        | SymbolChange::KindChanged { name, .. } => name,
    }
}

/// The compatibility relation over one symbol change.
fn classify(c: &SymbolChange) -> Verdict {
    match c {
        SymbolChange::Added { .. } => Verdict::Compatible,
        SymbolChange::Removed { old_kind, .. } => Verdict::Incompatible {
            reason: format!("public {old_kind} was removed"),
        },
        SymbolChange::FnSignatureChanged { old, new, .. } => Verdict::Incompatible {
            reason: format!("signature changed ({old} -> {new})"),
        },
        SymbolChange::FnConstraintsChanged { unknown, .. } => Verdict::Incompatible {
            reason: if *unknown {
                "function constraints unavailable in snapshot, rebuild and restart".to_string()
            } else {
                "function constraints changed, restart required".to_string()
            },
        },
        SymbolChange::FnCapsChanged {
            old_bits, new_bits, ..
        } => caps_verdict(*old_bits, *new_bits),
        SymbolChange::ConstChanged { old, new, .. } => Verdict::Incompatible {
            reason: format!("const type changed ({old} -> {new})"),
        },
        SymbolChange::AliasChanged { old, new, .. } => Verdict::Incompatible {
            reason: format!("alias target changed ({old} -> {new})"),
        },
        SymbolChange::KindChanged {
            old_kind, new_kind, ..
        } => Verdict::Incompatible {
            reason: format!("symbol kind changed ({old_kind} -> {new_kind})"),
        },
        SymbolChange::RecordShapeChanged {
            name,
            old_fields,
            new_fields,
            ..
        } => record_shape_verdict(name, old_fields, new_fields),
        SymbolChange::UnionVariantsChanged {
            name,
            added,
            removed,
            payload_changed,
            ..
        } => {
            if !removed.is_empty() {
                let names: Vec<&str> = removed.iter().map(|v| v.name.as_str()).collect();
                Verdict::Incompatible {
                    reason: format!("union variants removed: {}", names.join(", ")),
                }
            } else if !payload_changed.is_empty() {
                Verdict::Incompatible {
                    reason: format!(
                        "union variant payloads changed: {}",
                        payload_changed.join(", ")
                    ),
                }
            } else if !added.is_empty() {
                // Recompiling dependents cannot update an exhaustive match
                // inside a closure retained from the previous version.
                let names: Vec<&str> = added.iter().map(|v| v.name.as_str()).collect();
                Verdict::Incompatible {
                    reason: format!(
                        "new variants in union `{name}` ({}): restart required because older functions may not handle them",
                        names.join(", ")
                    ),
                }
            } else {
                Verdict::Compatible
            }
        }
        SymbolChange::ActorStateChanged {
            name,
            old_state,
            new_state,
        } => actor_state_verdict(name, old_state, new_state),
        SymbolChange::ActorHandlersChanged {
            removed,
            caps_changed,
            ..
        } => {
            if removed.is_empty() {
                let widened: Vec<&(String, u16, u16)> = caps_changed
                    .iter()
                    .filter(|(_, old, new)| new & !old != 0)
                    .collect();
                if widened.is_empty() {
                    Verdict::Compatible
                } else {
                    let details: Vec<String> = widened
                        .iter()
                        .map(|(h, old, new)| format!("`{h}` gained {}", gained_caps(*old, *new)))
                        .collect();
                    Verdict::Incompatible {
                        reason: format!("handler capabilities widened: {}", details.join(", ")),
                    }
                }
            } else {
                Verdict::Incompatible {
                    reason: format!("actor handlers removed: {}", removed.join(", ")),
                }
            }
        }
    }
}

/// Caps widening is incompatible; narrowing is compatible.
fn caps_verdict(old_bits: u16, new_bits: u16) -> Verdict {
    if new_bits & !old_bits == 0 {
        Verdict::Compatible
    } else {
        Verdict::Incompatible {
            reason: format!(
                "capability set widened (gained {})",
                gained_caps(old_bits, new_bits)
            ),
        }
    }
}

/// Comma-separated names of the capabilities in `new` but not in `old`.
fn gained_caps(old_bits: u16, new_bits: u16) -> String {
    CapabilitySet::from_bits(new_bits & !old_bits)
        .iter()
        .map(capability_name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Backticked names joined by `, `.
fn name_list<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    names
        .into_iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn field_pairs(fields: &[crate::snapshot::FieldSnap]) -> Vec<(String, String)> {
    fields
        .iter()
        .map(|f| (f.name.clone(), f.ty.clone()))
        .collect()
}

fn state_pairs(state: &[crate::snapshot::StateSnap]) -> Vec<(String, String)> {
    state
        .iter()
        .map(|s| (s.name.clone(), s.ty.clone()))
        .collect()
}

/// Record shape deltas. Only removals are carried over (the field is
/// dropped); anything that would need a value the old record does not have
/// is refused with the reason, and a rename is never inferred.
fn record_shape_verdict(
    name: &str,
    old_fields: &[crate::snapshot::FieldSnap],
    new_fields: &[crate::snapshot::FieldSnap],
) -> Verdict {
    let old = field_pairs(old_fields);
    let delta = field_delta(&old, &field_pairs(new_fields));
    if let Some((gone, came)) = delta.rename_shaped(&old) {
        return Verdict::Incompatible {
            reason: format!(
                "record `{name}` lost `{gone}` and gained `{came}` of the same type; renames are not carried over, so `{gone}`'s value would be lost and the change needs a restart"
            ),
        };
    }
    if !delta.retyped.is_empty() {
        return Verdict::Incompatible {
            reason: format!(
                "record `{name}` changed the type of {}; that cannot be carried over, so the change needs a restart",
                name_list(delta.retyped.iter().map(String::as_str))
            ),
        };
    }
    if !delta.added.is_empty() {
        let pronoun = if delta.added.len() == 1 { "it" } else { "them" };
        return Verdict::Incompatible {
            reason: format!(
                "record `{name}` gained {}; values built by the running code have no value for {pronoun}, so the change needs a restart",
                name_list(delta.added.iter().map(|(n, _)| n.as_str()))
            ),
        };
    }
    Verdict::AutoMigrate {
        note: format!(
            "record `{name}` drops {}",
            name_list(delta.removed.iter().map(String::as_str))
        ),
    }
}

/// Actor state deltas. Removed fields are dropped and added fields start at
/// their declared initial value; a retype, an addition with no initial value,
/// or a change shaped like a rename is refused with the reason.
fn actor_state_verdict(
    name: &str,
    old_state: &[crate::snapshot::StateSnap],
    new_state: &[crate::snapshot::StateSnap],
) -> Verdict {
    let old = state_pairs(old_state);
    let delta = field_delta(&old, &state_pairs(new_state));
    // An added field with no initial value cannot be filled whatever else
    // changed, so it is reported first and the rename reason below can say
    // the new fields start at their initial values.
    let without_initial: Vec<&str> = delta
        .added
        .iter()
        .filter(|(n, _)| !new_state.iter().any(|s| &s.name == n && s.has_default))
        .map(|(n, _)| n.as_str())
        .collect();
    if !without_initial.is_empty() {
        return Verdict::Incompatible {
            reason: format!(
                "actor `{name}` gained state {} with no initial value, so the change needs a restart",
                name_list(without_initial)
            ),
        };
    }
    if let Some((gone, came)) = delta.possible_renames(&old) {
        let came_list = name_list(came.iter().map(String::as_str));
        let start = if came.len() == 1 {
            "would start at its initial value"
        } else {
            "would start at their initial values"
        };
        return Verdict::Incompatible {
            reason: format!(
                "actor `{name}` lost state {} and gained {came_list} of the same type; renames are not carried over, so {came_list} {start} and the change needs a restart",
                name_list(gone.iter().map(String::as_str))
            ),
        };
    }
    if !delta.retyped.is_empty() {
        return Verdict::Incompatible {
            reason: format!(
                "actor `{name}` changed the type of state {}; that cannot be carried over, so the change needs a restart",
                name_list(delta.retyped.iter().map(String::as_str))
            ),
        };
    }

    let mut parts = Vec::new();
    match delta.added.as_slice() {
        [] => {}
        [(one, _)] => parts.push(format!("state field `{one}` gets its default")),
        many => parts.push(format!(
            "state fields {} get their defaults",
            name_list(many.iter().map(|(n, _)| n.as_str()))
        )),
    }
    if !delta.removed.is_empty() {
        parts.push(format!(
            "state {} dropped",
            name_list(delta.removed.iter().map(String::as_str))
        ));
    }
    Verdict::AutoMigrate {
        note: parts.join("; "),
    }
}

#[cfg(test)]
mod tests {
    use crate::diff::{ChangeSet, ModuleChange, SymbolChange};
    use crate::snapshot::{FieldSnap, StateSnap, VariantSnap};

    use super::*;

    fn cs(symbols: Vec<SymbolChange>) -> ChangeSet {
        ChangeSet {
            modules: vec![ModuleChange::Changed {
                fqn: "app.m".to_string(),
                symbols,
            }],
        }
    }

    fn only(cs: &ChangeSet) -> Verdict {
        let report = check(cs);
        assert_eq!(report.verdicts.len(), 1, "expected one verdict");
        report.verdicts[0].verdict.clone()
    }

    fn fields(pairs: &[(&str, &str)]) -> Vec<FieldSnap> {
        pairs
            .iter()
            .map(|(n, t)| FieldSnap {
                name: (*n).to_string(),
                ty: (*t).to_string(),
            })
            .collect()
    }

    fn states(pairs: &[(&str, &str, bool)]) -> Vec<StateSnap> {
        pairs
            .iter()
            .map(|(n, t, d)| StateSnap {
                name: (*n).to_string(),
                ty: (*t).to_string(),
                has_default: *d,
            })
            .collect()
    }

    fn variants(pairs: &[(&str, &str)]) -> Vec<VariantSnap> {
        pairs
            .iter()
            .map(|(n, p)| VariantSnap {
                name: (*n).to_string(),
                payload: (*p).to_string(),
            })
            .collect()
    }

    // ── fns ─────────────────────────────────────────────────────────────

    #[test]
    fn added_fn_compatible() {
        let v = only(&cs(vec![SymbolChange::Added {
            name: "f".to_string(),
        }]));
        assert_eq!(v, Verdict::Compatible);
    }

    #[test]
    fn removed_pub_fn_incompatible() {
        let v = only(&cs(vec![SymbolChange::Removed {
            name: "f".to_string(),
            old_kind: "fn",
        }]));
        assert!(matches!(v, Verdict::Incompatible { .. }), "{v:?}");
    }

    #[test]
    fn fn_signature_change_incompatible() {
        let v = only(&cs(vec![SymbolChange::FnSignatureChanged {
            name: "f".to_string(),
            old: "fn(Int) -> Int".to_string(),
            new: "fn(Text) -> Int".to_string(),
        }]));
        match v {
            Verdict::Incompatible { reason } => {
                assert!(
                    reason.contains("fn(Int) -> Int -> fn(Text) -> Int"),
                    "{reason}"
                );
            }
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    #[test]
    fn fn_caps_widening_incompatible() {
        // bit 0 = io
        let v = only(&cs(vec![SymbolChange::FnCapsChanged {
            name: "f".to_string(),
            old_bits: 0,
            new_bits: 1,
        }]));
        match v {
            Verdict::Incompatible { reason } => assert!(reason.contains("io"), "{reason}"),
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    #[test]
    fn fn_caps_narrowing_compatible() {
        let v = only(&cs(vec![SymbolChange::FnCapsChanged {
            name: "f".to_string(),
            old_bits: 1,
            new_bits: 0,
        }]));
        assert_eq!(v, Verdict::Compatible);
    }

    // ── records ─────────────────────────────────────────────────────────

    fn record_change(old: &[(&str, &str)], new: &[(&str, &str)]) -> Verdict {
        only(&cs(vec![SymbolChange::RecordShapeChanged {
            name: "User".to_string(),
            old_version: 1,
            old_fields: fields(old),
            new_fields: fields(new),
        }]))
    }

    fn incompatible_reason(v: Verdict) -> String {
        match v {
            Verdict::Incompatible { reason } => reason,
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    #[test]
    fn record_two_removals_auto_migrate() {
        let v = record_change(
            &[("name", "Text"), ("age", "Int"), ("nick", "Text")],
            &[("name", "Text")],
        );
        assert_eq!(
            v,
            Verdict::AutoMigrate {
                note: "record `User` drops `age`, `nick`".to_string()
            }
        );
    }

    #[test]
    fn record_added_field_incompatible() {
        let reason = incompatible_reason(record_change(
            &[("name", "Text")],
            &[("name", "Text"), ("email", "Text"), ("age", "Int")],
        ));
        assert_eq!(
            reason,
            "record `User` gained `email`, `age`; values built by the running code have no value for them, so the change needs a restart"
        );
    }

    #[test]
    fn record_retyped_field_incompatible() {
        let reason = incompatible_reason(record_change(&[("age", "Int")], &[("age", "Text")]));
        assert_eq!(
            reason,
            "record `User` changed the type of `age`; that cannot be carried over, so the change needs a restart"
        );
    }

    #[test]
    fn record_rename_shaped_incompatible_any_position() {
        let reason = incompatible_reason(record_change(
            &[("mail", "Text"), ("name", "Text")],
            &[("name", "Text"), ("email", "Text")],
        ));
        assert_eq!(
            reason,
            "record `User` lost `mail` and gained `email` of the same type; renames are not carried over, so `mail`'s value would be lost and the change needs a restart"
        );
    }

    // ── unions ──────────────────────────────────────────────────────────

    #[test]
    fn union_append_requires_restart_for_retained_matches() {
        let v = only(&cs(vec![SymbolChange::UnionVariantsChanged {
            name: "E".to_string(),
            old_version: 1,
            added: variants(&[("Extra", ""), ("More", "Int")]),
            removed: vec![],
            payload_changed: vec![],
        }]));
        match v {
            Verdict::Incompatible { reason } => {
                assert!(reason.contains("`E`"), "{reason}");
                assert!(reason.contains("Extra, More"), "{reason}");
                assert!(reason.contains("restart"), "{reason}");
            }
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    #[test]
    fn union_variant_removed_incompatible() {
        let v = only(&cs(vec![SymbolChange::UnionVariantsChanged {
            name: "E".to_string(),
            old_version: 1,
            added: vec![],
            removed: variants(&[("C", "Text")]),
            payload_changed: vec![],
        }]));
        match v {
            Verdict::Incompatible { reason } => assert!(reason.contains('C'), "{reason}"),
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    #[test]
    fn union_payload_change_incompatible() {
        let v = only(&cs(vec![SymbolChange::UnionVariantsChanged {
            name: "E".to_string(),
            old_version: 1,
            added: vec![],
            removed: vec![],
            payload_changed: vec!["B".to_string()],
        }]));
        match v {
            Verdict::Incompatible { reason } => assert!(reason.contains('B'), "{reason}"),
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    // ── aliases, consts ─────────────────────────────────────────────────

    #[test]
    fn alias_change_incompatible() {
        let v = only(&cs(vec![SymbolChange::AliasChanged {
            name: "Bag".to_string(),
            old: "List<Int>".to_string(),
            new: "List<Text>".to_string(),
        }]));
        assert!(matches!(v, Verdict::Incompatible { .. }), "{v:?}");
    }

    #[test]
    fn const_change_incompatible() {
        let v = only(&cs(vec![SymbolChange::ConstChanged {
            name: "limit".to_string(),
            old: "Int".to_string(),
            new: "Float".to_string(),
        }]));
        assert!(matches!(v, Verdict::Incompatible { .. }), "{v:?}");
    }

    // ── actors ──────────────────────────────────────────────────────────

    #[test]
    fn actor_state_additive_with_default_auto_migrates() {
        let v = only(&cs(vec![SymbolChange::ActorStateChanged {
            name: "Counter".to_string(),
            old_state: states(&[("count", "Int", true)]),
            new_state: states(&[("count", "Int", true), ("step", "Int", true)]),
        }]));
        match v {
            Verdict::AutoMigrate { note } => assert!(note.contains("step"), "{note}"),
            other => panic!("expected AutoMigrate, got {other:?}"),
        }
    }

    fn actor_change(old: &[(&str, &str, bool)], new: &[(&str, &str, bool)]) -> Verdict {
        only(&cs(vec![SymbolChange::ActorStateChanged {
            name: "Counter".to_string(),
            old_state: states(old),
            new_state: states(new),
        }]))
    }

    #[test]
    fn actor_state_additive_without_default_incompatible() {
        let reason = incompatible_reason(actor_change(
            &[("count", "Int", true)],
            &[("count", "Int", true), ("step", "Int", false)],
        ));
        assert_eq!(
            reason,
            "actor `Counter` gained state `step` with no initial value, so the change needs a restart"
        );
    }

    #[test]
    fn actor_state_retyped_incompatible() {
        let reason = incompatible_reason(actor_change(
            &[("count", "Int", true)],
            &[("count", "Text", true)],
        ));
        assert_eq!(
            reason,
            "actor `Counter` changed the type of state `count`; that cannot be carried over, so the change needs a restart"
        );
    }

    #[test]
    fn actor_rename_shaped_incompatible() {
        let reason = incompatible_reason(actor_change(
            &[("count", "Int", true)],
            &[("total", "Int", true)],
        ));
        assert_eq!(
            reason,
            "actor `Counter` lost state `count` and gained `total` of the same type; renames are not carried over, so `total` would start at its initial value and the change needs a restart"
        );
    }

    #[test]
    fn actor_rename_with_another_addition_still_incompatible() {
        // `count` -> `total` plus a new `step`: two additions, so not exactly
        // one-for-one, but `total` could still be `count` renamed. Guessing
        // either way loses data, so it is refused.
        let reason = incompatible_reason(actor_change(
            &[("count", "Int", true)],
            &[("total", "Int", true), ("step", "Int", true)],
        ));
        assert_eq!(
            reason,
            "actor `Counter` lost state `count` and gained `total`, `step` of the same type; renames are not carried over, so `total`, `step` would start at their initial values and the change needs a restart"
        );
    }

    #[test]
    fn actor_rename_shaped_without_initial_value_reports_the_missing_value() {
        let reason = incompatible_reason(actor_change(
            &[("count", "Int", true)],
            &[("total", "Int", false)],
        ));
        assert_eq!(
            reason,
            "actor `Counter` gained state `total` with no initial value, so the change needs a restart"
        );
    }

    #[test]
    fn actor_removal_and_unrelated_addition_auto_migrate() {
        let v = actor_change(
            &[("count", "Int", true), ("label", "Text", true)],
            &[("count", "Int", true), ("step", "Int", true)],
        );
        assert_eq!(
            v,
            Verdict::AutoMigrate {
                note: "state field `step` gets its default; state `label` dropped".to_string()
            }
        );
    }

    #[test]
    fn actor_removal_only_auto_migrate() {
        let v = actor_change(
            &[("count", "Int", true), ("label", "Text", true)],
            &[("count", "Int", true)],
        );
        assert_eq!(
            v,
            Verdict::AutoMigrate {
                note: "state `label` dropped".to_string()
            }
        );
    }

    #[test]
    fn actor_handler_removed_incompatible() {
        let v = only(&cs(vec![SymbolChange::ActorHandlersChanged {
            name: "Counter".to_string(),
            added: vec![],
            removed: vec!["get".to_string()],
            caps_changed: vec![],
        }]));
        match v {
            Verdict::Incompatible { reason } => assert!(reason.contains("get"), "{reason}"),
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    #[test]
    fn actor_handler_added_compatible() {
        let v = only(&cs(vec![SymbolChange::ActorHandlersChanged {
            name: "Counter".to_string(),
            added: vec!["reset".to_string()],
            removed: vec![],
            caps_changed: vec![],
        }]));
        assert_eq!(v, Verdict::Compatible);
    }

    #[test]
    fn actor_handler_caps_widening_incompatible() {
        let v = only(&cs(vec![SymbolChange::ActorHandlersChanged {
            name: "Counter".to_string(),
            added: vec![],
            removed: vec![],
            caps_changed: vec![("bump".to_string(), 0, 1)],
        }]));
        match v {
            Verdict::Incompatible { reason } => {
                assert!(reason.contains("bump") && reason.contains("io"), "{reason}");
            }
            other => panic!("expected Incompatible, got {other:?}"),
        }
    }

    // ── kinds, modules ──────────────────────────────────────────────────

    #[test]
    fn kind_change_incompatible() {
        let v = only(&cs(vec![SymbolChange::KindChanged {
            name: "Thing".to_string(),
            old_kind: "fn",
            new_kind: "record",
        }]));
        assert!(matches!(v, Verdict::Incompatible { .. }), "{v:?}");
    }

    #[test]
    fn module_added_compatible() {
        let report = check(&ChangeSet {
            modules: vec![ModuleChange::Added {
                fqn: "app.new".to_string(),
            }],
        });
        assert_eq!(report.verdicts[0].verdict, Verdict::Compatible);
    }

    #[test]
    fn module_with_public_symbols_removed_incompatible() {
        let report = check(&ChangeSet {
            modules: vec![ModuleChange::Removed {
                fqn: "app.old".to_string(),
                had_public_symbols: true,
            }],
        });
        match &report.verdicts[0].verdict {
            Verdict::Incompatible { reason } => assert!(reason.contains("app.old"), "{reason}"),
            other => panic!("expected Incompatible, got {other:?}"),
        }
        // An emptied-out module removal is safe.
        let report2 = check(&ChangeSet {
            modules: vec![ModuleChange::Removed {
                fqn: "app.empty".to_string(),
                had_public_symbols: false,
            }],
        });
        assert_eq!(report2.verdicts[0].verdict, Verdict::Compatible);
    }

    // ── aggregation ─────────────────────────────────────────────────────

    #[test]
    fn report_reloadable_only_without_incompatible() {
        let good = check(&cs(vec![
            SymbolChange::Added {
                name: "f".to_string(),
            },
            SymbolChange::FnCapsChanged {
                name: "g".to_string(),
                old_bits: 1,
                new_bits: 0,
            },
        ]));
        assert!(good.is_reloadable());
        let bad = check(&cs(vec![
            SymbolChange::Added {
                name: "f".to_string(),
            },
            SymbolChange::Removed {
                name: "g".to_string(),
                old_kind: "fn",
            },
        ]));
        assert!(!bad.is_reloadable());
    }
}
