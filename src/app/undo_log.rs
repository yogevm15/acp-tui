//! What the agent did to files, so that undoing a turn can take it back.
//!
//! For every file and turn the log keeps the content before the first edit and the content the
//! agent left behind. A file is only restored while it still holds what the agent left, and only
//! if nobody else changed it between two edits of the agent.

use crate::acp::fs_handler::FileContent;
use crate::state::ToolDiffItem;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::Permissions;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Added and removed lines.
type LineCounts = (usize, usize);

struct FileEdit {
    before: FileContent,
    after: FileContent,
    lines: LineCounts,
}

impl FileEdit {
    /// Whether the file changed between this edit and one from `before` to `after`. The other one
    /// may also be this edit, or include it, because agents can report an edit in several ways.
    fn is_not_followed_by(&self, before: &FileContent, after: &FileContent) -> bool {
        *before != FileContent::Unknown
            && *before != self.after
            && *before != self.before
            && *after != self.after
    }
}

/// Contents from before a tool call that is still running.
#[derive(Default)]
struct WatchedTool {
    is_move: bool,
    files: BTreeMap<PathBuf, FileContent>,
}

#[derive(Default)]
pub struct UndoLog {
    /// Counts up with every user message and at the end of every turn, so that edits between two
    /// turns are kept apart from those of the turns.
    turn: u64,
    edits: BTreeMap<(u64, PathBuf), FileEdit>,
    /// By tool call id.
    watched: HashMap<String, WatchedTool>,
    /// Of the watched files, for restoring deleted ones.
    permissions: HashMap<PathBuf, Permissions>,
}

pub struct Reverted {
    pub restored: usize,
    /// Files that were left alone: changed since, or with an unknown original content.
    pub kept: Vec<PathBuf>,
}

impl UndoLog {
    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// Settles the tool calls that never reported an end and starts counting for the next turn.
    pub fn next_turn(&mut self) {
        let unfinished: Vec<String> = self.watched.keys().cloned().collect();
        for tool in unfinished {
            self.finish_tool(&tool, false, &[]);
        }
        self.turn += 1;
    }

    /// Remembers the current content of files that a running tool call is about to change.
    pub fn watch(&mut self, tool: &str, is_move: bool, paths: impl IntoIterator<Item = PathBuf>) {
        self.watched.entry(tool.to_string()).or_default().is_move = is_move;
        for path in paths {
            if self.watched[tool].files.contains_key(&path) {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                self.permissions.insert(path.clone(), meta.permissions());
            }
            // Another running tool call may have changed the file already.
            let before = self
                .watched
                .values()
                .find_map(|t| t.files.get(&path).cloned())
                .unwrap_or_else(|| FileContent::read(&path));
            let entry = self.watched.entry(tool.to_string()).or_default();
            entry.files.insert(path, before);
        }
    }

    /// Looks at the files of a tool call again right before it is allowed to run, because the user
    /// may have edited them while the permission request was open.
    pub fn refresh(&mut self, tool: &str) {
        let Some(mut entry) = self.watched.remove(tool) else {
            return;
        };
        for (path, before) in &mut entry.files {
            let now = FileContent::read(path);
            if now != *before {
                let shared = self.watched.values().any(|t| t.files.contains_key(path));
                // It could also have been the other tool call.
                *before = if shared { FileContent::Unknown } else { now };
            }
        }
        self.watched.insert(tool.to_string(), entry);
    }

    /// Records what a tool call changed, whether or not it claims to have succeeded.
    pub fn finish_tool(&mut self, tool: &str, completed: bool, diffs: &[(PathBuf, &ToolDiffItem)]) {
        let watched = self.watched.remove(tool).unwrap_or_default();
        let mut changed: BTreeMap<&Path, (FileContent, FileContent)> = BTreeMap::new();
        for (path, before) in &watched.files {
            let after = FileContent::read(path);
            if *before != after {
                changed.insert(path, (before.clone(), after));
            }
        }
        let source_known = changed.values().any(|(before, after)| {
            matches!(before, FileContent::Bytes(_)) && *after == FileContent::Missing
        });
        if watched.is_move && !source_known {
            // Deleting the new file would delete the only copy.
            for (before, _) in changed.values_mut() {
                if *before == FileContent::Missing {
                    *before = FileContent::Unknown;
                }
            }
        }
        if completed {
            // Edits that were made before the file could be looked at.
            for path in reported_paths(diffs) {
                if changed.contains_key(path) {
                    continue;
                }
                let after = FileContent::read(path);
                if !self.is_recorded(path, &after) {
                    let before = undo_diffs(&after, diffs, path);
                    changed.insert(path, (before, after));
                }
            }
        }
        for (path, (before, after)) in changed {
            self.record(path, before, after, reported_lines(diffs, path));
        }
    }

