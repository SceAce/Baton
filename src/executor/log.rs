//! Best-effort attempt log writer.
//!
//! The attempt log is local evidence for the human and for the Observer: raw
//! shell output, candidate-shaped tokens, extracted strings and execution
//! errors are written here verbatim so they can be located by line. It is never
//! sent to an external service. Configuration and credentials are never passed
//! to this writer.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

pub(crate) struct AttemptLog {
    file: Option<File>,
}

impl AttemptLog {
    pub(crate) fn disabled() -> Self {
        Self { file: None }
    }

    /// Open (creating parent directories and truncating) the attempt log.
    /// Failures degrade to a disabled log; logging must never fail the task.
    pub(crate) fn open(path: &Path) -> Self {
        let file = (|| -> std::io::Result<File> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)
        })()
        .ok();
        if file.is_none() {
            tracing::warn!(path = %path.display(), "could not open attempt log; continuing without it");
        }
        Self { file }
    }

    /// Append one line (a trailing newline is always added).
    pub(crate) fn line(&mut self, text: &str) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let _ = file.write_all(text.as_bytes());
        let _ = file.write_all(b"\n");
        let _ = file.flush();
    }

    /// Append arbitrary text verbatim, ensuring it ends with a newline.
    pub(crate) fn raw_block(&mut self, text: &str) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let _ = file.write_all(text.as_bytes());
        if !text.ends_with('\n') {
            let _ = file.write_all(b"\n");
        }
        let _ = file.flush();
    }

    /// Write a clearly delimited section used for stdout/stderr capture.
    pub(crate) fn section(&mut self, title: &str, body: &str) {
        self.line(&format!("----- {title} -----"));
        if body.is_empty() {
            self.line("(空)");
        } else {
            self.raw_block(body);
        }
        self.line(&format!("----- {title} 结束 -----"));
    }
}
