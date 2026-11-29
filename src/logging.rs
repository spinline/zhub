//! Logging: stderr or a rotating file, plus the recent lines in memory
//! for the UI's log viewer. The filter can be changed while running.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::Serialize;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, Registry, reload};

/// Lines kept for the UI
const KEEP_LINES: usize = 1000;
const MAX_LOG_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub id: u64,
    pub text: String,
}

/// The kept lines and the last id given (32-bit MIPS has no 64-bit atomics)
#[derive(Default)]
pub struct Buffer {
    lines: Mutex<(VecDeque<Line>, u64)>,
}

impl Buffer {
    fn push(&self, text: &str) {
        let mut guard = self.lines.lock().unwrap();
        let (lines, last_id) = &mut *guard;
        for text in text.lines().filter(|l| !l.is_empty()) {
            *last_id += 1;
            let id = *last_id;
            if lines.len() == KEEP_LINES {
                lines.pop_front();
            }
            lines.push_back(Line { id, text: text.to_owned() });
        }
    }

    /// Lines after `after` (0: all kept lines), at most `limit` of the newest
    pub fn since(&self, after: u64, limit: usize) -> Vec<Line> {
        let guard = self.lines.lock().unwrap();
        let newer: Vec<_> = guard.0.iter().filter(|l| l.id > after).cloned().collect();
        let skip = newer.len().saturating_sub(limit);
        newer.into_iter().skip(skip).collect()
    }
}

struct RotatingFile {
    path: PathBuf,
    previous: PathBuf,
    file: File,
    bytes: u64,
    failed: bool,
}

fn open_log(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).mode(0o600).open(path)
}

impl RotatingFile {
    fn open(path: &Path) -> io::Result<Self> {
        let mut previous = path.as_os_str().to_owned();
        previous.push(".1");
        let file = open_log(path)?;
        let bytes = file.metadata()?.len();
        Ok(Self { path: path.to_owned(), previous: previous.into(), file, bytes, failed: false })
    }

    fn append(&mut self, text: &[u8]) -> io::Result<()> {
        let text = if text.len() as u64 > MAX_LOG_BYTES {
            b"[Log entry exceeded the file size limit]\n".as_slice()
        } else {
            text
        };
        if self.bytes + text.len() as u64 > MAX_LOG_BYTES {
            // Create the new file first so an open error leaves the current log intact.
            let mut next = self.path.as_os_str().to_owned();
            next.push(".next");
            let next = PathBuf::from(next);
            let file = OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&next)?;
            fs::rename(&self.path, &self.previous)?;
            if let Err(error) = fs::rename(&next, &self.path) {
                fs::rename(&self.previous, &self.path)?;
                return Err(error);
            }
            self.file = file;
            self.bytes = 0;
        }
        let result = self.file.write_all(text);
        if result.is_ok() {
            self.bytes += text.len() as u64;
        } else if let Ok(metadata) = self.file.metadata() {
            self.bytes = metadata.len();
        }
        result
    }
}

/// Writes each complete event to the output and the UI buffer.
struct Tee {
    buffer: Arc<Buffer>,
    file: Option<Mutex<RotatingFile>>,
}

struct TeeWriter<'a> {
    tee: &'a Tee,
    text: Vec<u8>,
}

impl Write for TeeWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.text.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for TeeWriter<'_> {
    fn drop(&mut self) {
        if self.text.is_empty() {
            return;
        }
        self.tee.buffer.push(&String::from_utf8_lossy(&self.text));
        if let Some(file) = &self.tee.file {
            let mut file = file.lock().unwrap();
            match file.append(&self.text) {
                Ok(()) => file.failed = false,
                Err(error) if !file.failed => {
                    file.failed = true;
                    let _ = writeln!(io::stderr(), "Cannot write log {}: {error}", file.path.display());
                }
                Err(_) => {}
            }
        } else {
            let _ = io::stderr().write_all(&self.text);
        }
    }
}

impl<'a> MakeWriter<'a> for Tee {
    type Writer = TeeWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        TeeWriter {
            tee: self,
            text: Vec::new(),
        }
    }
}

pub struct Logging {
    pub buffer: Arc<Buffer>,
    filter: reload::Handle<EnvFilter, Registry>,
    current: Mutex<String>,
}

impl Logging {
    /// Installs the global subscriber with the given filter (e.g. "info,ziggurat_driver=warn")
    pub fn init(filter: &str, ansi: bool, log_path: Option<&Path>) -> Result<Arc<Self>> {
        let parsed = EnvFilter::try_new(filter).with_context(|| format!("invalid log level: {filter}"))?;
        let (layer, handle) = reload::Layer::new(parsed);
        let buffer = Arc::new(Buffer::default());
        let file = log_path.map(|path| {
            RotatingFile::open(path).with_context(|| format!("cannot open log {}", path.display()))
        }).transpose()?.map(Mutex::new);
        tracing_subscriber::registry()
            .with(layer)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(ansi)
                    .with_writer(Tee { buffer: buffer.clone(), file }),
            )
            .init();
        Ok(Arc::new(Self {
            buffer,
            filter: handle,
            current: Mutex::new(filter.to_owned()),
        }))
    }

    pub fn level(&self) -> String {
        self.current.lock().unwrap().clone()
    }

    pub fn set_level(&self, filter: &str) -> Result<()> {
        let parsed = EnvFilter::try_new(filter).with_context(|| format!("invalid log level: {filter}"))?;
        self.filter.reload(parsed).context("cannot change the log level")?;
        *self.current.lock().unwrap() = filter.to_owned();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_a_live_log_and_keeps_only_the_previous_file() {
        let dir = std::env::temp_dir().join(format!("zhub-log-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("zhub.log");
        let previous = dir.join("zhub.log.1");
        fs::write(&path, vec![b'a'; MAX_LOG_BYTES as usize]).unwrap();
        fs::write(&previous, b"old generation").unwrap();

        let mut log = RotatingFile::open(&path).unwrap();
        log.append(b"first\n").unwrap();
        log.append(b"second\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first\nsecond\n");
        assert_eq!(fs::metadata(&previous).unwrap().len(), MAX_LOG_BYTES);

        log.append(&vec![b'b'; MAX_LOG_BYTES as usize]).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_LOG_BYTES);
        assert_eq!(fs::read(&previous).unwrap(), b"first\nsecond\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn buffer_keeps_the_newest_lines() {
        let buffer = Buffer::default();
        for i in 0..KEEP_LINES + 5 {
            buffer.push(&format!("line {i}\n"));
        }
        let all = buffer.since(0, usize::MAX);
        assert_eq!(all.len(), KEEP_LINES);
        assert_eq!(all[0].text, "line 5");
        let last = all.last().unwrap().id;
        assert!(buffer.since(last, 10).is_empty());
        assert_eq!(buffer.since(last - 2, 10).len(), 2);
        // A limit returns the newest lines
        assert_eq!(buffer.since(0, 3)[2].id, last);
    }

    #[test]
    fn one_write_may_hold_several_lines() {
        let buffer = Buffer::default();
        buffer.push("a\nb\n\nc");
        let texts: Vec<_> = buffer.since(0, 10).into_iter().map(|l| l.text).collect();
        assert_eq!(texts, ["a", "b", "c"]);
    }
}
