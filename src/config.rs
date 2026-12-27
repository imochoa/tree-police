//! Path-scoped rule configuration (`.tree-police/config.toml`).
//!
//! Every rule runs on every file of its language unless a config says
//! otherwise. Two top-level keys apply everywhere:
//!
//! - `exclude` lists globs of files that are never scanned at all (vendored or
//!   archived code); they're skipped before parsing.
//! - `disable` lists rule [`Selector`]s that never report anything.
//!
//! Then two kinds of entries, both keyed by rule selectors:
//!
//! - `[[scope]]` restricts *where* the selected rules run: `paths` (if set)
//!   is an allowlist, `exclude` a denylist. A finding survives only if every
//!   scope that selects its rule admits its file.
//! - `[[override]]` changes the selected rules' severity for the files it
//!   matches (same `paths`/`exclude` semantics, but no restriction). The last
//!   matching override wins.
//!
//! Language filtering is implicit: a rule only ever runs on files of its own
//! language, so globs never need an extension (`src/**` is enough).
//!
//! Globs are matched against the file's path relative to the config's root:
//! the directory *containing* the rules dir for the default
//! `<rules-dir>/config.toml` (i.e. the repo root for `.tree-police/`), or the
//! config file's own directory for an explicit `--config FILE`.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Deserialize;

use crate::rules::Ruleset;
use crate::scan::Finding;
use crate::severity::Severity;

/// What a config entry or suppression comment applies to: a rule ID
/// (`forbidden_print`), a category (`category:security`), or a query file
/// by name (`file:no-foo-py.scm`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Rule(String),
    Category(String),
    File(String),
}

impl Selector {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let sel = if let Some(c) = s.strip_prefix("category:") {
            Selector::Category(c.trim().to_string())
        } else if let Some(f) = s.strip_prefix("file:") {
            Selector::File(f.trim().to_string())
        } else {
            Selector::Rule(s.to_string())
        };
        match &sel {
            Selector::Rule(v) | Selector::Category(v) | Selector::File(v) if v.is_empty() => {
                bail!("empty rule selector {s:?}")
            }
            _ => Ok(sel),
        }
    }

    pub fn matches(&self, finding: &Finding) -> bool {
        match self {
            Selector::Rule(id) => finding.rule_id == *id,
            Selector::Category(c) => finding.category.as_deref() == Some(c.as_str()),
            Selector::File(name) => file_name(&finding.query_file) == name,
        }
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Selector::Rule(id) => f.write_str(id),
            Selector::Category(c) => write!(f, "category:{c}"),
            Selector::File(name) => write!(f, "file:{name}"),
        }
    }
}

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}

/// Every rule ID, category, and query file name a [`Ruleset`] defines, for
/// validating selectors so a typo fails loudly instead of matching nothing.
#[derive(Debug, Default)]
pub struct Catalog {
    rules: BTreeSet<String>,
    categories: BTreeSet<String>,
    files: BTreeSet<String>,
}

impl Catalog {
    pub fn from_ruleset(ruleset: &Ruleset) -> Self {
        let mut catalog = Catalog::default();
        for lang in ruleset.languages() {
            for cq in &lang.queries {
                catalog.files.insert(file_name(&cq.source_path).to_string());
                catalog.rules.extend(
                    cq.query
                        .capture_names()
                        .iter()
                        .filter(|n| !n.starts_with('_'))
                        .map(|n| n.to_string()),
                );
                catalog
                    .categories
                    .extend(cq.patterns().iter().filter_map(|p| p.category.clone()));
            }
        }
        catalog
    }

