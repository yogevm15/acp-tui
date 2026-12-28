//! `@file` mentions: parsing them and turning them into ACP content blocks.
//!
//! A mention is `@path`, `@path:10`, `@path:10-20` or `@path:10-`. A path with spaces is quoted:
//! `@"my notes.md":10-20`.

use crate::acp::types::{ContentBlock, EmbeddedResourceContents, PromptCapabilities};
use base64::Engine;
use std::collections::HashSet;
use std::fmt::{self, Write};
use std::path::{Path, PathBuf};

/// Larger files are sent as a link, which the agent can read in parts.
const MAX_EMBEDDED_TEXT: u64 = 1024 * 1024;
const MAX_EMBEDDED_IMAGE: u64 = 10 * 1024 * 1024;

/// One-based and inclusive. Without an end it reaches to the end of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct LineRange {
    start: usize,
    end: Option<usize>,
}

impl LineRange {
    fn parse(s: &str) -> Option<Self> {
        let line = |s: &str| Some(s.parse::<usize>().ok()?.max(1));
        let (start, end) = match s.split_once('-') {
            Some((start, "")) => {
                return Some(Self {
                    start: line(start)?,
                    end: None,
                });
            }
            Some((start, end)) => (line(start)?, line(end)?),
            None => (line(s)?, line(s)?),
        };
        Some(Self {
            start: start.min(end),
            end: Some(start.max(end)),
        })
    }

    fn slice(self, text: &str) -> Result<String, String> {
        let lines: Vec<&str> = text.lines().collect();
        let end = self.end.unwrap_or(lines.len()).min(lines.len());
        match lines.get(self.start - 1..end) {
            Some(selected) if !selected.is_empty() => Ok(selected.join("\n")),
            _ => Err(format!("the file has only {} lines", lines.len())),
        }
    }
}

/// A file as the user wrote it.
#[derive(Debug, Clone, PartialEq)]
struct FileRef {
    path: String,
    range: Option<LineRange>,
}

impl fmt::Display for FileRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path)?;
        match self.range {
            None => Ok(()),
            Some(LineRange { start, end: None }) => write!(f, ":{start}-"),
            Some(LineRange {
                start,
                end: Some(end),
            }) if start == end => write!(f, ":{start}"),
            Some(LineRange {
                start,
                end: Some(end),
            }) => write!(f, ":{start}-{end}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Mention {
    quoted: bool,
    /// What the text can mean, best first: `a.txt:2.` is that file name, or `a.txt:2` at the end
    /// of a sentence, or line 2 of `a.txt`.
    readings: Vec<FileRef>,
}

impl Mention {
    fn scan(text: &str) -> Vec<Self> {
        let mut mentions = Vec::new();
        let mut pos = 0;
        while let Some(at) = text[pos..].find('@').map(|i| pos + i) {
            pos = at + 1;
            if can_start_mention(&text[..at])
                && let Some((mention, len)) = Self::parse(&text[pos..])
            {
                mentions.push(mention);
                pos += len;
            }
        }
        mentions
    }

    /// Parses the text after an `@`. Also returns the length of the mention.
    fn parse(body: &str) -> Option<(Self, usize)> {
        if let Some(inner) = body.strip_prefix('"') {
            let (path, after) = inner.split_once('"').filter(|(p, _)| !p.contains('\n'))?;
            let range = after
                .strip_prefix(':')
                .and_then(|r| without_punctuation(first_token(r)).find_map(LineRange::parse));
            let mention = Self {
                quoted: true,
                readings: vec![FileRef {
                    path: path.to_string(),
                    range,
                }],
            };
            return Some((mention, path.len() + 2));
        }
        let token = first_token(body);
        let mut readings = Vec::new();
        for part in without_punctuation(token) {
            readings.push(FileRef {
                path: part.to_string(),
                range: None,
            });
            if let Some((path, range)) = part.rsplit_once(':')
                && let Some(range) = LineRange::parse(range)
            {
                readings.push(FileRef {
                    path: path.to_string(),
                    range: Some(range),
                });
            }
        }
        let mention = Self {
            quoted: false,
            readings,
        };
        Some((mention, token.len()))
    }

    fn resolve(&self, cwd: &Path) -> Option<(PathBuf, &FileRef)> {
        self.readings
            .iter()
            .map(|r| (cwd.join(&r.path), r))
            .find(|(path, _)| path.is_file())
    }

    /// Whether the user surely meant a file, unlike in `@someone` or `@types/node`.
    fn looks_like_file(&self) -> bool {
        self.quoted
            || self.readings.last().is_some_and(|r| {
                r.path
                    .rsplit_once('/')
                    .is_some_and(|(_, name)| Path::new(name).extension().is_some())
            })
    }
}

/// Whether an `@` after `before` starts a mention, unlike the one in an email address.
fn can_start_mention(before: &str) -> bool {
    before
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || "([{<\"'`*".contains(c))
}

fn first_token(s: &str) -> &str {
    s.split(char::is_whitespace).next().unwrap_or(s)
}

