//! The scan engine: walk the filesystem, parse each file once, run every
//! query for its language, and collect [`Finding`]s. The per-file halves
//! (`*_source`) also back the git-history scan in [`crate::history`].

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use ignore::WalkBuilder;
use rayon::prelude::*;
use regex::bytes::Regex;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Parser, Query, QueryCursor};

use crate::config::{absolute_normalized, Catalog, Config, ExcludeDirs};
use crate::registry::{self, LangSpec};
use crate::rules::Ruleset;
use crate::severity::Severity;
use crate::suppress::Suppressions;

/// One rule match at a source location.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Finding {
    pub file: PathBuf,
    pub language: &'static str,
    pub rule_id: String,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// 1-based line of the match start.
    pub line: usize,
    /// 1-based column (byte offset within the line) of the match start.
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    /// Query file the rule came from, e.g. `rules-py.scm`.
    pub query_file: String,
    /// The source line containing the match start (trailing whitespace
    /// trimmed), cut after [`MAX_SNIPPET`] bytes.
    pub snippet: String,
}

/// One capture from an ad-hoc `--query`/`--query-file` run (see
/// [`run_query`]). Unlike [`Finding`], every non-`_` capture in a match is
/// reported, not just one "rule id" capture per pattern -- ad-hoc queries
/// are exploratory, not curated rules with a severity/category.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Match {
    pub file: PathBuf,
    pub capture: String,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    /// The capture's exact source text (may span multiple lines).
    pub text: String,
    /// The source line containing the match start, trailing whitespace
    /// trimmed -- same convention as `Finding::snippet`.
    pub snippet: String,
}

/// Longest snippet kept, in bytes; a longer line is cut there and ends in
/// `…`. Without a cap every finding copied its whole line, so a minified
/// one-line file cost (matches x line length) in memory and output.
pub const MAX_SNIPPET: usize = 400;

/// Aggregate counters for the summary line.
#[derive(Debug, Default, Clone)]
pub struct ScanStats {
    pub files_scanned: usize,
    /// Findings dropped by `tree-police: ignore…` comments.
    pub suppressed: usize,
    /// Findings dropped because a baseline file already records them.
    pub baselined: usize,
    /// Every file that was scanned (after `exclude`), for baseline updates.
    pub files: Vec<PathBuf>,
    /// Paths that could not be walked or read, one message each. A scan
    /// with any of these is incomplete, so the CLI fails it.
    pub errors: Vec<String>,
}

/// Filesystem-walk options.
pub struct ScanOptions {
    pub respect_gitignore: bool,
    pub hidden: bool,
    /// Directories never scanned, even when files inside them are passed
    /// explicitly (the rules dir's `tests/` fixtures, which violate rules on
    /// purpose). Absolute, normalized with [`absolute_normalized`].
    pub skip_dirs: Vec<PathBuf>,
}

impl ScanOptions {
    /// Whether `path` is under one of `skip_dirs`.
    pub fn skips(&self, path: &Path) -> bool {
        under_any(&self.skip_dirs, path)
    }
}

fn under_any(dirs: &[PathBuf], path: &Path) -> bool {
    !dirs.is_empty()
        && absolute_normalized(path).is_ok_and(|abs| dirs.iter().any(|dir| abs.starts_with(dir)))
}

/// Scan `paths` and return findings (sorted by file, line, column) plus stats.
/// `config` scopes rules to paths and overrides severities (see
/// [`crate::config`]); suppression comments are honored (see
/// [`crate::suppress`]).
pub fn scan(
    paths: &[PathBuf],
    ruleset: &Ruleset,
    config: &Config,
    opts: &ScanOptions,
) -> Result<(Vec<Finding>, ScanStats)> {
    if paths.is_empty() {
        return Ok((Vec::new(), ScanStats::default()));
    }

    let (mut files, mut errors) = walk_files(paths, opts, config.exclude_dirs());
    files.retain(|path| {
        registry::for_path(path).is_some_and(|spec| ruleset.language(spec.name).is_some())
            && !config.excludes(path)
            && !opts.skips(path)
    });
    let catalog = Catalog::from_ruleset(ruleset);

    let per_file: Vec<std::io::Result<(Vec<Finding>, usize)>> = files
        .par_iter()
        .map_init(Parser::new, |parser, path| {
            scan_file(parser, path, ruleset, config, &catalog)
        })
        .collect();

    let mut findings = Vec::new();
    let mut suppressed = 0;
    for (path, result) in files.iter().zip(per_file) {
        let (file_findings, file_suppressed) = match result {
            Ok(r) => r,
            Err(err) => {
                errors.push(format!("{}: {err}", path.display()));
                continue;
            }
        };
        suppressed += file_suppressed;
        findings.extend(file_findings);
    }

    findings.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.line.cmp(&b.line))
            .then(a.column.cmp(&b.column))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });

    let stats = ScanStats {
        files_scanned: files.len(),
        suppressed,
        baselined: 0,
        files,
        errors,
    };
    Ok((findings, stats))
}

