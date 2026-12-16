// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::util::now_unix;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QuarantineItem {
    pub original: String,
    pub stored: String,
    pub size: u64,
    pub category: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QuarantineSession {
    pub id: String,
    pub created: u64,
    pub items: Vec<QuarantineItem>,
    pub total_size: u64,
}

#[derive(Debug)]
pub struct FileBatch {
    pub category: String,
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct CleanOutcome {
    pub session_id: Option<String>,
    pub moved: usize,
    pub failed: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
}

#[derive(Debug, Default)]
pub struct RestoreOutcome {
    pub restored: usize,
    pub failed: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
}

pub fn quarantine_root() -> PathBuf {
    crate::util::app_data_dir().join("Quarantine")
}

fn is_reparse_file(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Move `src` to `dst`, falling back to copy + delete when a simple rename is not possible
/// (for example when the file lives on another drive than the quarantine folder).
fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(rename_err) => match fs::copy(src, dst) {
            Ok(_) => match fs::remove_file(src) {
                Ok(()) => Ok(()),
                Err(remove_err) => {
                    let _ = fs::remove_file(dst);
                    Err(io::Error::new(
                        remove_err.kind(),
                        format!("copied but could not remove original: {remove_err}"),
                    ))
                }
            },
            Err(_) => Err(rename_err),
        },
    }
}

fn new_session_id(root: &Path) -> String {
    let now = time::OffsetDateTime::now_local()
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    let base = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let mut id = base.clone();
    let mut n = 2;
    while root.join(&id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

pub fn quarantine_files(batches: &[FileBatch]) -> CleanOutcome {
    quarantine_files_in(&quarantine_root(), batches)
}

fn quarantine_files_in(root: &Path, batches: &[FileBatch]) -> CleanOutcome {
    let mut out = CleanOutcome::default();
    if batches.iter().all(|b| b.files.is_empty()) {
        return out;
    }

    let id = new_session_id(root);
    let session_dir = root.join(&id);
    let files_dir = session_dir.join("files");
    if let Err(err) = fs::create_dir_all(&files_dir) {
        out.errors
            .push(format!("Could not create quarantine folder: {err}"));
        return out;
    }

    let mut items: Vec<QuarantineItem> = Vec::new();
    let mut index = 0usize;
    let mut moved = 0usize;
    let mut failed = 0usize;
    let mut bytes = 0u64;

    for batch in batches {
        for src in &batch.files {
            // Never quarantine anything that is already inside our own quarantine store.
            if src.starts_with(root) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(src) else {
                continue;
            };
            if !meta.is_file() || is_reparse_file(&meta) {
                continue;
            }
            let size = meta.len();
            let stored_rel = format!("files/{}", index);
            let stored_abs = session_dir.join(&stored_rel);

            match move_file(src, &stored_abs) {
                Ok(()) => {
                    items.push(QuarantineItem {
                        original: src.to_string_lossy().into_owned(),
                        stored: stored_rel,
                        size,
                        category: batch.category.clone(),
                    });
                    moved += 1;
                    bytes = bytes.saturating_add(size);
                    index += 1;
                }
                Err(err) => {
                    failed += 1;
                    if out.errors.len() < 8 {
                        out.errors.push(format!("{}: {err}", src.display()));
                    }
                }
            }
        }
    }

    if items.is_empty() {
        let _ = fs::remove_dir_all(&session_dir);
        out.failed = failed;
        return out;
    }

    let session = QuarantineSession {
        id: id.clone(),
        created: now_unix(),
        total_size: bytes,
        items,
    };
    let manifest_path = session_dir.join("manifest.json");
    let serialized = serde_json::to_vec_pretty(&session).unwrap_or_default();

    match fs::write(&manifest_path, &serialized) {
        Ok(()) => {
            out.session_id = Some(id);
            out.moved = moved;
            out.failed = failed;
            out.bytes = bytes;
        }
        Err(err) => {
            // Roll back everything we just moved so no file is left without a manifest.
            for item in &session.items {
                let stored_abs = session_dir.join(&item.stored);
                let original = PathBuf::from(&item.original);
                let _ = move_file(&stored_abs, &original);
            }
            let _ = fs::remove_dir_all(&session_dir);
            out.errors.push(format!(
                "Could not write quarantine manifest, changes rolled back: {err}"
            ));
        }
    }

    out
}

pub fn list_sessions() -> Vec<QuarantineSession> {
    list_sessions_in(&quarantine_root())
}

fn list_sessions_in(root: &Path) -> Vec<QuarantineSession> {
    let mut sessions = Vec::new();
    let Ok(reader) = fs::read_dir(root) else {
        return sessions;
    };
    for entry in reader.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let Ok(data) = fs::read(entry.path().join("manifest.json")) else {
            continue;
        };
        if let Ok(session) = serde_json::from_slice::<QuarantineSession>(&data) {
            sessions.push(session);
        }
    }
    sessions.sort_by(|a, b| {
        b.created
            .cmp(&a.created)
            .then_with(|| b.id.cmp(&a.id))
    });
    sessions
}

pub fn restore_session(id: &str) -> RestoreOutcome {
    restore_session_in(&quarantine_root(), id)
}

fn restore_session_in(root: &Path, id: &str) -> RestoreOutcome {
    let mut out = RestoreOutcome::default();
    let session_dir = root.join(id);
    let manifest_path = session_dir.join("manifest.json");
    let data = match fs::read(&manifest_path) {
        Ok(data) => data,
        Err(err) => {
            out.errors.push(format!("Could not read session: {err}"));
            return out;
        }
    };
    let mut session: QuarantineSession = match serde_json::from_slice(&data) {
        Ok(session) => session,
        Err(err) => {
            out.errors
                .push(format!("Invalid session manifest: {err}"));
            return out;
        }
    };

    let mut remaining: Vec<QuarantineItem> = Vec::new();
    for item in session.items {
        let stored = session_dir.join(&item.stored);
        let original = PathBuf::from(&item.original);
        let restore_result = (|| -> io::Result<()> {
            if let Some(parent) = original.parent() {
                fs::create_dir_all(parent)?;
            }
            move_file(&stored, &original)
        })();

        match restore_result {
            Ok(()) => {
                out.restored += 1;
                out.bytes = out.bytes.saturating_add(item.size);
            }
            Err(err) => {
                out.failed += 1;
                if out.errors.len() < 8 {
                    out.errors
                        .push(format!("{}: {err}", original.display()));
                }
                remaining.push(item);
            }
        }
    }

    if remaining.is_empty() {
        let _ = fs::remove_dir_all(&session_dir);
    } else {
        session.items = remaining;
        session.total_size = session.items.iter().map(|i| i.size).sum();
        let _ = fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&session).unwrap_or_default(),
        );
    }

    out
}

