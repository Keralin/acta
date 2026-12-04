//! `SpeakerNameSource` sobre el sidecar: `speakers.watch` + eventos
//! `speakers.roster` / `speakers.active` (AX sobre Teams). Si AX falla, el
//! sidecar no emite roster; a los 30 s avisa con `permissions.changed` y aquí
//! se traduce a `SpeakerSignal::AccessibilityMissing` (aviso de salud).

use crate::client::{SidecarClient, SidecarMessage};
use crate::protocol::{Command, Event, PermissionName, PermissionStatusName, SpeakersWatchArgs};
use crate::task::{Slot, spawn_stream};
use acta_core::detection::{MeetingApp, Participant, SpeakerNameSource, SpeakerSignal};
use acta_core::time::UnixMs;
use acta_core::{EventStream, PortResult};
use async_trait::async_trait;
use tokio::sync::broadcast::error::RecvError;

pub struct MacSpeakerNames {
    client: SidecarClient,
    task: Slot,
}

impl MacSpeakerNames {
    pub fn new(client: SidecarClient) -> Self {
        Self {
            client,
            task: Slot::default(),
        }
    }
}

fn map(event: Event, pid: i32, at: UnixMs) -> Option<SpeakerSignal> {
    match event {
        Event::SpeakersRoster(r) if r.pid == pid => Some(SpeakerSignal::Roster {
            participants: r
                .participants
                .into_iter()
                .map(|p| Participant {
                    name: p.name,
                    is_self: p.is_self,
                    muted: p.muted,
                })
                .collect(),
            at,
        }),
        Event::SpeakersActive(a) if a.pid == pid => Some(SpeakerSignal::Active { names: a.names, at }),
        // Comprobación del sidecar (no la de acta.app): tras 30 s sin AX.
        Event::PermissionsChanged(p)
            if p.kind == PermissionName::Accessibility && p.status != PermissionStatusName::Granted =>
        {
            Some(SpeakerSignal::AccessibilityMissing { at })
        }
        _ => None,
    }
}

#[async_trait]
impl SpeakerNameSource for MacSpeakerNames {
    async fn watch(&self, app: &MeetingApp) -> PortResult<EventStream<SpeakerSignal>> {
        self.task.cancel();
        let args = SpeakersWatchArgs {
            pid: app.pid,
            bundle_id: app.bundle_id.clone(),
        };
        let mut rx = self.client.subscribe();
        self.client.call(Command::SpeakersWatch(args.clone()), None).await?;
        let client = self.client.clone();
        let (stream, handle) = spawn_stream(move |tx| async move {
            loop {
                let sig = match rx.recv().await {
                    Ok(SidecarMessage::Event(env)) => match map(env.event, args.pid, UnixMs(env.ts)) {
                        Some(s) => s,
                        None => continue,
                    },
                    Ok(SidecarMessage::Restarted { .. }) => {
                        if let Err(e) = client.call(Command::SpeakersWatch(args.clone()), None).await {
                            tracing::warn!("speakers.watch after restart failed: {e}");
                        }
                        continue;
                    }
                    Ok(SidecarMessage::GaveUp { .. }) | Err(RecvError::Closed) => return,
                    Err(RecvError::Lagged(_)) => continue,
                };
                if tx.send(sig).await.is_err() {
                    return;
                }
            }
        });
        self.task.set(handle);
        Ok(stream)
    }

    async fn unwatch(&self) -> PortResult<()> {
        self.task.cancel();
        self.client.call(Command::SpeakersUnwatch, None).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{PermissionsChangedEvent, SpeakersActiveEvent};

    #[test]
    fn accessibility_denied_from_sidecar_becomes_a_health_signal() {
        let at = UnixMs(9);
        let sig = map(
            Event::PermissionsChanged(PermissionsChangedEvent {
                kind: PermissionName::Accessibility,
                status: PermissionStatusName::Denied,
            }),
            1,
            at,
        );
        assert_eq!(sig, Some(SpeakerSignal::AccessibilityMissing { at }));
        assert!(map(
            Event::PermissionsChanged(PermissionsChangedEvent {
                kind: PermissionName::Accessibility,
                status: PermissionStatusName::Granted,
            }),
            1,
            at,
        )
        .is_none());
        assert!(map(
            Event::SpeakersActive(SpeakersActiveEvent { pid: 2, names: vec!["Ana".into()] }),
            1,
            at,
        )
        .is_none());
    }
}