    /// `Err` with a human-readable reason if `sel` names nothing known.
    pub fn check(&self, sel: &Selector) -> Result<()> {
        let (known, kind) = match sel {
            Selector::Rule(v) => (self.rules.contains(v), "rule ID"),
            Selector::Category(v) => (self.categories.contains(v), "category"),
            Selector::File(v) => (self.files.contains(v), "query file"),
        };
        if known {
            Ok(())
        } else {
            Err(anyhow!(
                "unknown {kind} {:?} (see --list-rules)",
                sel.to_string()
            ))
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    disable: Vec<String>,
    #[serde(default)]
    scope: Vec<RawEntry>,
    #[serde(default, rename = "override")]
    overrides: Vec<RawEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    rules: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    severity: Option<String>,
}

/// A `paths`/`exclude` pair plus the rules it applies to.
#[derive(Debug)]
struct Entry {
    selectors: Vec<Selector>,
    paths: Option<GlobSet>,
    exclude: Option<GlobSet>,
}

impl Entry {
    fn selects(&self, finding: &Finding) -> bool {
        self.selectors.iter().any(|s| s.matches(finding))
    }

    /// Whether `rel` (a root-relative path, or `None` for a file outside the
    /// root) is inside `paths` (if any) and not in `exclude`.
    fn admits(&self, rel: Option<&Path>) -> bool {
        let Some(rel) = rel else {
            // Outside the root no glob can match: only a `paths` allowlist
            // can reject it.
            return self.paths.is_none();
        };
        self.paths.as_ref().is_none_or(|set| set.is_match(rel))
            && !self.exclude.as_ref().is_some_and(|set| set.is_match(rel))
    }
}

/// A parsed, validated config. [`Config::default`] is the empty config
/// (every rule runs everywhere at its declared severity).
#[derive(Debug, Default)]
pub struct Config {
    root: PathBuf,
    exclude: Option<GlobSet>,
    disabled: Vec<Selector>,
    scopes: Vec<Entry>,
    overrides: Vec<(Entry, Severity)>,
}

impl Config {
    /// Load the default `<rules_dir>/config.toml` (root = `rules_dir`'s
    /// parent), or an empty config if it doesn't exist.
    pub fn load_default(rules_dir: &Path, catalog: &Catalog) -> Result<Self> {
        let path = rules_dir.join("config.toml");
        if !path.is_file() {
            return Ok(Config::default());
        }
        let rules_dir = absolute_normalized(rules_dir)?;
        let root = rules_dir.parent().unwrap_or(&rules_dir).to_path_buf();
        Self::load(&path, root, catalog)
    }

    /// Load an explicit config file (root = its directory). Missing is an
    /// error: it was asked for by name.
    pub fn load_explicit(path: &Path, catalog: &Catalog) -> Result<Self> {
        let abs = absolute_normalized(path)?;
        let root = abs.parent().unwrap_or(&abs).to_path_buf();
        Self::load(path, root, catalog)
    }

    fn load(path: &Path, root: PathBuf, catalog: &Catalog) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("could not read config {}", path.display()))?;
        Self::parse(&text, root, catalog)
            .with_context(|| format!("invalid config {}", path.display()))
    }

    pub fn parse(text: &str, root: PathBuf, catalog: &Catalog) -> Result<Self> {
        let raw: RawConfig = toml::from_str(text)?;
        let mut config = Config {
            root,
            exclude: glob_set(&raw.exclude).context("`exclude`")?,
            disabled: parse_selectors(&raw.disable, catalog).context("`disable`")?,
            ..Config::default()
        };
        for (i, raw) in raw.scope.into_iter().enumerate() {
            let ctx = || format!("[[scope]] #{}", i + 1);
            if raw.severity.is_some() {
                return Err(anyhow!("`severity` belongs in an [[override]] entry"))
                    .with_context(ctx);
            }
            let entry = build_entry(raw, catalog).with_context(ctx)?;
            if entry.paths.is_none() && entry.exclude.is_none() {
                return Err(anyhow!("needs `paths` and/or `exclude`")).with_context(ctx);
            }
            config.scopes.push(entry);
        }
        for (i, mut raw) in raw.overrides.into_iter().enumerate() {
            let ctx = || format!("[[override]] #{}", i + 1);
            let severity = raw
                .severity
                .take()
                .ok_or_else(|| anyhow!("missing `severity`"))
                .with_context(ctx)?
                .parse::<Severity>()
                .map_err(|e| anyhow!(e))
                .with_context(ctx)?;
            let entry = build_entry(raw, catalog).with_context(ctx)?;
            config.overrides.push((entry, severity));
        }
        Ok(config)
    }