fn is_punctuation(c: char) -> bool {
    ".,;:!?)]}>\"'`*…。、，；：！？）".contains(c)
}

/// The token, then the token without its last punctuation mark, and so on.
fn without_punctuation(token: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(token), |t| {
        t.strip_suffix("'s")
            .or_else(|| t.strip_suffix("’s"))
            .or_else(|| t.strip_suffix(is_punctuation))
    })
}

/// The mention that `before`, the text left of the cursor, ends in: where it starts and the path
/// typed so far.
pub fn open_mention(before: &str) -> Option<(usize, &str)> {
    before
        .match_indices('@')
        .filter(|(start, _)| can_start_mention(&before[..*start]))
        .find_map(|(start, _)| {
            let body = &before[start + 1..];
            let (path, is_open) = match body.strip_prefix('"') {
                Some(path) => (path, !path.contains('"')),
                None => (body, !body.contains(char::is_whitespace)),
            };
            is_open.then_some((start, path))
        })
}

/// How much of `after` belongs to the mention whose first part is `typed`.
pub fn rest_of_mention(typed: &str, after: &str) -> usize {
    let quoted = if typed.starts_with("@\"") {
        after.find('"').map_or(0, |i| i + 1)
    } else {
        0
    };
    let token = first_token(&after[quoted..]);
    quoted + token.trim_end_matches(is_punctuation).len()
}

pub fn format_mention(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// A message for the agent and the files it mentions.
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    pub text: String,
    mentions: Vec<Mention>,
}

impl Prompt {
    /// `typed` is the text without the parts that were pasted. Only this counts for mentions, since
    /// a pasted log or issue must not attach files that the user never chose.
    pub fn new(text: String, typed: &str) -> Self {
        Self {
            text,
            mentions: Mention::scan(typed),
        }
    }
}

impl From<String> for Prompt {
    fn from(text: String) -> Self {
        let mentions = Mention::scan(&text);
        Self { text, mentions }
    }
}

impl From<&str> for Prompt {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedPromptPayload {
    pub blocks: Vec<ContentBlock>,
    pub attached_labels: Vec<String>,
    /// Why mentioned files were not attached, for the user.
    pub problems: Vec<String>,
}

/// Builds the content blocks for a prompt: its text and the files it mentions.
pub fn build_prompt_blocks(
    prompt: &Prompt,
    cwd: &Path,
    caps: &PromptCapabilities,
) -> ResolvedPromptPayload {
    let mut payload = ResolvedPromptPayload {
        blocks: vec![ContentBlock::text(&prompt.text)],
        attached_labels: Vec::new(),
        problems: Vec::new(),
    };
    let mut seen = HashSet::new();
    for mention in &prompt.mentions {
        let Some((path, file)) = mention.resolve(cwd) else {
            if mention.looks_like_file()
                && let Some(file) = mention.readings.last()
            {
                payload
                    .problems
                    .push(format!("Not attached: {} is not a file", file.path));
            }
            continue;
        };
        if !seen.insert((path.clone(), file.range)) {
            continue;
        }
        match attach(&path, file, caps) {
            Ok(block) => {
                let icon = match block {
                    ContentBlock::Image { .. } => "🖼",
                    ContentBlock::Resource { .. } => "📄",
                    _ => "🔗",
                };
                payload.attached_labels.push(format!("{icon} {file}"));
                payload.blocks.push(block);
            }
            Err(problem) => payload
                .problems
                .push(format!("Not attached: {file}: {problem}")),
        }
    }
    payload
}

/// Embeds the file if the agent can take its content, and otherwise links to it.
fn attach(path: &Path, file: &FileRef, caps: &PromptCapabilities) -> Result<ContentBlock, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let mime_type = binary_mime_type(path);
    let is_image = mime_type.is_some_and(|m| m.starts_with("image/"));
    if is_image && caps.image && size <= MAX_EMBEDDED_IMAGE {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        return Ok(ContentBlock::Image {
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            mime_type: mime_type.unwrap_or_default().to_string(),
            uri: Some(file_uri(path, None)),
        });
    }
    let uri = file_uri(path, file.range);
    if mime_type.is_none() && caps.embedded_context && size <= MAX_EMBEDDED_TEXT {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        if let Some(text) = String::from_utf8(bytes).ok().filter(|t| !t.contains('\0')) {
            let text = match file.range {
                Some(range) => range.slice(&text)?,
                None => text,
            };
            return Ok(ContentBlock::Resource {
                resource: EmbeddedResourceContents {
                    uri,
                    mime_type: Some("text/plain".to_string()),
                    text: Some(text),
                    blob: None,
                },
            });
        }
    }
    Ok(ContentBlock::ResourceLink {
        uri,
        name: file.to_string(),
        title: None,
        description: None,
        mime_type: mime_type.map(String::from),
    })
}

fn binary_mime_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