/// The `ignore`-crate walker over `paths`, with the gitignore/hidden-file
/// settings. It never descends into Terraform's `.terraform` cache,
/// `opts.skip_dirs`, or directories the config's `exclude` globs cover (see
/// [`ExcludeDirs`]), so nothing under them is even read: an unreadable
/// excluded directory is not a walk error. The per-file `retain` in [`scan`]
/// still applies to explicitly passed paths.
fn walker(paths: &[PathBuf], opts: &ScanOptions, exclude: Option<ExcludeDirs>) -> WalkBuilder {
    let skip_dirs = opts.skip_dirs.clone();
    let mut builder = WalkBuilder::new(&paths[0]);
    for p in &paths[1..] {
        builder.add(p);
    }
    builder
        .hidden(!opts.hidden)
        .git_ignore(opts.respect_gitignore)
        .git_global(opts.respect_gitignore)
        .git_exclude(opts.respect_gitignore)
        .ignore(opts.respect_gitignore)
        .parents(opts.respect_gitignore)
        .filter_entry(move |entry| {
            if entry.file_name() == ".terraform" {
                return false;
            }
            if !entry.file_type().is_some_and(|t| t.is_dir()) {
                return true;
            }
            let path = entry.path();
            !under_any(&skip_dirs, path) && !exclude.as_ref().is_some_and(|ex| ex.covers_dir(path))
        });
    builder
}

/// Every file under `paths`, plus a message for every walk error (an
/// unreadable directory, a path that vanished mid-walk). A broken ignore
/// file (a bad glob in a `.gitignore`) is only a warning: it doesn't make
/// the scan incomplete, and failing on it would fail every run.
fn walk_files(
    paths: &[PathBuf],
    opts: &ScanOptions,
    exclude: Option<ExcludeDirs>,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut files = Vec::new();
    let mut errors = Vec::new();
    for result in walker(paths, opts, exclude).build() {
        let entry = match result {
            Ok(entry) => entry,
            Err(err) if is_ignore_file_error(&err) => {
                eprintln!("warning: ignore file: {err}");
                continue;
            }
            Err(err) => {
                errors.push(err.to_string());
                continue;
            }
        };
        if let Some(err) = entry.error() {
            eprintln!("warning: ignore file: {err}");
        }
        if entry.file_type().is_some_and(|t| t.is_file()) {
            files.push(entry.into_path());
        }
    }
    // Overlapping arguments (`. src`) reach the same file more than once.
    let mut seen = HashSet::new();
    files.retain(|path| seen.insert(absolute_normalized(path).unwrap_or_else(|_| path.clone())));
    (files, errors)
}

/// [`walk_files`] for the searches (`--query`, `--grep`), which only warn
/// about walk errors: they are not a lint gate.
fn walk_files_lenient(paths: &[PathBuf], opts: &ScanOptions) -> Vec<PathBuf> {
    let (files, errors) = walk_files(paths, opts, None);
    for err in errors {
        eprintln!("warning: walk error: {err}");
    }
    files
}

/// Whether a walk error comes from parsing an ignore file (`.gitignore`,
/// `.ignore`, the global gitignore) rather than from reading a path to scan.
/// Parse errors carry a line number or a glob; several at once are `Partial`.
fn is_ignore_file_error(err: &ignore::Error) -> bool {
    match err {
        ignore::Error::Partial(_)
        | ignore::Error::Glob { .. }
        | ignore::Error::WithLineNumber { .. } => true,
        ignore::Error::WithPath { err, .. } | ignore::Error::WithDepth { err, .. } => {
            is_ignore_file_error(err)
        }
        _ => false,
    }
}

/// Walk `paths` and return the single registered language present among
/// matched files. Errors (naming what it found) on zero or more than one
/// distinct language -- ad-hoc queries are grammar-specific, so an
/// ambiguous target needs an explicit `--lang`.
pub fn infer_language(paths: &[PathBuf], opts: &ScanOptions) -> Result<&'static LangSpec> {
    let mut found: Vec<&'static LangSpec> = Vec::new();
    for spec in walk_files(paths, opts, None)
        .0
        .iter()
        .filter_map(|p| registry::for_path(p))
    {
        if !found.iter().any(|s| s.name == spec.name) {
            found.push(spec);
        }
    }
    match found.len() {
        0 => Err(anyhow!(
            "no files with a registered language extension found under the given path(s); pass --lang explicitly"
        )),
        1 => Ok(found[0]),
        _ => {
            let names: Vec<_> = found.iter().map(|s| s.name).collect();
            Err(anyhow!(
                "multiple languages found ({}); pass --lang to pick one",
                names.join(", ")
            ))
        }
    }
}

