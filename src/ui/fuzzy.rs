//! Fuzzy matching and the workspace file index behind the `@file` picker.

use ignore::WalkBuilder;
use std::path::Path;
use std::time::{Duration, Instant};

const MAX_INDEXED_FILES: usize = 30_000;
const INDEX_MAX_AGE: Duration = Duration::from_secs(3);

/// Scores how well `query` matches a path, higher is better. Both must be lowercase.
pub fn fuzzy_score(query: &str, path: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let len = path.len() as i64;
    let basename = path.rsplit('/').next().unwrap_or(path);
    if basename == query {
        return Some(10_000);
    }
    if basename.starts_with(query) {
        return Some(8_000 - basename.len() as i64);
    }
    if let Some(pos) = basename.find(query) {
        return Some(6_000 - pos as i64 * 10 - len);
    }
    if let Some(pos) = path.find(query) {
        return Some(4_000 - pos as i64 * 5 - len);
    }

    // Subsequence match with bonuses for consecutive characters and word starts
    let mut wanted = query.chars().peekable();
    let mut score = 0i64;
    let mut previous = None;
    let mut previous_matched = false;
    for ch in path.chars() {
        let matched = wanted.next_if_eq(&ch).is_some();
        if matched {
            score += 20;
            if previous_matched {
                score += 25;
            }
            if matches!(previous, None | Some('/' | '_' | '-' | '.')) {
                score += 30;
            }
        }
        previous = Some(ch);
        previous_matched = matched;
    }
    wanted.peek().is_none().then_some(score - len)
}

/// Ranks candidates for a query. Exact, prefix, word-prefix and substring matches come first;
/// loose subsequence matches are used only when nothing matches better.
pub fn rank_candidates<S: AsRef<str>>(query: &str, candidates: &[S]) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return (0..candidates.len()).collect();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut scored: Vec<(u8, i64, usize)> = Vec::new();
    for (i, c) in candidates.iter().enumerate() {
        let cl = c.as_ref().to_lowercase();
        let tier = if cl == q {
            Some((0, 0))
        } else if cl.starts_with(&q) {
            Some((1, cl.len() as i64))
        } else if let Some(pos) = cl
            .match_indices(|ch: char| !ch.is_alphanumeric())
            .map(|(p, sep)| p + sep.len())
            .find(|&p| cl[p..].starts_with(&q))
        {
            Some((2, pos as i64))
        } else if let Some(pos) = cl.find(&q) {
            Some((3, pos as i64))
        } else if words.len() > 1 && words.iter().all(|w| cl.contains(w)) {
            Some((3, cl.len() as i64))
        } else {
            fuzzy_score(&q, &cl).map(|s| (4, -s))
        };
        if let Some((t, k)) = tier {
            scored.push((t, k, i));
        }
    }
    let has_strong = scored.iter().any(|(t, _, _)| *t < 4);
    if has_strong {
        scored.retain(|(t, _, _)| *t < 4);
    }
    scored.sort();
    scored.into_iter().map(|(_, _, i)| i).collect()
}

/// The files of the workspace at one point in time.
pub struct FileIndex {
    /// Sorted paths relative to the workspace, each with its lowercase form for matching.
    files: Vec<(String, String)>,
    created_at: Instant,
}

impl FileIndex {
    pub fn new(mut paths: Vec<String>) -> Self {
        paths.sort_unstable();
        Self {
            files: paths
                .into_iter()
                .map(|path| {
                    let lower = path.to_lowercase();
                    (path, lower)
                })
                .collect(),
            created_at: Instant::now(),
        }
    }

    pub fn scan(cwd: &Path) -> Self {
        Self::new(scan_workspace_files(cwd, MAX_INDEXED_FILES))
    }

    /// Whether files may have come or gone since the scan.
    pub fn is_stale(&self) -> bool {
        self.created_at.elapsed() > INDEX_MAX_AGE
    }

    #[cfg(test)]
    pub fn expire(&mut self) {
        self.created_at -= INDEX_MAX_AGE;
    }

    pub fn contains(&self, path: &str) -> bool {
        self.files
            .binary_search_by(|(p, _)| p.as_str().cmp(path))
            .is_ok()
    }

    /// The best matches for `query`, best first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&str> {
        let query = query.to_lowercase();
        let mut scored: Vec<(i64, &str)> = self
            .files
            .iter()
            .filter_map(|(path, lower)| Some((fuzzy_score(&query, lower)?, path.as_str())))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
        scored.truncate(limit);
        scored.into_iter().map(|(_, path)| path).collect()
    }
}

fn scan_workspace_files(cwd: &Path, max_files: usize) -> Vec<String> {
    // Without a repository there is no .gitignore to name the build output.
    let in_repo = cwd.ancestors().any(|dir| dir.join(".git").exists());
    WalkBuilder::new(cwd)
        .hidden(false)
        .filter_entry(move |entry| {
            let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
            match entry.file_name().to_str() {
                Some(".git") => false,
                Some("node_modules") => !is_dir,
                Some("target" | "dist" | ".next" | ".idea" | "__pycache__") => in_repo || !is_dir,
                _ => true,
            }
        })
        .build()
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|ft| ft.is_file()))
        .filter_map(|entry| Some(entry.path().strip_prefix(cwd).ok()?.to_str()?.to_string()))
        .take(max_files)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, files: &[&str]) {
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
    }

    fn scan(root: &Path) -> Vec<String> {
        let mut files = scan_workspace_files(root, 100);
        files.sort();
        files
    }

    #[test]
    fn build_directories_are_hidden_only_when_no_gitignore_can_name_them() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            &["src/target/x.rs", "dist/a.js", "node_modules/m.js", "b.log"],
        );
        std::fs::write(dir.path().join(".gitignore"), "*.log\n").unwrap();
        assert_eq!(scan(dir.path()), [".gitignore", "b.log"]);

        std::fs::create_dir(dir.path().join(".git")).unwrap();
        assert_eq!(
            scan(dir.path()),
            [".gitignore", "dist/a.js", "src/target/x.rs"]
        );
        assert_eq!(scan(&dir.path().join("src")), ["target/x.rs"]);
    }

    #[test]
    fn search_ignores_case_and_ranks_the_basename_first() {
        let index = FileIndex::new(
            ["src/Main.rs", "main/other.txt", "docs/x.md"]
                .map(String::from)
                .to_vec(),
        );
        assert_eq!(index.search("MAIN", 10), ["src/Main.rs", "main/other.txt"]);
        assert_eq!(index.search("main", 1), ["src/Main.rs"]);
        assert_eq!(index.search("", 10).len(), 3);
        assert!(index.contains("docs/x.md") && !index.contains("docs/x"));
    }
}