    /// Lists the files of a replayed tool call. Their earlier content is not known.
    pub fn note_replayed(&mut self, diffs: &[(PathBuf, &ToolDiffItem)]) {
        for path in reported_paths(diffs) {
            let lines = reported_lines(diffs, path);
            self.record(path, FileContent::Unknown, FileContent::Unknown, lines);
        }
    }

    /// Records an edit in the current turn. `reported` is used if the contents cannot be compared.
    pub fn record(
        &mut self,
        path: &Path,
        before: FileContent,
        after: FileContent,
        reported: LineCounts,
    ) {
        let key = (self.turn, path.to_path_buf());
        let compare = |before: &FileContent| Some(count_lines(&before.text()?, &after.text()?));
        let (before, lines) = match self.edits.remove(&key) {
            // Restoring the content before the first edit would drop somebody else's change.
            Some(edit) if edit.is_not_followed_by(&before, &after) => {
                let lines = compare(&before).unwrap_or(reported);
                (FileContent::Unknown, add(edit.lines, lines))
            }
            Some(edit) => {
                let lines = compare(&edit.before).unwrap_or_else(|| add(edit.lines, reported));
                (edit.before, lines)
            }
            None => {
                let lines = compare(&before).unwrap_or(reported);
                (before, lines)
            }
        };
        if before == after && before != FileContent::Unknown {
            return;
        }
        let edit = FileEdit {
            before,
            after,
            lines,
        };
        self.edits.insert(key, edit);
    }

    fn is_recorded(&self, path: &Path, after: &FileContent) -> bool {
        self.edits
            .get(&(self.turn, path.to_path_buf()))
            .is_some_and(|edit| edit.after == *after)
    }

    pub fn files_changed_since(&self, turn: u64) -> usize {
        self.edits
            .range((turn, PathBuf::new())..)
            .map(|((_, path), _)| path)
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Every changed file with its line counts summed over the turns.
    pub fn changed_files(&self) -> BTreeMap<&Path, LineCounts> {
        let mut files = BTreeMap::new();
        for ((_, path), edit) in &self.edits {
            let sum = files.entry(path.as_path()).or_default();
            *sum = add(*sum, edit.lines);
        }
        files
    }

    /// Takes back the edits of `turn` and everything after it.
    pub fn revert_since(&mut self, turn: u64) -> Reverted {
        let mut by_path: BTreeMap<PathBuf, Vec<FileEdit>> = BTreeMap::new();
        let undone = self.edits.split_off(&(turn, PathBuf::new()));
        for ((_, path), edit) in undone.into_iter().rev() {
            by_path.entry(path).or_default().push(edit);
        }

        let mut restored = 0;
        let mut kept = Vec::new();
        let mut not_written_back = Vec::new();
        let mut created = Vec::new();
        for (path, edits) in by_path {
            let disk = FileContent::read(&path);
            let done = match original_content(&disk, &edits) {
                Some(original) if *original == disk => continue,
                Some(FileContent::Missing) => {
                    created.push((path, disk));
                    continue;
                }
                Some(FileContent::Bytes(bytes)) => {
                    write_back(&path, bytes, self.permissions.get(&path)).is_ok()
                }
                Some(FileContent::Unknown) | None => false,
            };
            if done {
                restored += 1;
            } else {
                kept.push(path);
                not_written_back.extend(edits.into_iter().map(|edit| edit.before));
            }
        }
        // Last, because a moved file must not be deleted unless it is back at its old place.
        for (path, content) in created {
            if !not_written_back.contains(&content) && std::fs::remove_file(&path).is_ok() {
                restored += 1;
            } else {
                kept.push(path);
            }
        }
        Reverted { restored, kept }
    }
}

/// Follows `edits`, newest first, back from the content on disk. `None` if somebody else changed
/// the file in between or if the way back is not known.
fn original_content<'a>(disk: &'a FileContent, edits: &'a [FileEdit]) -> Option<&'a FileContent> {
    let mut content = disk;
    for edit in edits {
        if *content == FileContent::Unknown {
            return None;
        }
        if *content == edit.after {
            content = &edit.before;
        } else if *content != edit.before {
            return None;
        }
    }
    (*content != FileContent::Unknown).then_some(content)
}

/// `permissions` are for a file that has to be created again.
fn write_back(
    path: &Path,
    content: &[u8],
    permissions: Option<&Permissions>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let deleted = !path.exists();
    std::fs::write(path, content)?;
    match permissions {
        Some(permissions) if deleted => std::fs::set_permissions(path, permissions.clone()),
        _ => Ok(()),
    }
}

/// Files that the diffs claim to change.
fn reported_paths<'a>(diffs: &'a [(PathBuf, &ToolDiffItem)]) -> BTreeSet<&'a Path> {
    diffs
        .iter()
        .filter(|(_, d)| d.old_text.as_deref() != Some(&d.new_text))
        .map(|(path, _)| path.as_path())
        .collect()
}