/// Run an ad-hoc tree-sitter `query` (not the embedded ruleset) against
/// files of `spec`'s language under `paths`, reporting every non-`_`
/// capture per match -- see [`Match`].
pub fn run_query(
    paths: &[PathBuf],
    spec: &'static LangSpec,
    query: &Query,
    opts: &ScanOptions,
) -> Result<(Vec<Match>, ScanStats)> {
    if paths.is_empty() {
        return Ok((Vec::new(), ScanStats::default()));
    }

    let mut files = walk_files_lenient(paths, opts);
    files.retain(|path| registry::for_path(path).is_some_and(|s| s.name == spec.name));

    let per_file: Vec<Vec<Match>> = files
        .par_iter()
        .map_init(Parser::new, |parser, path| {
            query_file(parser, path, spec, query)
        })
        .collect();

    let mut matches: Vec<Match> = per_file.into_iter().flatten().collect();

    matches.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.line.cmp(&b.line))
            .then(a.column.cmp(&b.column))
    });

    let stats = ScanStats {
        files_scanned: files.len(),
        ..ScanStats::default()
    };
    Ok((matches, stats))
}

fn query_file(parser: &mut Parser, path: &Path, spec: &LangSpec, query: &Query) -> Vec<Match> {
    match fs::read(path) {
        Ok(source) => query_source(parser, path, spec, &source, query),
        Err(err) => {
            eprintln!("warning: skipping {}: {err}", path.display());
            Vec::new()
        }
    }
}

/// [`query_file`] on bytes already in memory (a working-tree file, or a
/// blob from git history -- see [`crate::history`]).
pub(crate) fn query_source(
    parser: &mut Parser,
    path: &Path,
    spec: &LangSpec,
    source: &[u8],
    query: &Query,
) -> Vec<Match> {
    if parser.set_language(&spec.language()).is_err() {
        eprintln!("error: could not load grammar for {}", spec.name);
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        eprintln!("warning: failed to parse {}", path.display());
        return Vec::new();
    };

    let capture_names = query.capture_names();
    let mut findings = Vec::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source);
    while let Some(m) = matches.next() {
        for capture in m.captures {
            let name = capture_names[capture.index as usize];
            if name.starts_with('_') {
                continue;
            }
            let node = capture.node;
            let start = node.start_position();
            let end = node.end_position();
            findings.push(Match {
                file: path.to_path_buf(),
                capture: name.to_string(),
                line: start.row + 1,
                column: start.column + 1,
                end_line: end.row + 1,
                end_column: end.column + 1,
                text: node.utf8_text(source).unwrap_or_default().to_string(),
                snippet: snippet(&source[node.start_byte() - start.column..]),
            });
        }
    }
    findings
}

/// `--grep`: a plain line-by-line regex search over every text file under
/// `paths`, whatever its extension -- no grammar involved, so it also
/// covers files no registered language parses. Binary files are skipped.
pub fn grep(
    paths: &[PathBuf],
    regex: &Regex,
    opts: &ScanOptions,
) -> Result<(Vec<Match>, ScanStats)> {
    if paths.is_empty() {
        return Ok((Vec::new(), ScanStats::default()));
    }

    let files = walk_files_lenient(paths, opts);
    let per_file: Vec<Vec<Match>> = files
        .par_iter()
        .map(|path| match fs::read(path) {
            Ok(source) => grep_source(path, &source, regex),
            Err(err) => {
                eprintln!("warning: skipping {}: {err}", path.display());
                Vec::new()
            }
        })
        .collect();

    let mut matches: Vec<Match> = per_file.into_iter().flatten().collect();
    matches.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.line.cmp(&b.line))
            .then(a.column.cmp(&b.column))
    });

    let stats = ScanStats {
        files_scanned: files.len(),
        ..ScanStats::default()
    };
    Ok((matches, stats))
}