    /// Whether the top-level `exclude` globs cover `path`. Files outside the
    /// config root are never excluded.
    pub fn excludes(&self, path: &Path) -> bool {
        self.exclude
            .as_ref()
            .is_some_and(|set| self.relative(path).is_some_and(|rel| set.is_match(rel)))
    }

    /// The top-level `exclude` globs as a standalone matcher that prunes
    /// whole directories during the walk (see [`ExcludeDirs`]), or `None`
    /// without any.
    pub fn exclude_dirs(&self) -> Option<ExcludeDirs> {
        self.exclude.as_ref().map(|set| ExcludeDirs {
            root: self.root.clone(),
            set: set.clone(),
        })
    }

    /// Apply `disable`, scopes and overrides to one file's findings in place.
    pub fn apply(&self, path: &Path, findings: &mut Vec<Finding>) {
        if !self.disabled.is_empty() {
            findings.retain(|f| !self.disabled.iter().any(|sel| sel.matches(f)));
        }
        if self.scopes.is_empty() && self.overrides.is_empty() {
            return;
        }
        let rel = self.relative(path);
        let rel = rel.as_deref();
        findings.retain(|f| {
            self.scopes
                .iter()
                .all(|scope| !scope.selects(f) || scope.admits(rel))
        });
        for f in findings.iter_mut() {
            if let Some((_, severity)) = self
                .overrides
                .iter()
                .rev()
                .find(|(entry, _)| entry.selects(f) && entry.admits(rel))
            {
                f.severity = *severity;
            }
        }
    }

    fn relative(&self, path: &Path) -> Option<PathBuf> {
        let abs = absolute_normalized(path).ok()?;
        abs.strip_prefix(&self.root).ok().map(Path::to_path_buf)
    }
}

/// Owned copy of the top-level `exclude` globs, for the walker's
/// `filter_entry` (which needs `'static` data), so excluded directories are
/// never descended into -- an unreadable directory under an excluded path
/// must not fail the scan.
#[derive(Debug, Clone)]
pub struct ExcludeDirs {
    root: PathBuf,
    set: GlobSet,
}

impl ExcludeDirs {
    /// Whether every file under directory `dir` is excluded. Probed with a
    /// child and a grandchild whose names (a long run of NUL bytes) no real
    /// path can contain, so a file glob like `*.py`, `src/?` or `src/???`
    /// never prunes a directory, while `vendor/`, `archive/**`, `**/gen/**` do.
    // shortcut: a probe can't tell "every name" from "every name but a few",
    // so a negated class (`src/[!a]*`) prunes `src` whole; match such globs
    // against the directory's real entries if anyone writes one.
    pub fn covers_dir(&self, dir: &Path) -> bool {
        let Some(rel) = absolute_normalized(dir)
            .ok()
            .and_then(|abs| abs.strip_prefix(&self.root).ok().map(Path::to_path_buf))
        else {
            return false;
        };
        let probe = "\0".repeat(64);
        let child = rel.join(&probe);
        self.set.is_match(&child) && self.set.is_match(child.join(&probe))
    }
}