fn reported_lines(diffs: &[(PathBuf, &ToolDiffItem)], path: &Path) -> LineCounts {
    diffs
        .iter()
        .filter(|(p, _)| p == path)
        .map(|(_, d)| count_lines(d.old_text.as_deref().unwrap_or(""), &d.new_text))
        .fold((0, 0), add)
}

/// Derives the content before the reported edits of `path` from the content after them.
///
/// A diff without an old text does not prove that the file was new, because agents also leave it
/// out when they overwrite a file.
fn undo_diffs(after: &FileContent, diffs: &[(PathBuf, &ToolDiffItem)], path: &Path) -> FileContent {
    let undone = || {
        let FileContent::Bytes(bytes) = after else {
            return None;
        };
        let mut text = std::str::from_utf8(bytes).ok()?.to_string();
        for (_, d) in diffs.iter().rev().filter(|(p, _)| p == path) {
            let old = d.old_text.as_deref()?;
            if text == d.new_text {
                text = old.to_string();
            } else if !d.new_text.is_empty() && text.matches(&d.new_text).count() == 1 {
                text = text.replacen(&d.new_text, old, 1);
            } else {
                return None;
            }
        }
        Some(FileContent::Bytes(text.into_bytes()))
    };
    undone().unwrap_or(FileContent::Unknown)
}

fn add(a: LineCounts, b: LineCounts) -> LineCounts {
    (a.0 + b.0, a.1 + b.1)
}