pub fn empty_quarantine() -> Result<(), String> {
    empty_quarantine_in(&quarantine_root())
}

fn empty_quarantine_in(root: &Path) -> Result<(), String> {
    match fs::remove_dir_all(root) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("Could not empty quarantine: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "cleanboost_test_{}_{}_{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn quarantine_then_restore_roundtrip() {
        let base = temp_root("roundtrip");
        let nested = base.join("original").join("sub");
        fs::create_dir_all(&nested).unwrap();
        let f1 = nested.join("a.tmp");
        let f2 = base.join("b.tmp");
        fs::write(&f1, b"hello").unwrap();
        fs::write(&f2, b"world!!").unwrap();

        let qroot = base.join("quarantine");
        let batches = vec![FileBatch {
            category: "test".into(),
            files: vec![f1.clone(), f2.clone(), base.join("missing.tmp")],
        }];

        let outcome = quarantine_files_in(&qroot, &batches);
        assert_eq!(outcome.moved, 2);
        assert_eq!(outcome.failed, 0);
        assert_eq!(outcome.bytes, 12);
        assert!(outcome.session_id.is_some());
        assert!(!f1.exists());
        assert!(!f2.exists());

        let sessions = list_sessions_in(&qroot);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].items.len(), 2);
        assert_eq!(sessions[0].total_size, 12);

        let id = sessions[0].id.clone();
        let restored = restore_session_in(&qroot, &id);
        assert_eq!(restored.restored, 2);
        assert_eq!(restored.failed, 0);
        assert_eq!(restored.bytes, 12);
        assert_eq!(fs::read(&f1).unwrap(), b"hello");
        assert_eq!(fs::read(&f2).unwrap(), b"world!!");
        assert!(list_sessions_in(&qroot).is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn empty_quarantine_removes_everything() {
        let base = temp_root("empty");
        let target = base.join("original.txt");
        fs::write(&target, b"data").unwrap();
        let qroot = base.join("quarantine");
        let batches = vec![FileBatch {
            category: "test".into(),
            files: vec![target.clone()],
        }];
        let outcome = quarantine_files_in(&qroot, &batches);
        assert_eq!(outcome.moved, 1);
        assert_eq!(list_sessions_in(&qroot).len(), 1);

        empty_quarantine_in(&qroot).unwrap();
        assert!(!qroot.exists());
        assert!(list_sessions_in(&qroot).is_empty());
        // Emptying twice is fine.
        empty_quarantine_in(&qroot).unwrap();

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn nothing_to_move_creates_no_session() {
        let base = temp_root("nosession");
        let qroot = base.join("quarantine");
        let batches = vec![FileBatch {
            category: "test".into(),
            files: vec![base.join("does-not-exist.tmp")],
        }];
        let outcome = quarantine_files_in(&qroot, &batches);
        assert_eq!(outcome.moved, 0);
        assert!(outcome.session_id.is_none());
        assert!(list_sessions_in(&qroot).is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn files_inside_quarantine_are_never_moved_again() {
        let base = temp_root("selfmove");
        let qroot = base.join("quarantine");
        fs::create_dir_all(qroot.join("fake")).unwrap();
        let inside = qroot.join("fake").join("keep.txt");
        fs::write(&inside, b"keep").unwrap();
        let batches = vec![FileBatch {
            category: "test".into(),
            files: vec![inside.clone()],
        }];
        let outcome = quarantine_files_in(&qroot, &batches);
        assert_eq!(outcome.moved, 0);
        assert!(inside.exists());
        let _ = fs::remove_dir_all(&base);
    }
}
