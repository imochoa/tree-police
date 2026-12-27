//! Baseline files: record today's findings so only new ones are reported.
//!
//! A baseline is JSON listing `(file, rule_id, snippet, count)` entries. A
//! finding is "baselined" (dropped) if an entry with the same file, rule and
//! trimmed source line (its first [`KEY_BYTES`] bytes) still has count left;
//! each finding consumes one. Line
//! numbers are deliberately not part of the key, so editing code above a
//! known finding doesn't resurface it, while a second copy of the same bad
//! line does show up.
//!
//! Paths are stored relative to the baseline's root (the same root the config
//! uses: the directory containing `.tree-police/` for the default
//! `<rules-dir>/baseline.json`, or an explicit file's own directory), so the
//! file is stable whatever directory the scan runs from.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::absolute_normalized;
use crate::scan::Finding;

const VERSION: u32 = 1;

/// How much of a trimmed source line identifies a finding. Snippets are cut
/// at `scan::MAX_SNIPPET` bytes before the indentation is trimmed off, so the
/// key has to be shorter than that; it also keeps entries written before the
/// cut (whole lines) matching.
const KEY_BYTES: usize = 200;

fn snippet_key(snippet: &str) -> String {
    let snippet = snippet.trim();
    let mut end = snippet.len().min(KEY_BYTES);
    while !snippet.is_char_boundary(end) {
        end -= 1;
    }
    snippet[..end].to_string()
}

#[derive(Debug, Serialize, Deserialize)]
struct File {
    version: u32,
    findings: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
struct Entry {
    file: String,
    rule_id: String,
    snippet: String,
    count: usize,
}

type Key = (String, String, String);

/// A loaded baseline, keyed for matching.
#[derive(Debug)]
pub struct Baseline {
    path: PathBuf,
    root: PathBuf,
    counts: HashMap<Key, usize>,
}

impl Baseline {
    /// An empty baseline that will be written to `path`, with paths relative
    /// to `root`.
    pub fn empty(path: PathBuf, root: PathBuf) -> Self {
        Baseline {
            path,
            root,
            counts: HashMap::new(),
        }
    }

    /// Read `path`; missing is an error (callers decide whether it's optional).
    pub fn load(path: PathBuf, root: PathBuf) -> Result<Self> {
        let text = fs::read_to_string(&path)
            .with_context(|| format!("could not read baseline {}", path.display()))?;
        let file: File = serde_json::from_str(&text)
            .with_context(|| format!("invalid baseline {}", path.display()))?;
        if file.version != VERSION {
            bail!(
                "baseline {} has version {}, expected {VERSION}",
                path.display(),
                file.version
            );
        }
        let mut counts = HashMap::new();
        for e in file.findings {
            *counts
                .entry((e.file, e.rule_id, snippet_key(&e.snippet)))
                .or_insert(0) += e.count;
        }
        Ok(Baseline { path, root, counts })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Drop baselined findings in place; returns how many were dropped.
    pub fn apply(&self, findings: &mut Vec<Finding>) -> usize {
        let mut left = self.counts.clone();
        let before = findings.len();
        findings.retain(|f| match left.get_mut(&self.key(f)) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        });
        before - findings.len()
    }

    /// Replace the entries for every file in `scanned` with `findings`,
    /// keeping entries for files this run didn't scan, and write the result.
    /// That makes a partial run (e.g. pre-commit's changed files) safe.
    /// Entries for files that no longer exist are dropped, so a deleted or
    /// renamed file's entries can't hide findings in a later file of that name.
    /// Returns the total number of baselined findings written.
    pub fn update(mut self, scanned: &[PathBuf], findings: &[Finding]) -> Result<usize> {
        let scanned: HashSet<String> = scanned.iter().map(|p| self.rel(p)).collect();
        let root = &self.root;
        self.counts
            .retain(|(file, _, _), _| !scanned.contains(file) && root.join(file).exists());
        for f in findings {
            *self.counts.entry(self.key(f)).or_insert(0) += 1;
        }

        let sorted: BTreeMap<&Key, usize> = self.counts.iter().map(|(k, v)| (k, *v)).collect();
        let entries: Vec<Entry> = sorted
            .into_iter()
            .map(|((file, rule_id, snippet), count)| Entry {
                file: file.clone(),
                rule_id: rule_id.clone(),
                snippet: snippet.clone(),
                count,
            })
            .collect();
        let total = entries.iter().map(|e| e.count).sum();
        let file = File {
            version: VERSION,
            findings: entries,
        };
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut text = serde_json::to_string_pretty(&file)?;
        text.push('\n');
        // Write a sibling file and rename it over the baseline: a run killed
        // halfway must not leave a truncated baseline behind.
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        fs::write(&tmp, text)
            .and_then(|()| fs::rename(&tmp, &self.path))
            .with_context(|| format!("could not write baseline {}", self.path.display()))?;
        Ok(total)
    }

