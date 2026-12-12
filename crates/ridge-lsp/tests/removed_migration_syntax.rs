//! Source still written with the removed migration syntax keeps the editor
//! working.
//!
//! A type's `do … end` section of `migrate` hooks was removed before release.
//! A file that still has one must get a parse diagnostic on it, and the rest of
//! the file must keep answering hover: one stale block must not blank the
//! editor for everything below it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation
)]

use std::fs;
use std::path::Path;

use ridge_driver::{check_workspace_incremental, collect_diagnostics, CheckOptions};
use ridge_lsp::index::WorkspaceIndex;
use tower_lsp::lsp_types::Url;

const SRC: &str = "pub type Old = { name: Text } do
    migrate (old: Old@1) -> Old = old
end

pub type Book = { id: Int, title: Text }

pub fn titleOf (b: Book) -> Text = b.title
";

fn write_file(dir: &Path, rel: &str, content: &str) {
    let full = dir.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create dirs");
    }
    fs::write(full, content).expect("write file");
}

#[test]
fn stale_migrate_section_is_a_parse_error_and_hover_still_works() {
    let td = tempfile::TempDir::new().expect("tempdir");
    write_file(
        td.path(),
        "ridge.toml",
        "[workspace]\nname = \"stale\"\nversion = \"0.1.0\"\nmembers = [\"libs/*\"]\n",
    );
    write_file(
        td.path(),
        "libs/proj/ridge.toml",
        "[project]\nname = \"proj\"\nversion = \"0.1.0\"\nkind = \"library\"\n",
    );
    write_file(td.path(), "libs/proj/src/Main.ridge", SRC);
    let root = ridge_manifest::canonicalize(td.path()).expect("canonicalize temp root");

    let opts = CheckOptions::new(root.clone()).with_retain_indices(true);
    let state = check_workspace_incremental(opts).expect("check");
    let sources = state.source_cache();
    let diagnostics = collect_diagnostics(
        &state.disc_resolve_errors,
        &state.resolved,
        &state.type_errors,
        &state.lower_errors,
        &sources,
        &state.typed.tycons,
    );
    assert!(
        diagnostics.iter().any(|d| d.code.starts_with('P')),
        "the stale section must be reported as a parse error: {:?}",
        diagnostics.iter().map(|d| d.code).collect::<Vec<_>>()
    );

    let index = WorkspaceIndex::build(0, &state.typed, &state.resolved, &sources);
    let uri = Url::from_file_path(root.join("libs/proj/src/Main.ridge")).unwrap();
    let at = SRC.find("b: Book").unwrap() + 3;
    let before = &SRC[..at];
    let line = before.matches('\n').count() as u32;
    let col = (at - before.rfind('\n').map_or(0, |p| p + 1)) as u32;
    let card = index
        .hover_at(&uri, line, col)
        .map(|(md, _)| md)
        .expect("a declaration below the stale section still cards");
    assert!(card.contains("Book"), "{card}");
}
