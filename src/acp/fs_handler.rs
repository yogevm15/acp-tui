use crate::acp::types::{
    ReadTextFileRequest, ReadTextFileResponse, RpcError, WriteTextFileRequest,
    WriteTextFileResponse,
};
use std::borrow::Cow;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Larger files are not kept in memory for undo.
const MAX_KEPT_BYTES: u64 = 4 * 1024 * 1024;

/// What is at a path, as far as undo needs to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileContent {
    Missing,
    Bytes(Vec<u8>),
    /// Something is or may be there, but it is unreadable, too large or not a regular file.
    Unknown,
}

impl FileContent {
    pub fn read(path: &Path) -> Self {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // A dangling link is not found either, although it exists.
                return match std::fs::symlink_metadata(path) {
                    Ok(_) => Self::Unknown,
                    Err(_) => Self::Missing,
                };
            }
            Err(_) => return Self::Unknown,
        };
        if !meta.is_file() || meta.len() > MAX_KEPT_BYTES {
            return Self::Unknown;
        }
        std::fs::read(path).map_or(Self::Unknown, Self::Bytes)
    }

    /// The content for counting lines. A missing file counts as empty.
    pub fn text(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Missing => Some("".into()),
            Self::Bytes(bytes) => Some(String::from_utf8_lossy(bytes)),
            Self::Unknown => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileWriteRecord {
    pub path: PathBuf,
    pub before: FileContent,
    pub new_text: String,
}

/// Resolves an agent-supplied path (plain or `file://`) against `default_cwd`.
pub fn normalize_fs_path(raw: &str, default_cwd: &Path) -> PathBuf {
    match raw.strip_prefix("file://") {
        Some(rest) => {
            let path = match rest.strip_prefix("localhost") {
                Some(path) if path.starts_with('/') => path,
                _ => rest,
            };
            default_cwd.join(percent_decode(path))
        }
        None => default_cwd.join(raw),
    }
}

/// Decodes `%20` and the like. Anything that is not a valid escape stays as it is.
fn percent_decode(text: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|digit| digit as u8);
    let mut decoded = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some(&first) = rest.first() {
        let escaped = match rest {
            [b'%', high, low, ..] => hex(*high).zip(hex(*low)).map(|(h, l)| h << 4 | l),
            _ => None,
        };
        decoded.push(escaped.unwrap_or(first));
        rest = &rest[if escaped.is_some() { 3 } else { 1 }..];
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_string())
}

pub async fn handle_read_text_file(
    req: ReadTextFileRequest,
    default_cwd: &Path,
) -> Result<ReadTextFileResponse, RpcError> {
    let path = normalize_fs_path(&req.path, default_cwd);
    let content = match tokio::fs::read_to_string(&path).await {
        Ok(c) => c,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(RpcError::resource_not_found(&req.path));
        }
        Err(e) => {
            return Err(RpcError::internal_error(format!(
                "Failed to read {}: {e}",
                path.display()
            )));
        }
    };

    if req.line.is_none() && req.limit.is_none() {
        return Ok(ReadTextFileResponse { content });
    }

    // Lines are counted from 1, but some agents send 0 for the first one.
    let start_line = req.line.unwrap_or(1).saturating_sub(1);
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    if start_line >= lines.len() {
        return Ok(ReadTextFileResponse {
            content: String::new(),
        });
    }

    let slice = match req.limit {
        Some(limit) => &lines[start_line..lines.len().min(start_line.saturating_add(limit))],
        None => &lines[start_line..],
    };

    Ok(ReadTextFileResponse {
        content: slice.concat(),
    })
}

pub async fn handle_write_text_file(
    req: WriteTextFileRequest,
    default_cwd: &Path,
) -> Result<(WriteTextFileResponse, FileWriteRecord), RpcError> {
    let path = normalize_fs_path(&req.path, default_cwd);
    let before = tokio::task::spawn_blocking({
        let path = path.clone();
        move || FileContent::read(&path)
    })
    .await
    .unwrap_or(FileContent::Unknown);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = tokio::fs::create_dir_all(parent).await
    {
        return Err(RpcError::internal_error(format!(
            "Failed to create directory {}: {e}",
            parent.display()
        )));
    }

    if let Err(e) = tokio::fs::write(&path, &req.content).await {
        return Err(RpcError::internal_error(format!(
            "Failed to write {}: {e}",
            path.display()
        )));
    }

    let record = FileWriteRecord {
        path,
        before,
        new_text: req.content,
    };

    Ok((WriteTextFileResponse {}, record))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_file_uris_are_resolved() {
        let resolve = |raw| normalize_fs_path(raw, Path::new("/work"));
        assert_eq!(resolve("a%20b.rs"), Path::new("/work/a%20b.rs"));
        assert_eq!(resolve("/x/y"), Path::new("/x/y"));
        assert_eq!(
            resolve("file:///x/a%20b%C3%A9.rs"),
            Path::new("/x/a b\u{e9}.rs")
        );
        assert_eq!(resolve("file://localhost/x"), Path::new("/x"));
        assert_eq!(resolve("file:///100%/%zz%4"), Path::new("/100%/%zz%4"));
    }

    #[tokio::test]
    async fn a_line_range_starts_at_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "1\n2\n3\n").unwrap();
        let read = async |line, limit| {
            let request = ReadTextFileRequest {
                session_id: "s".into(),
                path: "f".into(),
                line,
                limit,
            };
            handle_read_text_file(request, dir.path())
                .await
                .unwrap()
                .content
        };
        assert_eq!(read(Some(0), Some(1)).await, "1\n");
        assert_eq!(read(Some(1), Some(1)).await, "1\n");
        assert_eq!(read(Some(2), None).await, "2\n3\n");
        assert_eq!(read(Some(9), Some(usize::MAX)).await, "");
    }

    #[tokio::test]
    async fn a_write_records_the_exact_content_before() {
        let dir = tempfile::tempdir().unwrap();
        let write = async |path: &str| {
            let request = WriteTextFileRequest {
                session_id: "s".into(),
                path: path.into(),
                content: "new".into(),
            };
            let (_, record) = handle_write_text_file(request, dir.path()).await.unwrap();
            record.before
        };
        std::fs::write(dir.path().join("latin1"), b"caf\xe9").unwrap();
        assert_eq!(
            write("latin1").await,
            FileContent::Bytes(b"caf\xe9".to_vec())
        );
        assert_eq!(write("sub/fresh").await, FileContent::Missing);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("target", dir.path().join("link")).unwrap();
            assert_eq!(write("link").await, FileContent::Unknown);
        }
    }
}