    fn key(&self, f: &Finding) -> Key {
        (
            self.rel(&f.file),
            f.rule_id.clone(),
            snippet_key(&f.snippet),
        )
    }

    /// Root-relative path with `/` separators; files outside the root keep
    /// their absolute path.
    fn rel(&self, path: &Path) -> String {
        let abs = absolute_normalized(path).unwrap_or_else(|_| path.to_path_buf());
        let Ok(rel) = abs.strip_prefix(&self.root) else {
            return abs.to_string_lossy().into_owned();
        };
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::severity::Severity;

    fn finding(file: &str, line: usize, snippet: &str) -> Finding {
        Finding {
            file: PathBuf::from(file),
            language: "python",
            rule_id: "forbidden_print".to_string(),
            severity: Severity::Warning,
            description: None,
            category: None,
            line,
            column: 1,
            end_line: line,
            end_column: 2,
            query_file: "rules-py.scm".to_string(),
            snippet: snippet.to_string(),
        }
    }

    #[test]
    fn matches_by_content_not_line_and_counts_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let path = root.join("baseline.json");
        let a = root.join("a.py");
        let b = root.join("b.py");
        fs::write(&a, "").unwrap();
        fs::write(&b, "").unwrap();
        let a = a.to_str().unwrap();
        let b = b.to_str().unwrap();

        let known = vec![finding(a, 1, "print(1)"), finding(b, 3, "  print(2)")];
        let total = Baseline::empty(path.clone(), root.clone())
            .update(&[PathBuf::from(a), PathBuf::from(b)], &known)
            .unwrap();
        assert_eq!(total, 2);

        let baseline = Baseline::load(path.clone(), root.clone()).unwrap();
        // Moved down two lines, plus a second copy of the same line, plus a
        // new one.
        let mut now = vec![
            finding(a, 3, "print(1)"),
            finding(a, 4, "print(1)"),
            finding(b, 3, "print(2)"),
            finding(b, 9, "print(3)"),
        ];
        assert_eq!(baseline.apply(&mut now), 2);
        let left: Vec<_> = now.iter().map(|f| (f.line, f.snippet.as_str())).collect();
        assert_eq!(left, vec![(4, "print(1)"), (9, "print(3)")]);

        // A partial update (only b.py scanned) keeps a.py's entry.
        let total = Baseline::load(path.clone(), root.clone())
            .unwrap()
            .update(&[PathBuf::from(b)], &[])
            .unwrap();
        assert_eq!(total, 1);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"file\": \"a.py\""), "{text}");
        assert!(!text.contains("b.py"), "{text}");

        // Once a.py is gone, any update drops its entry, scanned or not.
        fs::remove_file(a).unwrap();
        let total = Baseline::load(path.clone(), root.clone())
            .unwrap()
            .update(&[], &[])
            .unwrap();
        assert_eq!(total, 0);
    }

    #[test]
    fn long_lines_match_by_their_first_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let path = root.join("baseline.json");
        let a = root.join("a.py");
        fs::write(&a, "").unwrap();
        let a = a.to_str().unwrap();

        // An entry written when snippets were whole lines...
        let line = format!("print({})", "é".repeat(1000));
        Baseline::empty(path.clone(), root.clone())
            .update(&[PathBuf::from(a)], &[finding(a, 1, &line)])
            .unwrap();
        assert!(!root.join("baseline.json.tmp").exists());
        // ...still hides the finding now that its snippet is indented and cut.
        let cut = format!("    print({}…", "é".repeat(150));
        let mut now = vec![finding(a, 1, &cut), finding(a, 2, "print(2)")];
        assert_eq!(Baseline::load(path, root).unwrap().apply(&mut now), 1);
        assert_eq!(now[0].snippet, "print(2)");
    }

    #[test]
    fn keys_resolve_dot_dot_components() {
        let root = PathBuf::from("/repo");
        let baseline = Baseline::empty(root.join("baseline.json"), root);
        assert_eq!(baseline.rel(Path::new("/repo/src/a.py")), "src/a.py");
        assert_eq!(baseline.rel(Path::new("/repo/lib/../src/a.py")), "src/a.py");
        assert_eq!(baseline.rel(Path::new("/repo/./src/a.py")), "src/a.py");
        // Outside the root: the plain absolute path, not `//elsewhere/a.py`.
        assert_eq!(
            baseline.rel(Path::new("/elsewhere/a.py")),
            "/elsewhere/a.py"
        );
    }
}
