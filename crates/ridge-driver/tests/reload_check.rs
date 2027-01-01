//! Integration tests for `reload --check` over real compiler output.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use ridge_driver::reload::{reload_check, snapshot_path_for, ReloadCheckError};
use ridge_driver::{compile_workspace, CheckOptions, CompileOptions, EmitArtefacts};
use ridge_reload::check::Verdict;

/// Compiles the workspace in Core-only mode (no external toolchain needed)
/// and returns the diagnostics.
fn compile(tw: &common::TempWorkspace) -> Vec<ridge_diagnostics::Diagnostic> {
    let options = CompileOptions::new(tw.path.clone()).with_emit(EmitArtefacts::Core);
    compile_workspace(options).expect("compile").diagnostics
}

#[test]
fn snapshot_written_by_compile_and_reload_check_runs() {
    let tw = common::make_workspace("main", "pub fn answer () -> Int = 42\n");
    let diags = compile(&tw);
    assert!(
        !diags
            .iter()
            .any(|d| matches!(d.severity, ridge_diagnostics::Severity::Error)),
        "workspace should compile clean: {diags:?}"
    );

    let snapshot = snapshot_path_for(&tw.path, "debug");
    assert!(
        snapshot.exists(),
        "snapshot written at {}",
        snapshot.display()
    );

    // Add a second public fn — a compatible change.
    common::write_file(
        &tw.path,
        "apps/demo/src/main.ridge",
        "pub fn answer () -> Int = 42\npub fn answer2 () -> Int = 43\n",
    );
    let report = reload_check(CheckOptions::new(tw.path), &snapshot).expect("reload check");
    assert_eq!(report.verdicts.len(), 1, "one change expected: {report:?}");
    assert_eq!(report.verdicts[0].symbol, "answer2");
    assert_eq!(report.verdicts[0].verdict, Verdict::Compatible);
    assert!(report.is_reloadable());
}

#[test]
fn reload_rejects_new_variants_of_existing_unions() {
    for declaration in ["pub type Token", "pub opaque type Token", "type Token"] {
        let original = format!("{declaration} = Wrap Int | Empty\n");
        let tw = common::make_workspace("main", &original);
        let diagnostics = compile(&tw);
        assert!(
            !diagnostics
                .iter()
                .any(|d| matches!(d.severity, ridge_diagnostics::Severity::Error)),
            "{declaration}: {diagnostics:?}"
        );
        let snapshot = snapshot_path_for(&tw.path, "debug");
        // A separate union cannot introduce a new case for an existing match.
        common::write_file(
            &tw.path,
            "apps/demo/src/main.ridge",
            &format!("{original}pub type Other = More | NoneOfThese\n"),
        );
        let separate = reload_check(CheckOptions::new(tw.path.clone()), &snapshot).unwrap();
        assert!(separate.is_reloadable(), "{declaration}: {separate:?}");
        common::write_file(
            &tw.path,
            "apps/demo/src/main.ridge",
            &format!("{declaration} = Wrap Int | Empty | More\n"),
        );
        let report = reload_check(CheckOptions::new(tw.path.clone()), &snapshot).unwrap();
        assert!(!report.is_reloadable(), "{declaration}: {report:?}");
        assert!(
            report.verdicts.iter().any(|row| row.symbol == "Token"
                && matches!(&row.verdict, Verdict::Incompatible { reason }
                if reason.contains("More") && reason.contains("restart"))),
            "{declaration}: {report:?}"
        );
    }
}

#[test]
fn missing_snapshot_is_a_clear_error() {
    let tw = common::make_workspace("main", "pub fn answer () -> Int = 42\n");
    let snapshot = snapshot_path_for(&tw.path, "debug");
    match reload_check(CheckOptions::new(tw.path), &snapshot) {
        Err(ReloadCheckError::MissingSnapshot(path)) => {
            assert_eq!(path, snapshot);
            assert!(
                ReloadCheckError::MissingSnapshot(path)
                    .to_string()
                    .contains("ridge build"),
                "error should hint at `ridge build`"
            );
        }
        other => panic!("expected MissingSnapshot, got {other:?}"),
    }
}

#[test]
fn reload_checks_ordered_function_constraints() {
    let tw = common::make_workspace("main", "pub fn ident (x: a) -> a where ToText a = x\n");
    let diagnostics = compile(&tw);
    assert!(
        !diagnostics
            .iter()
            .any(|d| matches!(d.severity, ridge_diagnostics::Severity::Error)),
        "{diagnostics:?}"
    );
    let snapshot = snapshot_path_for(&tw.path, "debug");
    for (source, compatible) in [
        ("pub fn ident (x: b) -> b where ToText b = x\n", true),
        ("pub fn ident (x: a) -> a = x\n", false),
        ("pub fn ident (x: a) -> a where Eq a = x\n", false),
    ] {
        common::write_file(&tw.path, "apps/demo/src/main.ridge", source);
        let report = reload_check(CheckOptions::new(tw.path.clone()), &snapshot).unwrap();
        assert_eq!(report.is_reloadable(), compatible, "{source} {report:?}");
        if !compatible {
            assert!(
                matches!(&report.verdicts[0].verdict, Verdict::Incompatible {reason} if reason.contains("constraints changed"))
            );
        }
    }
}