fn file_uri(path: &Path, range: Option<LineRange>) -> String {
    let mut uri = "file://".to_string();
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    if let Some(LineRange { start, end }) = range {
        let _ = write!(uri, "#L{start}");
        match end {
            Some(end) if end == start => {}
            Some(end) => _ = write!(uri, "-L{end}"),
            None => uri.push('-'),
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMBED: PromptCapabilities = PromptCapabilities {
        image: true,
        embedded_context: true,
    };

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            ("a.txt", &b"one\ntwo\nthree\nfour"[..]),
            ("my notes.md", b"n1\nn2\nn3"),
            ("b.bin", b"\xff\x00\x01"),
            ("i.png", b"png"),
            ("c#1%.txt", b"odd"),
        ] {
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        dir
    }

    fn labels(text: &str) -> Vec<String> {
        let dir = workspace();
        build_prompt_blocks(&text.into(), dir.path(), &EMBED).attached_labels
    }

    fn embedded(text: &str) -> Vec<String> {
        let dir = workspace();
        build_prompt_blocks(&text.into(), dir.path(), &EMBED)
            .blocks
            .into_iter()
            .filter_map(|b| match b {
                ContentBlock::Resource { resource } => resource.text,
                _ => None,
            })
            .collect()
    }

    fn problems(text: &str) -> Vec<String> {
        let dir = workspace();
        build_prompt_blocks(&text.into(), dir.path(), &EMBED).problems
    }

    #[test]
    fn punctuation_around_a_mention_is_not_part_of_it() {
        for text in [
            "see @a.txt.",
            "@a.txt?",
            "@a.txt:",
            "(@a.txt)",
            "\"@a.txt\"",
            "**@a.txt**!",
            "@a.txt's second line",
            "read @a.txt...",
        ] {
            assert_eq!(labels(text), ["📄 a.txt"], "{text}");
        }
        assert_eq!(labels("(@a.txt:2-3)."), ["📄 a.txt:2-3"]);
        assert!(labels("me@a.txt").is_empty());
    }

    #[test]
    fn quoted_mentions_may_contain_spaces_and_a_range() {
        assert_eq!(embedded("@\"my notes.md\""), ["n1\nn2\nn3"]);
        assert_eq!(embedded("(@\"my notes.md\":2-3)."), ["n2\nn3"]);
        assert!(labels("@my notes.md").is_empty());
        assert!(labels("@\"my notes.md").is_empty());
    }

    #[test]
    fn ranges_select_lines_and_may_repeat_a_file() {
        assert_eq!(
            embedded("@a.txt:1-2 @a.txt:4 @a.txt:3- @a.txt:1-2"),
            ["one\ntwo", "four", "three\nfour"]
        );
        assert_eq!(embedded("@a.txt:3-2 @a.txt:0"), ["two\nthree", "one"]);
        assert!(embedded("@a.txt:99").is_empty());
        assert_eq!(
            problems("@a.txt:99"),
            ["Not attached: a.txt:99: the file has only 4 lines"]
        );
    }

    #[test]
    fn files_that_cannot_be_embedded_become_links() {
        let dir = workspace();
        let big = std::fs::File::create(dir.path().join("big.log")).unwrap();
        big.set_len(MAX_EMBEDDED_TEXT + 1).unwrap();
        let prompt = "@b.bin @big.log:5-6 @i.png".into();
        let payload = build_prompt_blocks(&prompt, dir.path(), &EMBED);
        assert_eq!(
            payload.attached_labels,
            ["🔗 b.bin", "🔗 big.log:5-6", "🖼 i.png"]
        );
        match &payload.blocks[2] {
            ContentBlock::ResourceLink { uri, name, .. } => {
                assert!(uri.ends_with("/big.log#L5-L6"), "{uri}");
                assert_eq!(name, "big.log:5-6");
            }
            other => panic!("unexpected {other:?}"),
        }

        let payload = build_prompt_blocks(&prompt, dir.path(), &PromptCapabilities::default());
        assert_eq!(
            payload.attached_labels,
            ["🔗 b.bin", "🔗 big.log:5-6", "🔗 i.png"]
        );
    }

    #[test]
    fn uris_are_percent_encoded() {
        assert_eq!(
            file_uri(Path::new("/My Project/c#1%é.txt"), LineRange::parse("7-")),
            "file:///My%20Project/c%231%25%C3%A9.txt#L7-"
        );
        assert_eq!(labels("@c#1%.txt"), ["📄 c#1%.txt"]);
    }

    #[test]
    fn only_clear_file_references_are_reported_when_missing() {
        assert_eq!(
            problems("@src/missing.rs."),
            ["Not attached: src/missing.rs is not a file"]
        );
        assert_eq!(problems("@\"no such file\"").len(), 1);
        assert!(problems("@someone @types/node @app.route").is_empty());
    }

    #[test]
    fn finds_the_mention_at_the_cursor() {
        assert_eq!(open_mention("see @src/ma"), Some((4, "src/ma")));
        assert_eq!(open_mention("(@\"my no"), Some((1, "my no")));
        assert_eq!(open_mention("@"), Some((0, "")));
        assert_eq!(open_mention("@a.txt then"), None);
        assert_eq!(open_mention("@\"my notes.md\" then"), None);
        assert_eq!(open_mention("mail@host"), None);
    }
}