fn count_lines(old: &str, new: &str) -> LineCounts {
    let diff = similar::TextDiff::configure()
        // Runs on the UI thread. Past the deadline the counts are approximate.
        .timeout(Duration::from_millis(50))
        .diff_lines(old, new);
    let mut added = 0;
    let mut removed = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (added, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(text: &str) -> FileContent {
        FileContent::Bytes(text.into())
    }

    fn edit(log: &mut UndoLog, path: &Path, before: FileContent, after: &str) {
        std::fs::write(path, after).unwrap();
        log.record(path, before, bytes(after), (0, 0));
    }

    #[test]
    fn edits_of_one_turn_are_one_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        let mut log = UndoLog::default();
        edit(&mut log, &file, bytes("a\nb\n"), "a\nc\n");
        edit(&mut log, &file, bytes("a\nc\n"), "a\nd\n");
        assert_eq!(log.changed_files()[file.as_path()], (1, 1));
        // Back to the start: nothing is left to undo.
        edit(&mut log, &file, bytes("a\nd\n"), "a\nb\n");
        assert!(log.changed_files().is_empty());
    }

    #[test]
    fn edits_after_a_turn_do_not_hide_those_of_the_user_in_between() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        let mut log = UndoLog::default();
        edit(&mut log, &file, FileContent::Missing, "agent");
        log.next_turn();
        edit(&mut log, &file, bytes("mine"), "agent again");
        let reverted = log.revert_since(0);
        assert_eq!((reverted.restored, reverted.kept.len()), (0, 1));
        assert!(file.exists());
    }

    #[test]
    fn edits_of_the_user_between_two_edits_of_a_turn_are_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        let mut log = UndoLog::default();
        edit(&mut log, &file, bytes("v0\n"), "v1\n");
        edit(&mut log, &file, bytes("v1\nmine\n"), "v2\nmine\n");
        assert_eq!(log.changed_files()[file.as_path()], (2, 2));
        assert_eq!(log.revert_since(0).kept, std::slice::from_ref(&file));
        assert_eq!(std::fs::read(&file).unwrap(), b"v2\nmine\n");
    }

    #[test]
    fn an_edit_that_is_seen_twice_stays_one_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "v1").unwrap();
        let mut log = UndoLog::default();
        edit(&mut log, &file, bytes("v0"), "v1");
        // Both edits belong to a tool call that reports them together as well.
        log.watch("t", false, [file.clone()]);
        edit(&mut log, &file, bytes("v1"), "v2");
        edit(&mut log, &file, bytes("v2"), "v3");
        log.finish_tool("t", true, &[]);
        assert_eq!(log.revert_since(0).restored, 1);
        assert_eq!(std::fs::read(&file).unwrap(), b"v0");
    }

    #[cfg(unix)]
    #[test]
    fn a_restored_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut log = UndoLog::default();
        log.watch("t", false, [file.clone()]);
        std::fs::remove_file(&file).unwrap();
        log.finish_tool("t", true, &[]);
        assert_eq!(log.revert_since(0).restored, 1);
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_moved_file_is_never_lost() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        let new = dir.path().join("new");
        let mut log = UndoLog::default();
        let do_move = |log: &mut UndoLog, watched: Vec<PathBuf>| {
            std::fs::write(&old, "content").unwrap();
            log.watch("t", true, watched);
            std::fs::rename(&old, &new).unwrap();
            log.finish_tool("t", true, &[]);
        };

        do_move(&mut log, vec![old.clone(), new.clone()]);
        assert_eq!(log.revert_since(0).restored, 2);
        assert!(old.exists() && !new.exists());

        // The old place is taken, so the content has to stay at the new one.
        do_move(&mut log, vec![old.clone(), new.clone()]);
        std::fs::write(&old, "mine").unwrap();
        assert_eq!(log.revert_since(0).kept, [old.clone(), new.clone()]);
        assert_eq!(std::fs::read(&new).unwrap(), b"content");
        std::fs::remove_file(&new).unwrap();

        // The agent only reported the new place.
        do_move(&mut log, vec![new.clone()]);
        assert_eq!(log.revert_since(0).kept, std::slice::from_ref(&new));
        assert!(new.exists());
    }

    #[test]
    fn a_change_that_another_tool_may_have_made_is_not_attributed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "v0").unwrap();
        let mut log = UndoLog::default();
        log.watch("a", false, [file.clone()]);
        log.watch("b", false, [file.clone()]);
        std::fs::write(&file, "v1").unwrap();
        log.refresh("a");
        log.finish_tool("a", true, &[]);
        assert_eq!(log.revert_since(0).kept, std::slice::from_ref(&file));

        std::fs::write(&file, "mine").unwrap();
        log.refresh("b");
        log.finish_tool("b", false, &[]);
        assert!(log.changed_files().is_empty());
    }

    #[test]
    fn huge_files_are_not_restored() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::File::create(&file)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        let before = FileContent::read(&file);
        assert_eq!(before, FileContent::Unknown);
        let mut log = UndoLog::default();
        edit(&mut log, &file, before, "small");
        assert_eq!(log.revert_since(0).kept, std::slice::from_ref(&file));
        assert_eq!(std::fs::read(&file).unwrap(), b"small");
    }
}
