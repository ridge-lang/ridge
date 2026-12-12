//! Ridge lowering engine.
//!
//! Consumes a [`TypedWorkspace`] from `ridge-typecheck` and produces a
//! target-neutral [`LoweredWorkspace`] (Ridge Core IR). All lowering desugar
//! rules live in per-rule modules under this crate, with [`LowerCtx`]
//! carrying the per-module context.
//!
//! # Entry points
//!
//! - [`lower_workspace`] — lower an entire [`TypedWorkspace`] to Core IR.
//! - [`lower_module`] — lower a single [`TypedModule`] (LSP hot-path).

#![warn(missing_docs)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

pub mod actor_lower;
pub mod ast_type;
pub mod block;
mod collection;
mod comparison;
mod comparison_operator;
pub mod core;
pub mod ctx;
mod dictionary_signature;
pub mod error;
mod evidence;
mod evidence_identity;
mod evidence_registry;
pub mod field_accessor;
mod function_value;
pub mod guard;
mod hash;
mod hash_compound;
pub mod if_lower;
pub mod inner_fn;
pub mod interp;
pub mod item;
pub mod match_lower;
pub mod operators;
pub mod pipe;
pub mod prelude_dict;
pub mod propagate;
mod slice_pattern;
#[cfg(test)]
mod test_support;
pub mod try_block;
mod value_comparison;
pub mod with_update;

pub use ctx::LowerCtx;
pub use error::LowerError;

use ridge_ir::{LoweredModule, LoweredWorkspace};
use ridge_resolve::{assign_node_ids, ModuleId, ResolvedWorkspace};
use ridge_typecheck::{TypedModule, TypedWorkspace};
use rustc_hash::FxHashMap;

/// Lower an entire typed workspace to Core IR.
///
/// Iterates over every module in `twork` and calls [`lower_module`]
/// for each one, collecting the results into a [`LoweredWorkspace`] whose slot
/// count equals `twork.modules.len()`.  Every slot is `Some(...)` — skipping
/// error-producing modules is deferred until the per-module error handling
/// policy is wired.
///
/// `rwork` is the resolved workspace produced by name resolution; it carries the
/// per-module [`ridge_resolve::BindingMap`] tables needed by the `Ident` /
/// `Qualified` lowering rules.
///
/// On an empty workspace (`twork.modules` is empty and `twork.tycons` is empty)
/// this returns an empty [`LoweredWorkspace`] with `tycon_count == 0`, satisfying
/// the definition-of-done literal.
#[must_use]
pub fn lower_workspace(twork: &TypedWorkspace, rwork: &ResolvedWorkspace) -> LoweringResult {
    let stdlib_fqns = stdlib_fqns(rwork);
    let module_names = module_names(rwork);
    let mut errors: Vec<(ModuleId, error::LowerError)> = Vec::new();
    let modules = twork
        .modules
        .iter()
        .enumerate()
        .map(|(i, typed)| {
            let rmod = rwork.modules.get(i);
            let module_fqn = rwork
                .graph
                .modules
                .get(i)
                .map_or("", |m| m.fully_qualified_name.as_str());
            let (module, module_errors) =
                lower_module(typed, twork, rmod, &stdlib_fqns, module_fqn, &module_names);
            errors.extend(module_errors.into_iter().map(|e| (typed.id, e)));
            Some(module)
        })
        .collect();
    // Safety: a workspace with more than 2^32 TyCons is not a valid Ridge
    // program; treat overflow as saturating (defensive).
    let tycon_count = u32::try_from(twork.tycons.len()).unwrap_or(u32::MAX);
    let mut ws = LoweredWorkspace::new(modules, tycon_count);
    // Carry the type-constructor declarations forward so codegen can compute
    // record version metadata without re-running any typecheck pass.
    ws.tycons.clone_from(&twork.tycons);
    // Thread the injected version history: codegen keys migration chains by
    // hash and derives structural migrations from it.
    ws.version_history = twork.version_history.clone();
    LoweringResult {
        workspace: ws,
        errors,
    }
}

/// What lowering produced: the IR, and what it could not lower.
///
/// The errors travel beside the artefact rather than inside it, the way
/// [`ridge_typecheck::TypecheckResult`] carries its own. They used to live on
/// the per-module context and be dropped when it was consumed, so every
/// diagnostic lowering raised — including the channel it reports its own
/// invariant violations on — was built and thrown away. Returning them here
/// makes ignoring them a decision a caller has to write down.
#[derive(Debug)]
pub struct LoweringResult {
    /// The lowered workspace.
    pub workspace: LoweredWorkspace,
    /// Every error raised while lowering, paired with the module it came from.
    pub errors: Vec<(ModuleId, error::LowerError)>,
}

