//! The file of the `rotating_file` handler (Monolog's `RotatingFileHandler`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::LogError;

/// Writes each line to `<stem>-<YYYY-MM-DD><extension>` next to the
/// configured path, the date being the record's (UTC), and keeps the
/// `max_files` most recent such files (`0` keeps them all).
///
/// It sits behind the non-blocking queue, so the date travels with the
/// line: each write is `<date>\n<line>`, one record per write, as the
/// queue's worker writes each message with one `write_all`.
pub(crate) struct RotatingFile {
    dir: PathBuf,
    stem: String,
    extension: String,
    max_files: usize,
    current: Option<(String, File)>,
    /// The old files were deleted since `current` was opened; a failed
    /// deletion is retried on the next write.
    pruned: bool,
}

impl RotatingFile {
    /// Creates the directory of `path` if needed.
    pub(crate) fn new(path: &Path, max_files: usize) -> Result<Self, LogError> {
        let failed = |source| LogError::File {
            path: path.to_path_buf(),
            source,
        };
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        fs::create_dir_all(&dir).map_err(failed)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| failed(io::Error::other("the file name is not valid UTF-8")))?;
        let (stem, extension) = match name.rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
            _ => (name, String::new()),
        };
        Ok(Self {
            dir,
            stem: stem.to_owned(),
            extension,
            max_files,
            current: None,
            pruned: true,
        })
    }

    /// The file of `date`, created if needed; opening a new one marks the
    /// oldest for deletion.
    fn file(&mut self, date: &str) -> io::Result<&mut File> {
        if self.current.as_ref().is_none_or(|(open, _)| open != date) {
            let path = self
                .dir
                .join(format!("{}-{date}{}", self.stem, self.extension));
            let file = OpenOptions::new().create(true).append(true).open(path)?;
            self.current = Some((date.to_owned(), file));
            self.pruned = false;
        }
        Ok(&mut self.current.as_mut().expect("opened above").1)
    }

    /// Deletes the dated files beyond the `max_files` most recent.
    fn prune(&self) -> io::Result<()> {
        if self.max_files == 0 {
            return Ok(());
        }
        let mut dated = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            let date = name
                .strip_prefix(&self.stem)
                .and_then(|rest| rest.strip_prefix('-'))
                .and_then(|rest| rest.strip_suffix(self.extension.as_str()));
            if date.is_some_and(is_date) {
                dated.push(name.to_owned());
            }
        }
        // `YYYY-MM-DD` sorts by date.
        dated.sort_unstable_by(|a, b| b.cmp(a));
        for old in dated.iter().skip(self.max_files) {
            fs::remove_file(self.dir.join(old))?;
        }
        Ok(())
    }
}

/// `YYYY-MM-DD`.
fn is_date(text: &str) -> bool {
    text.len() == 10
        && text.char_indices().all(|(index, c)| match index {
            4 | 7 => c == '-',
            _ => c.is_ascii_digit(),
        })
}

impl Write for RotatingFile {
    fn write(&mut self, message: &[u8]) -> io::Result<usize> {
        let split = message
            .iter()
            .position(|&byte| byte == b'\n')
            .ok_or_else(|| io::Error::other("a rotating file message starts with its date"))?;
        let date = std::str::from_utf8(&message[..split]).map_err(io::Error::other)?;
        let date = date.to_owned();
        self.file(&date)?.write_all(&message[split + 1..])?;
        // After the line, best effort: a failed deletion never loses it.
        if !self.pruned {
            self.pruned = self.prune().is_ok();
        }
        Ok(message.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.current {
            Some((_, file)) => file.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_pruning_keeps_the_line_and_is_retried_on_the_next_write() {
        let dir = std::env::temp_dir().join(format!("symfony-log-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // An old dated entry that `remove_file` cannot delete: a directory.
        let old = dir.join("prod-2023-11-13.log");
        fs::create_dir_all(&old).unwrap();
        let mut file = RotatingFile::new(&dir.join("prod.log"), 1).unwrap();

        file.write_all(b"2023-11-14\nfirst\n").unwrap();
        assert!(old.is_dir());
        // The deletion can succeed now: the next write of the day retries it.
        fs::remove_dir(&old).unwrap();
        fs::write(&old, "").unwrap();
        file.write_all(b"2023-11-14\nsecond\n").unwrap();

        assert!(!old.exists());
        assert_eq!(
            fs::read_to_string(dir.join("prod-2023-11-14.log")).unwrap(),
            "first\nsecond\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
