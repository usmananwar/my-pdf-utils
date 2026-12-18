//! Background job bridge between worker threads and the UI thread.
//!
//! Long operations never run on the UI thread. [`JobManager::spawn`] starts a
//! worker with a [`JobContext`] that streams progress events back over a
//! channel; [`JobManager::poll`] drains those events without blocking, so a
//! frame can never wait on a job. Cancellation is cooperative: the UI sets an
//! atomic flag ([`JobManager::request_cancel`]) and the worker acknowledges by
//! reporting [`JobEvent::Cancelled`], which the manager records with a
//! timestamp so the one-second acknowledgement budget is testable.
//!
//! Events carry their [`JobId`]; events for unknown or already-finished jobs
//! are counted as stale and dropped instead of corrupting state.
//!
//! The model is toolkit-independent and tested with synthetic jobs only.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// Stable identifier of one spawned job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(u64);

impl JobId {
    /// Raw numeric value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Lifecycle state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobStatus {
    /// Worker is running.
    Running,
    /// Cancellation was requested; waiting for the worker to acknowledge.
    Cancelling,
    /// Worker acknowledged cancellation.
    Cancelled,
    /// Worker finished successfully.
    Succeeded,
    /// Worker reported a failure.
    Failed,
}

impl JobStatus {
    /// Whether the job reached a final state.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Cancelled | Self::Succeeded | Self::Failed)
    }

    /// Whether the job still occupies the worker (running or winding down).
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }
}

/// Progress of a running job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JobProgress {
    /// No measurable total yet.
    #[default]
    Indeterminate,
    /// Measured progress.
    Determinate {
        /// Completed units.
        done: u32,
        /// Total units.
        total: u32,
    },
}

impl JobProgress {
    /// Fraction completed in `0.0..=1.0`, when determinate.
    #[must_use]
    pub fn fraction(self) -> Option<f32> {
        match self {
            Self::Determinate { done, total } if total > 0 => Some(ratio(done, total)),
            Self::Indeterminate | Self::Determinate { .. } => None,
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn ratio(done: u32, total: u32) -> f32 {
    // Progress counters fit comfortably in f32's exact integer range.
    done.min(total) as f32 / total as f32
}

/// Events sent by a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEvent {
    /// Determinate progress update.
    Progress {
        /// Owning job.
        id: JobId,
        /// Completed units.
        done: u32,
        /// Total units.
        total: u32,
    },
    /// Switch to indeterminate progress.
    Indeterminate {
        /// Owning job.
        id: JobId,
    },
    /// Free-form status line.
    Message {
        /// Owning job.
        id: JobId,
        /// Text to show (already localized by the caller).
        message: String,
    },
    /// The worker finished successfully.
    Succeeded {
        /// Owning job.
        id: JobId,
    },
    /// The worker acknowledged cancellation.
    Cancelled {
        /// Owning job.
        id: JobId,
    },
    /// The worker failed.
    Failed {
        /// Owning job.
        id: JobId,
        /// Plain-language detail.
        detail: String,
    },
}

impl JobEvent {
    /// Owning job id.
    #[must_use]
    pub fn id(&self) -> JobId {
        match self {
            Self::Progress { id, .. }
            | Self::Indeterminate { id }
            | Self::Message { id, .. }
            | Self::Succeeded { id }
            | Self::Cancelled { id }
            | Self::Failed { id, .. } => *id,
        }
    }
}

/// Snapshot of one job.
#[derive(Debug)]
pub struct Job {
    id: JobId,
    label: String,
    status: JobStatus,
    progress: JobProgress,
    message: Option<String>,
    started_at: Instant,
    finished_at: Option<Instant>,
    cancel_requested_at: Option<Instant>,
    cancel_acknowledged_at: Option<Instant>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    /// Job identifier.
    #[must_use]
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Human-readable label chosen when the job was spawned.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Current lifecycle state.
    #[must_use]
    pub fn status(&self) -> JobStatus {
        self.status
    }

    /// Current progress.
    #[must_use]
    pub fn progress(&self) -> JobProgress {
        self.progress
    }

    /// Latest status message, if any.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Time since the job started (or total run time once finished).
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.finished_at
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.started_at)
    }

