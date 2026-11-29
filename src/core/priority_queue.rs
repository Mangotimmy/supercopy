//! Priority transfer queue with drag-reorder and per-job pause/resume (Feature #12).
//!
//! UI-free multi-job queue that tracks queued transfer jobs with priority tiers (`High`,
//! `Normal`, `Low`), explicit drag-and-drop ordering within/across priorities, per-job pause/resume,
//! cancellation, and simple persistence.

use std::fs;
use std::path::Path;

use crate::core::types::TransferMode;

/// Scheduling priority for a queued transfer job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum JobPriority {
    Low = 0,
    Normal = 1,
    High = 2,
}

impl JobPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            JobPriority::Low => "low",
            JobPriority::Normal => "normal",
            JobPriority::High => "high",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "high" => JobPriority::High,
            "low" => JobPriority::Low,
            _ => JobPriority::Normal,
        }
    }
}

/// Lifecycle status of a queued transfer job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedJobStatus {
    Pending,
    Paused,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl QueuedJobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            QueuedJobStatus::Pending => "pending",
            QueuedJobStatus::Paused => "paused",
            QueuedJobStatus::Running => "running",
            QueuedJobStatus::Completed => "completed",
            QueuedJobStatus::Failed => "failed",
            QueuedJobStatus::Cancelled => "cancelled",
        }
    }
}

/// One transfer job managed by [`PriorityJobQueue`].
#[derive(Debug, Clone)]
pub struct QueuedTransferJob {
    pub id: u64,
    pub name: String,
    pub sources: Vec<String>,
    pub destination: String,
    pub mode: TransferMode,
    pub priority: JobPriority,
    pub status: QueuedJobStatus,
}

/// Multi-job priority queue with drag-reorder and per-job pause/resume.
#[derive(Debug, Default)]
pub struct PriorityJobQueue {
    next_id: u64,
    jobs: Vec<QueuedTransferJob>,
}

impl PriorityJobQueue {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            jobs: Vec::new(),
        }
    }

    /// Enqueues a new transfer job and returns its assigned unique ID.
    pub fn enqueue(
        &mut self,
        name: impl Into<String>,
        sources: Vec<String>,
        destination: impl Into<String>,
        mode: TransferMode,
        priority: JobPriority,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push(QueuedTransferJob {
            id,
            name: name.into(),
            sources,
            destination: destination.into(),
            mode,
            priority,
            status: QueuedJobStatus::Pending,
        });
        id
    }

    /// Returns a read-only view of all jobs in current display order.
    pub fn jobs(&self) -> &[QueuedTransferJob] {
        &self.jobs
    }

    /// Moves the job at `from_index` to `to_index` (drag-and-drop reorder).
    /// Returns `true` if the move occurred.
    pub fn reorder(&mut self, from_index: usize, to_index: usize) -> bool {
        if from_index >= self.jobs.len() || to_index >= self.jobs.len() || from_index == to_index {
            return false;
        }
        let job = self.jobs.remove(from_index);
        self.jobs.insert(to_index, job);
        true
    }

    /// Updates a job's priority by ID.
    pub fn set_priority(&mut self, id: u64, priority: JobPriority) -> bool {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.priority = priority;
            true
        } else {
            false
        }
    }

    /// Pauses a pending or running job by ID.
    pub fn pause_job(&mut self, id: u64) -> bool {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if matches!(job.status, QueuedJobStatus::Pending | QueuedJobStatus::Running) {
                job.status = QueuedJobStatus::Paused;
                return true;
            }
        }
        false
    }

    /// Resumes a paused job back to `Pending`.
    pub fn resume_job(&mut self, id: u64) -> bool {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if job.status == QueuedJobStatus::Paused {
                job.status = QueuedJobStatus::Pending;
                return true;
            }
        }
        false
    }

    /// Cancels a job by ID.
    pub fn cancel_job(&mut self, id: u64) -> bool {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if !matches!(
                job.status,
                QueuedJobStatus::Completed | QueuedJobStatus::Cancelled
            ) {
                job.status = QueuedJobStatus::Cancelled;
                return true;
            }
        }
        false
    }

    /// Marks a job as completed or failed.
    pub fn finish_job(&mut self, id: u64, succeeded: bool) -> bool {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.status = if succeeded {
                QueuedJobStatus::Completed
            } else {
                QueuedJobStatus::Failed
            };
            true
        } else {
            false
        }
    }

    /// Selects the highest-priority `Pending` job (breaking ties by current queue order),
    /// transitions it to `Running`, and returns a clone.
    pub fn take_next_runnable(&mut self) -> Option<QueuedTransferJob> {
        let best_idx = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| j.status == QueuedJobStatus::Pending)
            .max_by(|(idx_a, a), (idx_b, b)| {
                a.priority.cmp(&b.priority).then_with(|| idx_b.cmp(idx_a))
            })
            .map(|(idx, _)| idx)?;
        self.jobs[best_idx].status = QueuedJobStatus::Running;
        Some(self.jobs[best_idx].clone())
    }

    /// Removes all completed/cancelled/failed jobs from the queue.
    pub fn prune_finished(&mut self) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|j| {
            matches!(
                j.status,
                QueuedJobStatus::Pending | QueuedJobStatus::Paused | QueuedJobStatus::Running
            )
        });
        before - self.jobs.len()
    }

    /// Persists the queue state to a TSV file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let mut out = String::new();
        for job in &self.jobs {
            let srcs = job.sources.join("|").replace(['\t', '\r', '\n'], " ");
            let name = job.name.replace(['\t', '\r', '\n'], " ");
            let dst = job.destination.replace(['\t', '\r', '\n'], " ");
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                job.id,
                name,
                job.priority.as_str(),
                job.status.as_str(),
                dst,
                srcs
            ));
        }
        fs::write(path, out).map_err(|e| format!("failed to write queue: {e}"))
    }
}
