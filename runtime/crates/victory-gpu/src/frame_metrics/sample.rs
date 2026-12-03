use super::{SAMPLING, STATE};
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Once, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const QUEUE_CAPACITY: usize = 2_048;
const FINISH_TIMEOUT: Duration = Duration::from_secs(2);
static FINISH: Once = Once::new();

struct Row {
    ordinal: u64,
    title_frame: u64,
    end_us: u64,
    interval_us: u64,
}

struct CaptureEnd {
    last_ordinal: u64,
    dropped: u64,
}

pub(super) struct SampleSender {
    origin: Instant,
    origin_utc_us: u64,
    sender: SyncSender<Row>,
    end: Arc<OnceLock<CaptureEnd>>,
    dropped: u64,
}

impl SampleSender {
    pub(super) fn send(&mut self, ordinal: u64, title_frame: u64, now: Instant, interval_us: u64) {
        let end_us = self.origin_utc_us + now.duration_since(self.origin).as_micros() as u64;
        if self
            .sender
            .try_send(Row {
                ordinal,
                title_frame,
                end_us,
                interval_us,
            })
            .is_err()
        {
            self.dropped += 1;
        }
    }
}

/// Owns an opt-in native Present sample capture for the title run.
#[must_use = "dropping the capture stops sampling"]
pub struct FrameSamples(());

pub(super) struct Capture {
    pub(super) sender: SampleSender,
    finished: Receiver<()>,
    path: PathBuf,
}

impl FrameSamples {
    fn start(path: PathBuf) -> io::Result<Self> {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if state.samples.is_some() || state.presents != 0 || FINISH.is_completed() {
            return Err(io::Error::other(
                "frame samples must start before the first title Present",
            ));
        }
        let status = status_path(&path);
        if status.try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "frame sample status already exists",
            ));
        }
        let file = create_new(&path)?;
        let origin = Instant::now();
        let origin_utc_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_micros() as u64;
        let (sender, rows) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (done, finished) = mpsc::channel();
        let end = Arc::new(OnceLock::new());
        let writer_end = end.clone();
        let writer_path = path.clone();
        thread::Builder::new().name("victory-frame-samples".into()).spawn(move || {
            if let Err(error) = write_capture(file, &status, rows, &writer_end) {
                tracing::warn!(path = %writer_path.display(), %error, "could not finish frame sample capture");
            }
            let _ = done.send(());
        })?;
        state.samples = Some(Capture {
            sender: SampleSender {
                origin,
                origin_utc_us,
                sender,
                end,
                dropped: 0,
            },
            finished,
            path: path.clone(),
        });
        SAMPLING.store(true, Ordering::Release);
        tracing::info!(path = %path.display(), "recording native Present samples (VICTORY_FRAME_SAMPLES)");
        Ok(Self(()))
    }
}

impl Drop for FrameSamples {
    fn drop(&mut self) {
        finish_frame_samples();
    }
}

/// Stop sampling and give the buffered writer time to drain before worker shutdown.
pub fn finish_frame_samples() {
    FINISH.call_once(|| {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(Capture { sender, path, finished }) = state.samples.take() else {
            return;
        };
        SAMPLING.store(false, Ordering::Release);
        let dropped = sender.dropped;
        let last_ordinal = state.presents;
        drop(state);
        let _ = sender.end.set(CaptureEnd {
            last_ordinal,
            dropped,
        });
        // Disconnect only after publishing the final ordinal, including trailing drops.
        drop(sender);
        if dropped != 0 {
            tracing::warn!(path = %path.display(), dropped, "frame sample capture lost Present intervals");
        }
        if let Err(error) = finished.recv_timeout(FINISH_TIMEOUT) {
            tracing::warn!(path = %path.display(), %error, "frame sample writer did not finish at shutdown");
        }
    });
}

/// Start the CSV sampler selected by `VICTORY_FRAME_SAMPLES` before running the title.
pub fn start_frame_samples() -> Option<FrameSamples> {
    let path = PathBuf::from(std::env::var_os("VICTORY_FRAME_SAMPLES").filter(|p| !p.is_empty())?);
    match FrameSamples::start(path.clone()) {
        Ok(samples) => Some(samples),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not start frame sample capture");
            None
        }
    }
}

fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn status_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".status.json");
    PathBuf::from(name)
}

fn write_capture(
    file: File,
    status_path: &Path,
    rows: Receiver<Row>,
    end: &OnceLock<CaptureEnd>,
) -> io::Result<()> {
    let mut writer = BufWriter::new(file);
    writeln!(
        writer,
        "present_ordinal,title_frame,end_utc_unix_us,interval_us"
    )?;
    let mut samples_written = 0_u64;
    for Row {
        ordinal,
        title_frame,
        end_us,
        interval_us,
    } in rows
    {
        writeln!(writer, "{ordinal},{title_frame},{end_us},{interval_us}")?;
        samples_written += 1;
    }
    writer.flush()?;
    let end = end
        .get()
        .ok_or_else(|| io::Error::other("frame sample stream closed before its final ordinal"))?;
    writeln!(
        create_new(status_path)?,
        "{{\"last_present_ordinal\":{},\"samples_written\":{samples_written},\"samples_dropped\":{}}}",
        end.last_ordinal,
        end.dropped,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_samples_fail_when_output_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.csv");
        std::fs::write(&path, "original").unwrap();
        assert_eq!(
            create_new(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
    }

    #[test]
    fn frame_samples_publish_ordered_rows_and_trailing_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.csv");
        let status = status_path(&path);
        let (sender, rows) = mpsc::sync_channel(1);
        let now = Instant::now();
        let mut samples = SampleSender {
            sender,
            origin: now,
            origin_utc_us: 100,
            end: Arc::new(OnceLock::new()),
            dropped: 0,
        };
        samples.send(2, 7, now + Duration::from_micros(42), 42);
        samples.send(3, 8, now + Duration::from_micros(49), 7);
        assert_eq!(samples.dropped, 1);
        let end = samples.end.clone();
        assert!(
            end.set(CaptureEnd {
                last_ordinal: 3,
                dropped: samples.dropped
            })
            .is_ok()
        );
        drop(samples);
        write_capture(create_new(&path).unwrap(), &status, rows, &end).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "present_ordinal,title_frame,end_utc_unix_us,interval_us\n2,7,142,42\n",
        );
        assert_eq!(
            std::fs::read_to_string(status).unwrap(),
            "{\"last_present_ordinal\":3,\"samples_written\":1,\"samples_dropped\":1}\n",
        );
    }

    #[test]
    fn frame_samples_drain_on_title_shutdown() {
        const CHILD: &str = "VX_TEST_FRAME_SAMPLES_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let samples = start_frame_samples().unwrap();
            for _ in 0..4 {
                super::super::presented();
            }
            drop(samples);
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.csv");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "frame_metrics::sample::tests::frame_samples_drain_on_title_shutdown",
            ])
            .env(CHILD, "1")
            .env("VICTORY_FRAME_SAMPLES", &path)
            .env_remove("VICTORY_FRAME_METRICS")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let csv = std::fs::read_to_string(&path).unwrap();
        let ordinals: Vec<_> = csv
            .lines()
            .skip(1)
            .map(|line| line.split(',').next().unwrap())
            .collect();
        assert_eq!(ordinals, ["2", "3", "4"]);
        assert_eq!(
            std::fs::read_to_string(status_path(&path)).unwrap(),
            "{\"last_present_ordinal\":4,\"samples_written\":3,\"samples_dropped\":0}\n",
        );
    }
}