/// `path` made absolute with `.` and `..` resolved lexically, without
/// touching the filesystem, so `src/../vendor/a.py` matches `vendor/**`.
/// Use it for both sides of a comparison: a root built with plain
/// `std::path::absolute` keeps its `..` and never prefixes a normalized path.
pub fn absolute_normalized(path: &Path) -> std::io::Result<PathBuf> {
    let mut out = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn build_entry(raw: RawEntry, catalog: &Catalog) -> Result<Entry> {
    if raw.rules.is_empty() {
        bail!("`rules` must not be empty");
    }
    Ok(Entry {
        selectors: parse_selectors(&raw.rules, catalog)?,
        paths: glob_set(&raw.paths)?,
        exclude: glob_set(&raw.exclude)?,
    })
}

fn parse_selectors(raw: &[String], catalog: &Catalog) -> Result<Vec<Selector>> {
    raw.iter()
        .map(|s| {
            let sel = Selector::parse(s)?;
            catalog.check(&sel)?;
            Ok(sel)
        })
        .collect()
}

fn glob_set(patterns: &[String]) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        let p = p.trim_start_matches("./");
        builder.add(Glob::new(p).with_context(|| format!("invalid glob {p:?}"))?);
        // `dir/` and `dir` both mean "everything under dir" too, like
        // .gitignore; a bare file glob simply never matches as a dir prefix.
        let dir = p.trim_end_matches('/');
        if !dir.contains("**") {
            builder.add(Glob::new(&format!("{dir}/**"))?);
        }
    }
    Ok(Some(builder.build()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(file: &str, rule: &str, category: Option<&str>) -> Finding {
        Finding {
            file: PathBuf::from(file),
            language: "python",
            rule_id: rule.to_string(),
            severity: Severity::Warning,
            description: None,
            category: category.map(str::to_string),
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 2,
            query_file: "rules-py.scm".to_string(),
            snippet: String::new(),
        }
    }

    fn catalog() -> Catalog {
        Catalog::from_ruleset(&crate::rules::load().unwrap())
    }

    fn config(text: &str) -> Config {
        Config::parse(text, PathBuf::from("/repo"), &catalog()).unwrap()
    }

    fn surviving(config: &Config, file: &str, f: Finding) -> Option<Severity> {
        let mut v = vec![f];
        config.apply(Path::new(file), &mut v);
        v.pop().map(|f| f.severity)
    }

    #[test]
    fn scope_paths_is_an_allowlist() {
        let c = config(
            r#"
            [[scope]]
            rules = ["category:security"]
            paths = ["src/workflows"]
            "#,
        );
        let f = || finding("x", "eval_exec_usage", Some("security"));
        assert!(surviving(&c, "/repo/src/workflows/a.py", f()).is_some());
        assert!(surviving(&c, "/repo/src/other/a.py", f()).is_none());
        assert!(surviving(&c, "/elsewhere/a.py", f()).is_none());
        // Unselected rules are untouched.
        let other = finding("x", "forbidden_print", Some("forbidden"));
        assert!(surviving(&c, "/repo/src/other/a.py", other).is_some());
    }

    #[test]
    fn scope_exclude_is_a_denylist() {
        let c = config(
            r#"
            [[scope]]
            rules = ["forbidden_print"]
            exclude = ["tests/**", "scripts/"]
            "#,
        );
        let f = || finding("x", "forbidden_print", None);
        assert!(surviving(&c, "/repo/tests/unit/test_a.py", f()).is_none());
        assert!(surviving(&c, "/repo/scripts/run.py", f()).is_none());
        assert!(surviving(&c, "/repo/src/a.py", f()).is_some());
        assert!(surviving(&c, "/elsewhere/a.py", f()).is_some());
    }

    #[test]
    fn last_matching_override_wins() {
        let c = config(
            r#"
            [[override]]
            rules = ["forbidden_print"]
            severity = "error"

            [[override]]
            rules = ["forbidden_print"]
            paths = ["legacy/**"]
            severity = "log"
            "#,
        );
        let f = || finding("x", "forbidden_print", None);
        assert_eq!(surviving(&c, "/repo/legacy/a.py", f()), Some(Severity::Log));
        assert_eq!(surviving(&c, "/repo/src/a.py", f()), Some(Severity::Error));
    }

    #[test]
    fn disable_drops_selected_rules_everywhere() {
        let c = config(
            r#"
            disable = ["forbidden_print", "category:security"]
            "#,
        );
        assert!(surviving(&c, "/repo/a.py", finding("x", "forbidden_print", None)).is_none());
        let eval = finding("x", "eval_exec_usage", Some("security"));
        assert!(surviving(&c, "/repo/a.py", eval).is_none());
        let todo = finding("x", "todo", Some("forbidden"));
        assert!(surviving(&c, "/elsewhere/a.py", todo).is_some());
    }

    #[test]
    fn exclude_dirs_prunes_only_fully_excluded_directories() {
        let c = config(
            r#"exclude = ["vendor/", "archive/**", "**/gen/**", "**/*.gen.py", "src/?", "src/???"]"#,
        );
        let dirs = c.exclude_dirs().unwrap();
        assert!(dirs.covers_dir(Path::new("/repo/vendor")));
        assert!(dirs.covers_dir(Path::new("/repo/vendor/lib")));
        assert!(dirs.covers_dir(Path::new("/repo/archive")));
        assert!(dirs.covers_dir(Path::new("/repo/a/gen")));
        assert!(!dirs.covers_dir(Path::new("/repo")));
        assert!(!dirs.covers_dir(Path::new("/repo/src")));
        // A directory named like an excluded file keeps its other files.
        assert!(!dirs.covers_dir(Path::new("/repo/models.gen.py")));
        assert!(!dirs.covers_dir(Path::new("/elsewhere/vendor")));
    }

    #[test]
    fn top_level_exclude_matches_root_relative_paths() {
        let c = config(r#"exclude = ["vendor/", "archive/**", "*.gen.py"]"#);
        assert!(c.excludes(Path::new("/repo/vendor/lib/a.py")));
        assert!(c.excludes(Path::new("/repo/archive/old/main.tf")));
        assert!(c.excludes(Path::new("/repo/models.gen.py")));
        assert!(!c.excludes(Path::new("/repo/src/a.py")));
        assert!(!c.excludes(Path::new("/elsewhere/vendor/a.py")));
        assert!(!Config::default().excludes(Path::new("/repo/vendor/a.py")));
    }

    #[test]
    fn globs_match_paths_with_dot_dot_components() {
        let c = config(
            r#"
            exclude = ["vendor/"]

            [[scope]]
            rules = ["forbidden_print"]
            paths = ["src/**"]
            "#,
        );
        assert!(c.excludes(Path::new("/repo/src/../vendor/a.py")));
        assert!(c.excludes(Path::new("/repo/./vendor/a.py")));
        let f = || finding("x", "forbidden_print", None);
        assert!(surviving(&c, "/repo/src/../lib/a.py", f()).is_none());
        assert!(surviving(&c, "/repo/lib/../src/a.py", f()).is_some());
    }

    #[test]
    fn rejects_unknown_selectors_and_misplaced_keys() {
        let cat = catalog();
        let root = || PathBuf::from("/repo");
        for bad in [
            "[[scope]]\nrules = [\"no_such_rule\"]\npaths = [\"a\"]",
            "[[scope]]\nrules = [\"category:nope\"]\npaths = [\"a\"]",
            "[[scope]]\nrules = [\"forbidden_print\"]",
            "[[scope]]\nrules = [\"forbidden_print\"]\npaths = [\"a\"]\nseverity = \"log\"",
            "[[override]]\nrules = [\"forbidden_print\"]",
            "[[override]]\nrules = [\"forbidden_print\"]\nseverity = \"loud\"",
            "[[scop]]\nrules = [\"forbidden_print\"]",
            "disable = [\"no_such_rule\"]",
            "exclude = [\"[\"]",
        ] {
            assert!(Config::parse(bad, root(), &cat).is_err(), "accepted: {bad}");
        }
    }
}