/// Every match of `regex` in `source`, one line at a time (like ripgrep
/// without `--multiline`). Reported with the capture name `grep`. Empty for
/// binary content (a NUL byte in the first 8 KiB, ripgrep's heuristic).
pub(crate) fn grep_source(path: &Path, source: &[u8], regex: &Regex) -> Vec<Match> {
    if source[..source.len().min(8192)].contains(&0) {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (row, line) in source.split(|&b| b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        for m in regex.find_iter(line) {
            if m.is_empty() {
                continue;
            }
            matches.push(Match {
                file: path.to_path_buf(),
                capture: "grep".to_string(),
                line: row + 1,
                column: m.start() + 1,
                end_line: row + 1,
                end_column: m.end() + 1,
                text: String::from_utf8_lossy(m.as_bytes()).into_owned(),
                snippet: snippet(line),
            });
        }
    }
    matches
}

/// Findings for one file after config scoping and suppressions, plus how
/// many findings suppression comments dropped. `Err` if it can't be read.
/// `path` already has a language with rules ([`scan`] filters for it).
fn scan_file(
    parser: &mut Parser,
    path: &Path,
    ruleset: &Ruleset,
    config: &Config,
    catalog: &Catalog,
) -> std::io::Result<(Vec<Finding>, usize)> {
    let Some(spec) = registry::for_path(path) else {
        return Ok((Vec::new(), 0));
    };
    let source = fs::read(path)?;
    Ok(scan_source(
        parser, path, spec, &source, ruleset, config, catalog,
    ))
}

/// [`scan_file`] on bytes already in memory, for a language already
/// resolved from the path. `path` is what config scoping and suppressions
/// see, and what each finding reports.
pub(crate) fn scan_source(
    parser: &mut Parser,
    path: &Path,
    spec: &'static LangSpec,
    source: &[u8],
    ruleset: &Ruleset,
    config: &Config,
    catalog: &Catalog,
) -> (Vec<Finding>, usize) {
    let Some(lang_rules) = ruleset.language(spec.name) else {
        return (Vec::new(), 0);
    };

    if parser.set_language(&spec.language()).is_err() {
        eprintln!("error: could not load grammar for {}", spec.name);
        return (Vec::new(), 0);
    }
    let Some(tree) = parser.parse(source, None) else {
        eprintln!("warning: failed to parse {}", path.display());
        return (Vec::new(), 0);
    };
    let root = tree.root_node();

    let mut findings = Vec::new();
    let mut cursor = QueryCursor::new();
    for cq in &lang_rules.queries {
        let mut matches = cursor.matches(&cq.query, root, source);
        while let Some(m) = matches.next() {
            // The one non-helper capture is the finding.
            let Some(capture) = m.captures.iter().find(|c| !cq.is_helper(c.index)) else {
                continue;
            };
            let node = capture.node;
            let meta = cq.pattern_meta(m.pattern_index);
            let start = node.start_position();
            let end = node.end_position();
            findings.push(Finding {
                file: path.to_path_buf(),
                language: spec.name,
                rule_id: cq.capture_name(capture.index).to_string(),
                severity: meta.severity,
                description: meta.description.clone(),
                category: meta.category.clone(),
                line: start.row + 1,
                column: start.column + 1,
                end_line: end.row + 1,
                end_column: end.column + 1,
                query_file: cq.source_path.clone(),
                snippet: snippet(&source[node.start_byte() - start.column..]),
            });
        }
    }
    // A pattern matches once per way its inner nodes fit (a block with two
    // `ingress` children matches twice), all captured on the same outer node:
    // that is one finding.
    let span = |f: &Finding| (f.line, f.column, f.end_line, f.end_column);
    findings.sort_by(|a, b| {
        span(a)
            .cmp(&span(b))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
    findings.dedup_by(|a, b| span(a) == span(b) && a.rule_id == b.rule_id);

    config.apply(path, &mut findings);
    let suppressed = Suppressions::collect(path, &tree, source, catalog).apply(&mut findings);
    (findings, suppressed)
}

/// The snippet for the line that `line` starts with (it may run on past the
/// line's end): trailing whitespace trimmed, cut to [`MAX_SNIPPET`] bytes.
/// Looks at no more than that, however long the line is.
fn snippet(line: &[u8]) -> String {
    let window = &line[..line.len().min(MAX_SNIPPET + 1)];
    let end = window.iter().position(|&b| b == b'\n');
    if end.is_none() && window.len() > MAX_SNIPPET {
        // Cut on a character boundary, not inside a multi-byte character.
        let mut cut = MAX_SNIPPET;
        while cut > 0 && window[cut] & 0xC0 == 0x80 {
            cut -= 1;
        }
        return format!("{}…", String::from_utf8_lossy(&window[..cut]));
    }
    String::from_utf8_lossy(&window[..end.unwrap_or(window.len())])
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_is_the_first_line_cut_at_the_cap() {
        assert_eq!(snippet(b"  x = 1  \r\ny = 2\n"), "  x = 1");
        assert_eq!(snippet(b"last line"), "last line");
        let exact = "a".repeat(MAX_SNIPPET);
        assert_eq!(snippet(format!("{exact}\nnext").as_bytes()), exact);
        assert_eq!(snippet(exact.as_bytes()), exact);
        // `é` is two bytes and straddles the cap: it is dropped whole.
        let long = format!("{}é{}", "a".repeat(MAX_SNIPPET - 1), "b".repeat(1000));
        assert_eq!(
            snippet(long.as_bytes()),
            format!("{}…", "a".repeat(MAX_SNIPPET - 1))
        );
    }
}