#[test]
fn legacy_function_without_constraint_evidence_requires_restart() {
    let tw = common::make_workspace("main", "pub fn ident (x: a) -> a = x\n");
    compile(&tw);
    let snapshot = snapshot_path_for(&tw.path, "debug");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&snapshot).unwrap()).unwrap();
    value["format"] = serde_json::json!(3);
    let symbol = value["modules"]["demo.main"]["symbols"]["ident"]
        .as_object_mut()
        .unwrap();
    assert_eq!(symbol.remove("constraints"), Some(serde_json::json!([])));
    std::fs::write(&snapshot, serde_json::to_vec(&value).unwrap()).unwrap();
    let report = reload_check(CheckOptions::new(tw.path), &snapshot).unwrap();
    assert!(!report.is_reloadable());
    assert!(
        matches!(&report.verdicts[0].verdict, Verdict::Incompatible {reason} if reason.contains("rebuild and restart"))
    );
}

#[test]
fn older_snapshot_format_is_accepted_as_no_history() {
    let tw = common::make_workspace("main", "pub fn answer () -> Int = 42\n");
    compile(&tw);
    let snapshot = snapshot_path_for(&tw.path, "debug");
    assert!(snapshot.exists());

    // Rewrite the snapshot as the previous on-disk format: drop the keys the
    // older format did not carry and stamp its format number. Reading it back
    // must succeed with an empty version history — never an error.
    let raw = std::fs::read_to_string(&snapshot).expect("snapshot");
    let mut value: serde_json::Value = serde_json::from_str(&raw).expect("json");
    value["format"] = serde_json::json!(ridge_reload::snapshot::SNAPSHOT_FORMAT - 1);
    if let Some(modules) = value.get_mut("modules").and_then(|m| m.as_object_mut()) {
        for module in modules.values_mut() {
            if let Some(symbols) = module.get_mut("symbols").and_then(|s| s.as_object_mut()) {
                for sym in symbols.values_mut() {
                    if let Some(obj) = sym.as_object_mut() {
                        obj.remove("history");
                    }
                }
            }
        }
    }
    std::fs::write(
        &snapshot,
        serde_json::to_string_pretty(&value).expect("json"),
    )
    .expect("write older-format snapshot");

    // A compatible edit on top of the older snapshot still produces a report.
    common::write_file(
        &tw.path,
        "apps/demo/src/main.ridge",
        "pub fn answer () -> Int = 42\npub fn answer2 () -> Int = 43\n",
    );
    let report = reload_check(CheckOptions::new(tw.path), &snapshot)
        .expect("older snapshot format must be accepted as no history");
    assert_eq!(report.verdicts.len(), 1, "one change expected: {report:?}");
    assert_eq!(report.verdicts[0].verdict, Verdict::Compatible);
    assert!(report.is_reloadable());
}

#[test]
fn newer_snapshot_format_is_rejected() {
    let tw = common::make_workspace("main", "pub fn answer () -> Int = 42\n");
    compile(&tw);
    let snapshot = snapshot_path_for(&tw.path, "debug");
    let raw = std::fs::read_to_string(&snapshot).expect("snapshot");
    let mut value: serde_json::Value = serde_json::from_str(&raw).expect("json");
    value["format"] = serde_json::json!(ridge_reload::snapshot::SNAPSHOT_FORMAT + 1);
    std::fs::write(
        &snapshot,
        serde_json::to_string_pretty(&value).expect("json"),
    )
    .expect("write newer-format snapshot");

    match reload_check(CheckOptions::new(tw.path), &snapshot) {
        Err(ReloadCheckError::UnsupportedFormat(path)) => assert_eq!(path, snapshot),
        other => panic!("expected UnsupportedFormat, got {other:?}"),
    }
}

#[test]
fn incompatible_change_reported() {
    let tw = common::make_workspace("main", "pub fn f (x: Int) -> Int = x\n");
    compile(&tw);
    let snapshot = snapshot_path_for(&tw.path, "debug");
    assert!(snapshot.exists());

    common::write_file(
        &tw.path,
        "apps/demo/src/main.ridge",
        "pub fn f (x: Text) -> Int = 0\n",
    );
    let report = reload_check(CheckOptions::new(tw.path), &snapshot).expect("reload check");
    assert!(!report.is_reloadable(), "{report:?}");
    let bad = report
        .verdicts
        .iter()
        .find(|v| matches!(v.verdict, Verdict::Incompatible { .. }))
        .expect("one incompatible verdict");
    assert_eq!(bad.symbol, "f");
    assert!(
        bad.module.ends_with("main"),
        "module names the file: {}",
        bad.module
    );
}