    /// When cancellation was requested.
    #[must_use]
    pub fn cancel_requested_at(&self) -> Option<Instant> {
        self.cancel_requested_at
    }

    /// When the worker acknowledged cancellation.
    #[must_use]
    pub fn cancel_acknowledged_at(&self) -> Option<Instant> {
        self.cancel_acknowledged_at
    }

    /// Time from cancel request to acknowledgement.
    #[must_use]
    pub fn cancel_latency(&self) -> Option<Duration> {
        match (self.cancel_requested_at, self.cancel_acknowledged_at) {
            (Some(requested), Some(acknowledged)) => {
                Some(acknowledged.saturating_duration_since(requested))
            }
            _ => None,
        }
    }
}

/// Worker-side handle for reporting progress and observing cancellation.
#[derive(Debug)]
pub struct JobContext {
    id: JobId,
    cancel: Arc<AtomicBool>,
    events: mpsc::Sender<JobEvent>,
}

impl JobContext {
    /// Owning job id.
    #[must_use]
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Whether the UI asked this job to stop.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Report determinate progress.
    pub fn progress(&self, done: u32, total: u32) {
        self.send(JobEvent::Progress {
            id: self.id,
            done,
            total,
        });
    }

    /// Report indeterminate progress.
    pub fn indeterminate(&self) {
        self.send(JobEvent::Indeterminate { id: self.id });
    }

    /// Report a status line.
    pub fn message(&self, message: impl Into<String>) {
        self.send(JobEvent::Message {
            id: self.id,
            message: message.into(),
        });
    }

    /// Report success and finish the job.
    pub fn succeed(self) {
        self.send(JobEvent::Succeeded { id: self.id });
    }

    /// Acknowledge cancellation and finish the job.
    pub fn cancelled(self) {
        self.send(JobEvent::Cancelled { id: self.id });
    }

    /// Report failure and finish the job.
    pub fn fail(self, detail: impl Into<String>) {
        self.send(JobEvent::Failed {
            id: self.id,
            detail: detail.into(),
        });
    }

    fn send(&self, event: JobEvent) {
        // The receiver may be gone (window closed); that is not an error the
        // worker can act on.
        let _ = self.events.send(event);
    }
}

/// Summary of one [`JobManager::poll`] call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PollSummary {
    /// Events applied to live jobs.
    pub updated: usize,
    /// Events dropped because their job was unknown or finished.
    pub stale: usize,
}

/// Owner of all jobs and the receiving end of their event channel.
#[derive(Debug)]
pub struct JobManager {
    next_id: u64,
    sender: mpsc::Sender<JobEvent>,
    receiver: mpsc::Receiver<JobEvent>,
    jobs: BTreeMap<JobId, Job>,
    stale_events: u64,
}

impl Default for JobManager {
    fn default() -> Self {
        Self::new()
    }
}