/// Per-`ModuleId` fully-qualified name for stdlib modules only.
///
/// A cross-stdlib-module call (`std.query` → `std.sql`) routes through the
/// stdlib bridge so its BEAM atom is the dotted FQN, not the user-module
/// `ridge_module_<id>` mangle. User modules are absent and keep the mangle.
///
/// [`lower_module`] needs this map, so anything lowering module-by-module —
/// the editor's incremental path — has to build the same one. Sharing the
/// definition is what keeps the two from drifting.
#[must_use]
pub fn stdlib_fqns(rwork: &ResolvedWorkspace) -> FxHashMap<ModuleId, String> {
    rwork
        .graph
        .modules
        .iter()
        .filter(|m| m.fully_qualified_name.starts_with("std."))
        .map(|m| (m.id, m.fully_qualified_name.clone()))
        .collect()
}

/// Source identities for all modules, independent of their arena indices.
#[must_use]
pub fn module_names(rwork: &ResolvedWorkspace) -> FxHashMap<ModuleId, String> {
    rwork
        .graph
        .modules
        .iter()
        .map(|module| (module.id, module.fully_qualified_name.clone()))
        .collect()
}

/// Lower a single typed module to Core IR.
///
/// Constructs a fresh [`LowerCtx`], attaches the resolve-layer binding tables
/// walks all top-level [`ridge_ast::Item`]s via
/// [`item::lower_item`], and calls [`LowerCtx::finish_with_items`] to produce a
/// [`LoweredModule`] whose `items` vector mirrors source order and whose
/// `node_types` length matches `typed.node_types.len()` (index-parity invariant).
///
/// `ws` carries workspace-level context (tycons, builtins) for `with` schema
/// lookup and interp `ToText` dispatch.
///
/// `rmod` is the `ResolvedModule` for this module; when `Some`, the binding
/// side-tables are attached to the context so that `Ident`/`Qualified` atoms
/// resolve correctly.  `None` is accepted defensively for test scaffolding
/// that does not run the full resolve pipeline.
#[must_use]
#[expect(
    clippy::implicit_hasher,
    reason = "callers always pass the workspace's FxHashMap; generalising over the hasher adds noise for no caller benefit"
)]
pub fn lower_module(
    typed: &TypedModule,
    ws: &TypedWorkspace,
    rmod: Option<&ridge_resolve::ResolvedModule>,
    stdlib_fqns: &FxHashMap<ModuleId, String>,
    module_fqn: &str,
    module_names: &FxHashMap<ModuleId, String>,
) -> (LoweredModule, Vec<error::LowerError>) {
    let mut ctx = LowerCtx::new(typed.id, &typed.node_types, &ws.builtins);
    // The module FQN tells stdlib modules apart and keys own-module evidence.
    module_fqn.clone_into(&mut ctx.module_fqn);
    ctx.module_names.clone_from(module_names);
    // Attach workspace-level context (tycons + builtins) for `with` schema
    // lookup (§4.5) and interp `ToText` dispatch (§4.6).
    ctx.attach_workspace(ws);
    // Attach the stdlib-module FQN map so cross-stdlib-module calls route
    // through the bridge (dotted FQN atom) instead of the user-module mangle.
    ctx.attach_stdlib_module_fqns(stdlib_fqns);
    // Attach the current module's inferred_caps side-table so that
    // lookup_inferred_caps can read the type checker's capability inference results.
    ctx.attach_inferred_caps(&typed.inferred_caps);
    // Attach the quoted-lambda side-table so quoted bodies are reified to QExpr
    // trees instead of lowered to closures.
    ctx.attach_quoted_lambdas(&typed.quoted_lambdas);
    // Attach the instance-dictionary-constraint side-table so lower_instance can
    // forward dictionaries by real head variable instead of positional sentinel.
    ctx.attach_instance_dict_constraints(&typed.instance_dict_constraints);
    ctx.error_from_sites = Some(&typed.error_from_sites);
    ctx.nullary_message_sites = Some(&typed.nullary_message_sites);
    ctx.try_scope_types = Some(&typed.try_scope_types);
    ctx.is_patterns = Some(&typed.is_patterns);
    ctx.constructor_sites = Some(&typed.constructor_sites);
    // Attach the class/instance registries for dictionary-lowering.
    ctx.attach_class_registries(&ws.class_table, &ws.instance_env);
    if let Some(rm) = rmod {
        // Reconstruct the NodeIdMap from the module AST so that
        // (Span, NodeKind) → NodeId lookups are available during lowering.
        // assign_node_ids is cheap (single AST traversal) and avoids the need
        // to store NodeIdMap persistently in ResolvedModule.
        let (nid_map, _nid_errors) = assign_node_ids(&typed.ast);
        ctx.attach_bindings(nid_map, &rm.bindings);
        // Wire the per-module symbol table for SymbolId → owner-type-name
        // lookup used by lookup_constructor_tycon (§3.2).
        // ResolvedModule.symbols is the SymbolTable built by the top-level collector.
        ctx.attach_symbol_table(&rm.symbols);
    }

    // ── Item walker — lower each top-level item in source order ──────────────
    // Instance declarations expand to multiple IR items (one dict const +
    // one private fn per method), so we collect into a flat Vec.
    let mut items: Vec<ridge_ir::IrItem> = Vec::new();
    for ast_item in &typed.ast.items {
        items.extend(item::lower_item_multi(&mut ctx, ast_item));
    }

    // ── Derived instance lowering ─────────────────────────────────────────────
    // Emit method fns + dict consts for instances synthesised from `deriving`
    // clauses. The InstanceEnv already has these registered (so the constraint
    // solver and call-site dict-plan logic see them), but the IR for the method
    // bodies and dict values must be emitted here, analogous to `lower_instance`
    // for explicit `instance` declarations.
    //
    // We only emit for instances that belong to this module (def_module ==
    // Some(typed.id.0)), so each module is self-contained.
    for derived in &ws.derived_instances {
        let Some(inst_module) = derived.instance_info.def_module else {
            continue; // prelude-injected instance — no body to emit
        };
        if inst_module != typed.id.0 {
            continue; // another module's derived instance
        }

        // Look up the class and type names for the dict symbol.
        // Class name: from the workspace class table.
        let class_name = ws.class_table.get(derived.key.0).map_or_else(
            || format!("Class{}", derived.key.0 .0),
            |ci| ci.name.clone(),
        );

        // Type name: from the workspace tycons arena (by TyConId index).
        let type_name = ws
            .tycons
            .get(derived.key.1 .0 as usize)
            .map_or_else(|| format!("Type{}", derived.key.1 .0), |td| td.name.clone());

        items.extend(item::lower_derived_instance(
            &mut ctx,
            derived,
            &class_name,
            &type_name,
        ));
    }

    evidence_registry::register(&mut ctx, &items);
    let errors = std::mem::take(&mut ctx.errors);
    (ctx.finish_with_items(items), errors)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use ridge_ir::{IrNodeId, LoweredWorkspace, ModuleId, NodeId};

    // ── Test 1: lower_workspace on an empty workspace returns empty output ─────
    //
    // TypedWorkspace is #[non_exhaustive] and lives in ridge-typecheck, so we
    // cannot construct it here directly.  Instead we verify the structural
    // contract via the constructors we added on ridge-ir.
    //
    // TODO: Add an integration-style smoke test that runs the full
    // resolve → typecheck → lower_workspace pipeline on a trivial Ridge source.
    #[test]
    fn lowered_workspace_empty_constructor() {
        let ws = LoweredWorkspace::empty(0, 0);
        assert!(ws.modules.is_empty(), "expected no modules");
        assert_eq!(ws.tycon_count, 0, "expected tycon_count 0");
    }

    // ── Test 2: LowerCtx fresh_id density and provenance ─────────────────────
    #[test]
    fn lower_ctx_fresh_id_density_and_provenance() {
        let mut ctx = LowerCtx::new(ModuleId(0), &[], crate::test_support::builtins());

        let id0 = ctx.fresh_id(Some(NodeId(0)));
        let id1 = ctx.fresh_id(None);
        let id2 = ctx.fresh_id(Some(NodeId(2)));

        // IDs must be dense starting at 0.
        assert_eq!(id0, IrNodeId(0));
        assert_eq!(id1, IrNodeId(1));
        assert_eq!(id2, IrNodeId(2));

        // source_map must contain exactly the two entries with Some(origin).
        // The synthetic node (id1, None origin) must NOT appear.
        assert_eq!(
            ctx.source_map.len(),
            2,
            "expected exactly 2 provenance entries"
        );
        assert_eq!(ctx.source_map.get(&IrNodeId(0)), Some(&NodeId(0)));
        assert_eq!(
            ctx.source_map.get(&IrNodeId(1)),
            None,
            "synthetic node must not appear in source_map"
        );
        assert_eq!(ctx.source_map.get(&IrNodeId(2)), Some(&NodeId(2)));
    }

    // ── Test 3: LowerCtx fresh_local unique names ─────────────────────────────
    #[test]
    fn lower_ctx_fresh_local_unique() {
        let mut ctx = LowerCtx::new(ModuleId(0), &[], crate::test_support::builtins());

        let name0 = ctx.fresh_local("__prop_ok");
        let name1 = ctx.fresh_local("__prop_ok");
        let name2 = ctx.fresh_local("__with_base");

        // Counter is shared across prefixes — each call increments once.
        assert_eq!(name0, "__prop_ok_0");
        assert_eq!(name1, "__prop_ok_1");
        assert_eq!(name2, "__with_base_2");
    }

    // ── Test 4: LowerCtx propagation scope stack ──────────────────────────────
    #[test]
    fn lower_ctx_propagation_scope_stack() {
        use ridge_types::Type;

        let mut ctx = LowerCtx::new(ModuleId(0), &[], crate::test_support::builtins());

        // Initially empty.
        assert!(ctx.current_propagation_scope().is_none());

        // Push one scope.
        ctx.push_propagation_scope(Type::Error);
        assert!(ctx.current_propagation_scope().is_some());

        // Pop returns it.
        let popped = ctx.pop_propagation_scope();
        assert!(popped.is_some());

        // Now empty again; pop returns None.
        let empty = ctx.pop_propagation_scope();
        assert!(empty.is_none(), "pop on empty stack must return None");
    }
}
