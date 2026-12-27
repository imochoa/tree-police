//! Per-rule query-case tests: each fixture under `tests/query-cases/<lang>/`
//! is annotated with `# <- @capture_name` comments naming the capture
//! expected to fire on the line directly above.
//!
//! Unlike `tree-sitter query --test` (which pairs assertions to matches in a
//! way that gets confused once a query file defines more than one distinct
//! capture name -- verified empirically, not a guess), this checks every
//! assertion against the actual capture spans directly, and -- the other
//! direction -- flags any capture that fires on a line with no matching
//! assertion. That gives both "should match" and "should not match"
//! coverage from one annotated file, which plain whole-file clean fixtures
//! don't: a rule firing on the wrong line of a big fixture still passes a
//! file-level `assert_clean`/`assert_match` check.

use std::fs;
use std::path::PathBuf;

use tree_police::casetest::{self, Hit};
use tree_police::config::Config;
use tree_police::rules;
use tree_police::scan::{self, ScanOptions};

/// Scan `tests/query-cases/<fixture>` with the embedded ruleset, through the
/// same `scan::scan` the CLI uses, and check every assertion fires and
/// nothing else does. The assertion syntax and checking live in
/// `tree_police::casetest`, shared with `tree-police --test`.
fn run_query_cases(fixture: &str) {
    let fixture_path = format!("tests/query-cases/{fixture}");
    let source = fs::read_to_string(&fixture_path)
        .unwrap_or_else(|err| panic!("reading {fixture_path}: {err}"));

    let assertions = casetest::parse_assertions(&source);
    assert!(
        !assertions.is_empty(),
        "{fixture_path} has no `# <- @name` assertions -- nothing to check"
    );

    let ruleset = rules::load().expect("embedded queries should compile");
    let opts = ScanOptions {
        respect_gitignore: false,
        hidden: false,
        skip_dirs: Vec::new(),
    };
    let (findings, stats) = scan::scan(
        &[PathBuf::from(&fixture_path)],
        &ruleset,
        &Config::default(),
        &opts,
    )
    .expect("scan should run");
    assert_eq!(stats.files_scanned, 1, "{fixture_path} was not scanned");
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    let hits: Vec<Hit> = findings
        .iter()
        .map(|f| Hit {
            rule_id: f.rule_id.clone(),
            start_row: f.line - 1,
            end_row: f.end_line - 1,
        })
        .collect();

    let failures: Vec<String> = casetest::check(&assertions, &hits, |_| true)
        .into_iter()
        .map(|(line, message)| format!("{fixture_path}:{line}: {message}"))
        .collect();
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn python_forbidden_patterns() {
    run_query_cases("python/forbidden-patterns.py");
}

#[test]
fn python_security_patterns() {
    run_query_cases("python/security-patterns.py");
}

#[test]
fn python_web_patterns() {
    run_query_cases("python/web-patterns.py");
}

#[test]
fn terraform_variables_and_naming() {
    run_query_cases("terraform/variables-and-naming.tf");
}

#[test]
fn terraform_security() {
    run_query_cases("terraform/security.tf");
}