impl JobManager {
    /// An empty manager.
    #[must_use]
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            next_id: 0,
            sender,
            receiver,
            jobs: BTreeMap::new(),
            stale_events: 0,
        }
    }

    /// Start `work` on a worker thread and track it as a job.
    ///
    /// The worker gets a [`JobContext`] and must call exactly one of
    /// [`JobContext::succeed`], [`JobContext::cancelled`], or
    /// [`JobContext::fail`] when it stops. It should check
    /// [`JobContext::is_cancelled`] at least every few hundred milliseconds.
    ///
    /// Returns the new job id. If the thread cannot be spawned the job is
    /// recorded as failed instead of panicking.
    pub fn spawn(
        &mut self,
        label: impl Into<String>,
        work: impl FnOnce(JobContext) + Send + 'static,
    ) -> JobId {
        let id = JobId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.jobs.insert(
            id,
            Job {
                id,
                label: label.into(),
                status: JobStatus::Running,
                progress: JobProgress::Indeterminate,
                message: None,
                started_at: Instant::now(),
                finished_at: None,
                cancel_requested_at: None,
                cancel_acknowledged_at: None,
                cancel: Arc::clone(&cancel),
            },
        );
        let context = JobContext {
            id,
            cancel,
            events: self.sender.clone(),
        };
        let spawned = std::thread::Builder::new()
            .name("mpdfu-job".to_owned())
            .spawn(move || work(context));
        if let Err(error) = spawned {
            if let Some(job) = self.jobs.get_mut(&id) {
                job.status = JobStatus::Failed;
                job.message = Some(error.to_string());
                job.finished_at = Some(Instant::now());
            }
        }
        id
    }

    /// Drain all pending events without blocking. Call once per frame.
    pub fn poll(&mut self) -> PollSummary {
        let mut summary = PollSummary::default();
        while let Ok(event) = self.receiver.try_recv() {
            if self.apply(event) {
                summary.updated = summary.updated.saturating_add(1);
            } else {
                summary.stale = summary.stale.saturating_add(1);
                self.stale_events = self.stale_events.saturating_add(1);
            }
        }
        summary
    }

    fn apply(&mut self, event: JobEvent) -> bool {
        let Some(job) = self.jobs.get_mut(&event.id()) else {
            return false;
        };
        if job.status.is_terminal() {
            return false;
        }
        match event {
            JobEvent::Progress { done, total, .. } => {
                job.progress = if total == 0 {
                    JobProgress::Indeterminate
                } else {
                    JobProgress::Determinate {
                        done: done.min(total),
                        total,
                    }
                };
            }
            JobEvent::Indeterminate { .. } => job.progress = JobProgress::Indeterminate,
            JobEvent::Message { message, .. } => job.message = Some(message),
            JobEvent::Succeeded { .. } => {
                job.status = JobStatus::Succeeded;
                job.finished_at = Some(Instant::now());
            }
            JobEvent::Cancelled { .. } => {
                let now = Instant::now();
                job.status = JobStatus::Cancelled;
                job.finished_at = Some(now);
                job.cancel_acknowledged_at = Some(now);
            }
            JobEvent::Failed { detail, .. } => {
                job.status = JobStatus::Failed;
                job.message = Some(detail);
                job.finished_at = Some(Instant::now());
            }
        }
        true
    }

    /// Ask a running job to stop. Returns `false` when it is unknown or
    /// already finished. Never blocks.
    pub fn request_cancel(&mut self, id: JobId) -> bool {
        let Some(job) = self.jobs.get_mut(&id) else {
            return false;
        };
        if !job.status.is_active() {
            return false;
        }
        job.status = JobStatus::Cancelling;
        if job.cancel_requested_at.is_none() {
            job.cancel_requested_at = Some(Instant::now());
        }
        job.cancel.store(true, Ordering::Relaxed);
        true
    }

    /// Look up a job.
    #[must_use]
    pub fn get(&self, id: JobId) -> Option<&Job> {
        self.jobs.get(&id)
    }

    /// All jobs, oldest id first.
    pub fn jobs(&self) -> impl Iterator<Item = &Job> {
        self.jobs.values()
    }

    /// Jobs that have not reached a terminal state.
    pub fn active_jobs(&self) -> impl Iterator<Item = &Job> {
        self.jobs.values().filter(|job| job.status.is_active())
    }

    /// Number of jobs still running or winding down.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active_jobs().count()
    }

    /// Remove terminal jobs; returns how many were removed.
    ///
    /// Late events for removed jobs are dropped as stale.
    pub fn clear_finished(&mut self) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|_, job| job.status.is_active());
        before.saturating_sub(self.jobs.len())
    }

    /// Total number of stale events dropped over this manager's lifetime.
    #[must_use]
    pub fn stale_events(&self) -> u64 {
        self.stale_events
    }
}

#[cfg(test)]
mod tests {
    use super::{Job, JobContext, JobManager, JobProgress, JobStatus};
    use std::time::{Duration, Instant};

    const ONE_SECOND: Duration = Duration::from_secs(1);
    const MAX_UI_BLOCK: Duration = Duration::from_millis(100);

    /// Poll like a UI frame would, without ever sleeping on this thread.
    fn wait_until(
        manager: &mut JobManager,
        budget: Duration,
        mut predicate: impl FnMut(&JobManager) -> bool,
    ) -> bool {
        let start = Instant::now();
        while start.elapsed() < budget {
            let poll_start = Instant::now();
            manager.poll();
            assert!(
                poll_start.elapsed() < MAX_UI_BLOCK,
                "poll blocked for {:?}",
                poll_start.elapsed()
            );
            if predicate(manager) {
                return true;
            }
            std::thread::yield_now();
        }
        false
    }

