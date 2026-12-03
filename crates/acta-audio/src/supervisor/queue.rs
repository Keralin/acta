//! Cola de procesado en segundo plano. Un trabajo cada vez, en orden de
//! llegada; NUNCA bloquea una grabación nueva (el supervisor solo encola).

use super::{Msg, SupervisorEvent};
use acta_core::api::MeetingUpdated;
use acta_core::ids::MeetingId;
use acta_core::library::{MeetingPatch, MeetingStatus, MeetingStore};
use acta_core::processing::{ProcessingPipeline, ProcessingProgress, ProcessingStep, ProgressSink};
use acta_core::recording::SessionEvent;
use acta_core::PortResult;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::oneshot;

/// Tope de espera al cancelar: si el paso en marcha no suelta a tiempo se
/// sigue con el borrado (la app ignora después el `NotFound` de esa reunión).
const CANCEL_WAIT: Duration = Duration::from_secs(5);

pub(crate) struct Job {
    pub meeting_id: MeetingId,
    pub steps: Vec<ProcessingStep>,
}

enum Cmd {
    Enqueue(Job),
    Cancel { meeting_id: MeetingId, done: oneshot::Sender<()> },
}

#[derive(Clone)]
pub(crate) struct Queue {
    tx: UnboundedSender<Cmd>,
}

impl Queue {
    pub fn enqueue(&self, meeting_id: MeetingId, steps: Vec<ProcessingStep>) {
        if self.tx.send(Cmd::Enqueue(Job { meeting_id, steps })).is_err() {
            tracing::error!(%meeting_id, "la cola de procesado está cerrada");
        }
    }

    /// Quita el trabajo pendiente o corta el activo (soltar el future mata los
    /// procesos hijos por `kill_on_drop`) y espera, como mucho `CANCEL_WAIT`,
    /// a que la cola lo dé por parado.
    pub async fn cancel(&self, meeting_id: MeetingId) {
        let (done, wait) = oneshot::channel();
        if self.tx.send(Cmd::Cancel { meeting_id, done }).is_err() {
            return;
        }
        if tokio::time::timeout(CANCEL_WAIT, wait).await.is_err() {
            tracing::warn!(%meeting_id, "el procesado no paró a tiempo; se sigue con el borrado");
        }
    }
}

struct Sink {
    meeting_id: MeetingId,
    events: broadcast::Sender<SupervisorEvent>,
    actor: UnboundedSender<Msg>,
    last: Mutex<Option<ProcessingStep>>,
}

impl ProgressSink for Sink {
    fn progress(&self, meeting_id: MeetingId, step: ProcessingStep, fraction: f32) {
        let _ = self.events.send(SupervisorEvent::Processing(ProcessingProgress {
            meeting_id,
            step,
            fraction: fraction.clamp(0.0, 1.0),
        }));
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if *last != Some(step) {
            *last = Some(step);
            let _ = self.actor.send(Msg::Processing(SessionEvent::ProcessingProgress {
                meeting_id: self.meeting_id,
                step,
            }));
        }
    }
}

async fn set_status(
    store: &Arc<dyn MeetingStore>,
    events: &broadcast::Sender<SupervisorEvent>,
    id: MeetingId,
    status: MeetingStatus,
    error: Option<String>,
) {
    let patch = MeetingPatch {
        status: Some(status),
        error: Some(error),
        ..MeetingPatch::default()
    };
    match store.patch_meeting(id, patch).await {
        Ok(m) => {
            let _ = events.send(SupervisorEvent::MeetingUpdated(MeetingUpdated {
                meeting_id: id,
                status,
                title: m.title,
            }));
        }
        Err(e) => tracing::warn!(%id, "no se pudo actualizar el estado de la reunión: {e}"),
    }
}

struct Run {
    meeting_id: MeetingId,
    fut: Pin<Box<dyn Future<Output = PortResult<()>> + Send>>,
}

async fn start_job(
    store: &Arc<dyn MeetingStore>,
    pipeline: &Arc<dyn ProcessingPipeline>,
    events: &broadcast::Sender<SupervisorEvent>,
    actor: &UnboundedSender<Msg>,
    job: Job,
) -> Run {
    let id = job.meeting_id;
    set_status(store, events, id, MeetingStatus::Processing, None).await;
    let sink = Sink {
        meeting_id: id,
        events: events.clone(),
        actor: actor.clone(),
        last: Mutex::new(None),
    };
    let steps = if job.steps.is_empty() {
        ProcessingStep::ORDER[1..].to_vec()
    } else {
        job.steps
    };
    let pipeline = pipeline.clone();
    Run {
        meeting_id: id,
        fut: Box::pin(async move { pipeline.run(id, &steps, &sink).await }),
    }
}

enum Step {
    Cmd(Option<Cmd>),
    Done(MeetingId, PortResult<()>),
}

pub(crate) fn spawn_queue(
    store: Arc<dyn MeetingStore>,
    pipeline: Arc<dyn ProcessingPipeline>,
    events: broadcast::Sender<SupervisorEvent>,
    actor: UnboundedSender<Msg>,
) -> Queue {
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    tokio::spawn(async move {
        let mut pending: VecDeque<Job> = VecDeque::new();
        let mut run: Option<Run> = None;
        loop {
            if run.is_none()
                && let Some(job) = pending.pop_front()
            {
                run = Some(start_job(&store, &pipeline, &events, &actor, job).await);
                continue;
            }
            let step = match run.as_mut() {
                Some(r) => tokio::select! {
                    biased;
                    cmd = rx.recv() => Step::Cmd(cmd),
                    out = &mut r.fut => Step::Done(r.meeting_id, out),
                },
                None => Step::Cmd(rx.recv().await),
            };
            match step {
                Step::Done(id, Ok(())) => {
                    run = None;
                    set_status(&store, &events, id, MeetingStatus::Ready, None).await;
                    let _ = actor.send(Msg::Processing(SessionEvent::ProcessingFinished { meeting_id: id }));
                }
                Step::Done(id, Err(e)) => {
                    run = None;
                    let error = match e {
                        acta_core::PortError::Internal(m) => m,
                        other => other.to_string(),
                    };
                    tracing::error!(%id, "procesado fallido: {error}");
                    set_status(&store, &events, id, MeetingStatus::Failed, Some(error.clone())).await;
                    let _ = actor.send(Msg::Processing(SessionEvent::ProcessingFailed { meeting_id: id, error }));
                }
                Step::Cmd(Some(Cmd::Enqueue(job))) => pending.push_back(job),
                Step::Cmd(Some(Cmd::Cancel { meeting_id, done })) => {
                    // Puede estar a la vez en marcha y otra vez en espera («Reintentar»).
                    pending.retain(|j| j.meeting_id != meeting_id);
                    if run.as_ref().is_some_and(|r| r.meeting_id == meeting_id) {
                        // Soltar el future corta el paso en marcha (kill_on_drop).
                        run = None;
                    }
                    // La máquina lo ignora si esa reunión ya no era la actual.
                    let _ = actor.send(Msg::Processing(SessionEvent::ProcessingCancelled { meeting_id }));
                    let _ = done.send(());
                }
                // Sin emisor no habrá más trabajos: se termina la tarea.
                Step::Cmd(None) => break,
            }
        }
    });
    Queue { tx }
}
