//! Integration test: the injected version history reaches the lowered
//! workspace, where code generation derives record migrations from it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::missing_docs_in_private_items
)]

mod common;

use common::make_workspace;
use ridge_resolve::{discover_workspace, resolve_workspace};
use ridge_types::history::{VersionEntry, VersionHistory};

/// Run the full pipeline with an injected version history and return the
/// lowered workspace.
fn lower_with_history(id: &str, src: &str, history: &VersionHistory) -> ridge_ir::LoweredWorkspace {
    let tw = make_workspace(id, "main", src);
    let disc = discover_workspace(&tw.path);
    let ws_graph = disc.graph.expect("workspace graph must be present");
    let resolved = resolve_workspace(ws_graph);
    let checked = ridge_typecheck::typecheck_workspace_with_history(&resolved, history);
    assert!(
        checked.errors.is_empty(),
        "source must typecheck: {:?}",
        checked.errors
    );
    ridge_lower::lower_workspace(&checked.typed, &resolved).workspace
}

fn history_with_actor(name: &str, ordinal: u32, hash: u64) -> VersionHistory {
    let mut h = VersionHistory::default();
    h.actors.insert(
        ("demo.main".to_owned(), name.to_owned()),
        vec![VersionEntry {
            ordinal,
            hash,
            shape: vec![("count".to_owned(), "Int".to_owned())],
        }],
    );
    h
}

const ACTOR_SRC: &str = "pub actor Counter =\n    state count: Int = 0\n    state step: Int = 1\n    on bump =\n        count <- count + 1\n";

#[test]
fn version_history_threads_into_lowered_workspace() {
    let lowered = lower_with_history(
        "mig_thread",
        ACTOR_SRC,
        &history_with_actor("Counter", 1, 4242),
    );
    let entries = lowered
        .version_history
        .actors
        .get(&("demo.main".to_owned(), "Counter".to_owned()))
        .expect("the actor's history reaches lowering");
    assert_eq!(
        entries.iter().map(|e| e.hash).collect::<Vec<_>>(),
        vec![4242]
    );
}