    #[test]
    fn progress_is_visible_within_one_second() {
        let mut manager = JobManager::new();
        let id = manager.spawn("synthetic", |ctx| {
            for step in 1..=20 {
                if ctx.is_cancelled() {
                    ctx.cancelled();
                    return;
                }
                ctx.progress(step, 20);
                std::thread::sleep(Duration::from_millis(5));
            }
            ctx.succeed();
        });

        let start = Instant::now();
        let saw_progress = wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(id)
                .is_some_and(|job| matches!(job.progress(), JobProgress::Determinate { .. }))
        });
        assert!(saw_progress, "no progress within one second");
        assert!(start.elapsed() < ONE_SECOND);

        assert!(wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(id)
                .is_some_and(|job| job.status() == JobStatus::Succeeded)
        }));
    }

    #[test]
    fn cancel_is_acknowledged_within_one_second() {
        let mut manager = JobManager::new();
        let id = manager.spawn("cancellable", |ctx| {
            let mut step = 0_u32;
            loop {
                if ctx.is_cancelled() {
                    ctx.cancelled();
                    return;
                }
                step = step.saturating_add(1);
                ctx.progress(step, u32::MAX);
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        // Wait until the worker is demonstrably running.
        assert!(wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(id)
                .is_some_and(|job| job.progress().fraction().is_some())
        }));

        assert!(manager.request_cancel(id));
        assert_eq!(
            manager.get(id).map(Job::status),
            Some(JobStatus::Cancelling)
        );

        assert!(wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(id)
                .is_some_and(|job| job.status() == JobStatus::Cancelled)
        }));
        let latency = manager.get(id).and_then(Job::cancel_latency);
        assert!(latency.is_some(), "acknowledgement time must be recorded");
        assert!(latency.is_some_and(|latency| latency < ONE_SECOND));
        assert!(
            !manager.request_cancel(id),
            "finished jobs cannot be cancelled"
        );
    }

    #[test]
    fn stale_events_are_dropped() {
        let mut manager = JobManager::new();
        let id = manager.spawn("quick", JobContext::succeed);
        assert!(wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(id)
                .is_some_and(|job| job.status() == JobStatus::Succeeded)
        }));
        assert_eq!(manager.clear_finished(), 1);
        assert!(manager.get(id).is_none());

        // A late event for the removed job arrives: it must not resurrect it.
        let _ = manager.sender.send(super::JobEvent::Progress {
            id,
            done: 1,
            total: 2,
        });
        let summary = manager.poll();
        assert_eq!(summary.stale, 1);
        assert_eq!(summary.updated, 0);
        assert_eq!(manager.stale_events(), 1);
        assert!(manager.get(id).is_none());
    }

    #[test]
    fn indeterminate_and_message_events_update_the_job() {
        let mut manager = JobManager::new();
        let id = manager.spawn("messaging", |ctx| {
            ctx.indeterminate();
            ctx.message("halfway");
            ctx.fail("synthetic failure");
        });
        assert!(wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(id)
                .is_some_and(|job| job.status() == JobStatus::Failed)
        }));
        let job = manager.get(id);
        assert!(job.is_some());
        if let Some(job) = job {
            assert_eq!(job.progress(), JobProgress::Indeterminate);
            assert_eq!(job.message(), Some("synthetic failure"));
            assert!(job.elapsed() >= Duration::ZERO);
        }
    }

    #[test]
    fn zero_total_progress_stays_indeterminate() {
        let mut manager = JobManager::new();
        let id = manager.spawn("zero", |ctx| {
            ctx.progress(5, 0);
            ctx.succeed();
        });
        assert!(wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(id)
                .is_some_and(|job| job.status() == JobStatus::Succeeded)
        }));
        assert_eq!(
            manager.get(id).map(Job::progress),
            Some(JobProgress::Indeterminate)
        );
    }

    #[test]
    fn progress_fraction_is_clamped() {
        assert_eq!(JobProgress::Indeterminate.fraction(), None);
        assert_eq!(
            JobProgress::Determinate { done: 5, total: 10 }.fraction(),
            Some(0.5)
        );
        assert_eq!(
            JobProgress::Determinate {
                done: 99,
                total: 10
            }
            .fraction(),
            Some(1.0)
        );
        assert_eq!(
            JobProgress::Determinate { done: 1, total: 0 }.fraction(),
            None
        );
    }

    #[test]
    fn several_jobs_are_tracked_independently() {
        let mut manager = JobManager::new();
        let first = manager.spawn("first", |ctx| {
            std::thread::sleep(Duration::from_millis(20));
            ctx.succeed();
        });
        let second = manager.spawn("second", |ctx| {
            std::thread::sleep(Duration::from_millis(20));
            ctx.succeed();
        });
        assert_eq!(manager.active_count(), 2);
        assert!(wait_until(&mut manager, ONE_SECOND, |m| {
            m.get(first)
                .is_some_and(|job| job.status() == JobStatus::Succeeded)
                && m.get(second)
                    .is_some_and(|job| job.status() == JobStatus::Succeeded)
        }));
        assert_eq!(manager.active_count(), 0);
        assert_eq!(manager.jobs().count(), 2);
    }

    /// Headless UI-stall instrumentation, ignored during normal CI. The
    /// harness sets `MPDFU_BENCH_PDF` (500 MB fixture) and `MPDFU_BENCH_CLI`
    /// (release CLI); a real conversion runs on a `JobManager` worker while this
    /// thread drives egui frames and drains job events. The maximum poll and
    /// frame times are printed as `BENCH_UI_*` for the harness to parse.
    /// Interactive display composition remains a separate manual gate.
    #[test]
    #[ignore = "benchmark: drive headless UI frames during a real 500 MB conversion"]
    fn bench_ui_stall_during_conversion() {
        let Ok(pdf) = std::env::var("MPDFU_BENCH_PDF") else {
            return;
        };
        let cli = std::env::var("MPDFU_BENCH_CLI").unwrap_or_default();
        let out = std::env::temp_dir().join(format!("mpdfu-ui-stall-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&out);
        let mut manager = JobManager::new();
        let pdf_path = pdf.clone();
        let out_path = out.clone();
        manager.spawn("500mb conversion", move |ctx| {
            if cli.is_empty() {
                ctx.fail("MPDFU_BENCH_CLI not set");
                return;
            }
            let status = std::process::Command::new(&cli)
                .args(["convert", "pdfa"])
                .arg(&pdf_path)
                .args(["--pdfa-profile", "2b", "--out", "ui-stall.pdf", "--out-dir"])
                .arg(&out_path)
                .args(["--overwrite", "--json"])
                .current_dir(&out_path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            match status {
                Ok(state) if state.success() => ctx.succeed(),
                Ok(state) => ctx.fail(format!("conversion exit {state}")),
                Err(error) => ctx.fail(error.to_string()),
            }
        });

        let context = eframe::egui::Context::default();
        let mut max_poll_ms = 0.0_f64;
        let mut max_frame_ms = 0.0_f64;
        let mut frames = 0_u64;
        let started = Instant::now();
        while manager.active_count() > 0 && started.elapsed() < Duration::from_secs(240) {
            let poll_start = Instant::now();
            manager.poll();
            max_poll_ms = max_poll_ms.max(poll_start.elapsed().as_secs_f64() * 1000.0);
            let frame_start = Instant::now();
            let _ = context.run(eframe::egui::RawInput::default(), |ctx| {
                eframe::egui::CentralPanel::default().show(ctx, |ui| {
                    ui.label("headless UI frame during conversion");
                });
            });
            max_frame_ms = max_frame_ms.max(frame_start.elapsed().as_secs_f64() * 1000.0);
            frames += 1;
            std::thread::yield_now();
        }
        let _ = std::fs::remove_dir_all(&out);
        println!("BENCH_UI_STALL_MAX_MS={max_poll_ms:.3}");
        println!("BENCH_UI_FRAME_MAX_MS={max_frame_ms:.3}");
        println!("BENCH_UI_FRAMES={frames}");
    }
}
