//! Where profiles are kept: Symfony's `ProfilerStorageInterface` and
//! `FileProfilerStorage`.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::{Profile, ProfileSummary};

/// Keeps profiles and finds them by token. The methods block on I/O: the
/// profiler and `debug:profiler` call them on Tokio's blocking pool.
pub trait ProfilerStorage: Send + Sync {
    /// Stores `profile` and adds it to the index.
    fn write(&self, profile: &Profile) -> io::Result<()>;

    /// The profile of `token`; `None` when there is none.
    fn read(&self, token: &str) -> io::Result<Option<Profile>>;

    /// The latest `limit` profiles of the index, newest first.
    fn find(&self, limit: usize) -> io::Result<Vec<ProfileSummary>>;
}

/// One JSON file per profile, at `<dir>/<last 2 token chars>/<the 2
/// before>/<token>` as in Symfony, and an index of one JSON line per
/// profile, `<dir>/index.jsonl`, oldest first.
#[derive(Debug)]
pub struct FileProfilerStorage {
    dir: PathBuf,
    /// One index append at a time in this process.
    index: Mutex<()>,
}

/// Length of a profile token: 6 hexadecimal digits, as in Symfony.
pub(crate) const TOKEN_LEN: usize = 6;

/// Whether `token` has the form of a token, so it is safe in a path.
fn is_token(token: &str) -> bool {
    token.len() == TOKEN_LEN && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl FileProfilerStorage {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            index: Mutex::new(()),
        }
    }

    /// The directory profiles are written to.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, token: &str) -> PathBuf {
        self.dir
            .join(&token[TOKEN_LEN - 2..])
            .join(&token[TOKEN_LEN - 4..TOKEN_LEN - 2])
            .join(token)
    }

    fn index_file(&self) -> PathBuf {
        self.dir.join("index.jsonl")
    }
}

impl ProfilerStorage for FileProfilerStorage {
    fn write(&self, profile: &Profile) -> io::Result<()> {
        if !is_token(profile.token()) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("invalid profile token {:?}", profile.token()),
            ));
        }
        let file = self.file(profile.token());
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        // Written aside then renamed, so a reader never sees half a profile.
        let partial = file.with_extension("partial");
        fs::write(&partial, serde_json::to_vec(profile)?)?;
        fs::rename(&partial, &file)?;
        let mut line = serde_json::to_vec(&profile.summary())?;
        line.push(b'\n');
        let _lock = self.index.lock().unwrap_or_else(|e| e.into_inner());
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.index_file())?
            .write_all(&line)
    }

    fn read(&self, token: &str) -> io::Result<Option<Profile>> {
        if !is_token(token) {
            return Ok(None);
        }
        match fs::read(self.file(token)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn find(&self, limit: usize) -> io::Result<Vec<ProfileSummary>> {
        let index = match fs::read_to_string(self.index_file()) {
            Ok(index) => index,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        // A line cut by a crash is skipped.
        Ok(index
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str(line).ok())
            .take(limit)
            .collect())
    }
}
