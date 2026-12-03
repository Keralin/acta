//! Consulta diaria a GitHub Releases: ¿hay una versión nueva de acta?
//!
//! Solo GET a `…/releases/latest`, User-Agent `acta/<versión>`, timeout 10 s.
//! No descarga ni instala nada. Fallos en silencio (`debug!`). Nunca mientras
//! se graba (se pospone). La lógica pura está en `acta_core::updates`.

use acta_core::api::event_names;
use acta_core::recording::SessionState;
use acta_core::time::Clock;
use acta_core::updates::{
    GITHUB_LATEST_URL, UpdateAvailable, UpdateStatus, newer_from_release, parse_github_release,
};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);
const START_DELAY: Duration = Duration::from_secs(30);
const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_WHILE_RECORDING: Duration = Duration::from_secs(60);

/// Estado compartido + cliente HTTP (URL inyectable en tests).
pub struct UpdateHub {
    status: RwLock<UpdateStatus>,
    client: reqwest::Client,
    release_url: String,
    current: String,
}

impl UpdateHub {
    pub fn new(current: impl Into<String>) -> Self {
        Self::with_url(current, GITHUB_LATEST_URL)
    }

    pub fn with_url(current: impl Into<String>, release_url: impl Into<String>) -> Self {
        let current = current.into();
        Self {
            status: RwLock::new(UpdateStatus::unknown(current.clone())),
            client: reqwest::Client::new(),
            release_url: release_url.into(),
            current,
        }
    }

    pub fn status(&self) -> UpdateStatus {
        self.status.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set_status(&self, s: UpdateStatus) {
        if let Ok(mut g) = self.status.write() {
            *g = s;
        }
    }

    /// GET a GitHub (o al servidor de prueba). No mira ajustes ni grabación.
    pub async fn fetch(&self) -> Result<Option<UpdateAvailable>, String> {
        let ua = format!("acta/{}", self.current);
        let resp = self
            .client
            .get(&self.release_url)
            .header(reqwest::header::USER_AGENT, &ua)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let release = parse_github_release(&json).ok_or_else(|| "JSON de release no usable".to_string())?;
        Ok(newer_from_release(&release, &self.current))
    }

    /// Actualiza el estado guardado. `emit` solo si hay versión nueva no descartada.
    pub async fn check_and_store(
        &self,
        clock: &dyn Clock,
        dismissed: Option<&str>,
        emit: &dyn crate::app::Emit,
    ) -> UpdateStatus {
        let at = clock.now();
        let status = match self.fetch().await {
            Ok(Some(info)) if dismissed != Some(info.version.as_str()) => {
                emit.emit(event_names::UPDATE_AVAILABLE, serde_json::to_value(&info).unwrap_or_default());
                UpdateStatus::available(self.current.clone(), info, at)
            }
            Ok(Some(_)) | Ok(None) => UpdateStatus::up_to_date(self.current.clone(), at),
            Err(e) => {
                tracing::debug!("consulta de versión: {e}");
                UpdateStatus::error(self.current.clone(), at)
            }
        };
        self.set_status(status.clone());
        status
    }
}

/// ¿Hay grabación en curso? (también pausada o parando: se pospone).
pub fn is_recording(state: &SessionState) -> bool {
    matches!(
        state,
        SessionState::Recording(_)
            | SessionState::Paused { .. }
            | SessionState::Stopping { .. }
            | SessionState::Recovering { .. }
    )
}

/// Puerta del chequeo automático: apagado / grabando / adelante.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCheckGate {
    Run,
    Disabled,
    Recording,
}

pub fn auto_check_gate(check_enabled: bool, recording: bool) -> AutoCheckGate {
    if !check_enabled {
        AutoCheckGate::Disabled
    } else if recording {
        AutoCheckGate::Recording
    } else {
        AutoCheckGate::Run
    }
}

/// ¿Instalada con el cask de Homebrew? (Caskroom, sin lanzar `brew`).
pub fn installed_via_homebrew() -> bool {
    homebrew_cask_present(Path::new("/opt/homebrew/Caskroom/acta"))
        || homebrew_cask_present(Path::new("/usr/local/Caskroom/acta"))
}

fn homebrew_cask_present(dir: &Path) -> bool {
    dir.is_dir()
}

/// Bucle: 30 s al arrancar, luego cada 24 h. Respeta `updates.check` y la grabación.
pub fn spawn_loop(
    hub: Arc<UpdateHub>,
    core: Arc<crate::app::AppCore>,
    clock: Arc<dyn Clock>,
) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(START_DELAY).await;
        loop {
            let settings = core.settings();
            let recording = match core.session_get_state().await {
                Ok(s) => is_recording(&s.state),
                Err(_) => false,
            };
            match auto_check_gate(settings.updates.check, recording) {
                AutoCheckGate::Disabled => {
                    hub.set_status(UpdateStatus::disabled(hub.current.clone()));
                    tokio::time::sleep(INTERVAL).await;
                    continue;
                }
                AutoCheckGate::Recording => {
                    tracing::debug!("consulta de versión aplazada: hay grabación");
                    tokio::time::sleep(RETRY_WHILE_RECORDING).await;
                    continue;
                }
                AutoCheckGate::Run => {}
            }
            let dismissed = settings.updates.dismissed_version.clone();
            let _ = hub
                .check_and_store(clock.as_ref(), dismissed.as_deref(), core.emitter.as_ref())
                .await;
            tokio::time::sleep(INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use acta_core::time::UnixMs;
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct FakeClock(UnixMs);
    impl Clock for FakeClock {
        fn now(&self) -> UnixMs {
            self.0
        }
    }

    struct VecEmit(Mutex<Vec<(String, serde_json::Value)>>);
    impl crate::app::Emit for VecEmit {
        fn emit(&self, event: &str, payload: serde_json::Value) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push((event.into(), payload));
        }
    }

    async fn fake_github(body: serde_json::Value) -> (String, Arc<Mutex<Vec<(String, String)>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/repos/edunavajas/acta/releases/latest", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let body = body.to_string();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]);
            let ua = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("user-agent:"))
                .map(|l| l.split_once(':').map(|(_, v)| v.trim().to_string()).unwrap_or_default())
                .unwrap_or_default();
            seen2.lock().unwrap_or_else(|e| e.into_inner()).push(("GET".into(), ua));
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
        (url, seen)
    }

    #[tokio::test]
    async fn fetch_reads_latest_and_sends_acta_user_agent() {
        let (url, seen) = fake_github(json!({
            "tag_name": "v0.1.10",
            "html_url": "https://github.com/edunavajas/acta/releases/tag/v0.1.10",
            "name": "0.1.10",
            "body": "notas",
            "prerelease": false
        }))
        .await;
        let hub = UpdateHub::with_url("0.1.9", url);
        let info = hub.fetch().await.expect("ok").expect("nueva");
        assert_eq!(info.version, "0.1.10");
        let ua = &seen.lock().unwrap_or_else(|e| e.into_inner())[0].1;
        assert_eq!(ua, "acta/0.1.9");
    }

    #[tokio::test]
    async fn check_emits_only_when_newer_and_not_dismissed() {
        let (url, _) = fake_github(json!({
            "tag_name": "v0.1.4",
            "html_url": "https://github.com/edunavajas/acta/releases/tag/v0.1.4",
            "name": "0.1.4",
            "body": "",
            "prerelease": false
        }))
        .await;
        let hub = UpdateHub::with_url("0.1.3", url);
        let emit = VecEmit(Mutex::new(Vec::new()));
        let clock = FakeClock(UnixMs(1_700_000_000_000));
        let s = hub.check_and_store(&clock, None, &emit).await;
        assert_eq!(s.kind, "available");
        assert_eq!(emit.0.lock().unwrap_or_else(|e| e.into_inner()).len(), 1);

        let (url2, _) = fake_github(json!({
            "tag_name": "v0.1.4",
            "html_url": "https://github.com/edunavajas/acta/releases/tag/v0.1.4",
            "name": "0.1.4",
            "body": "",
            "prerelease": false
        }))
        .await;
        let hub2 = UpdateHub::with_url("0.1.3", url2);
        let emit2 = VecEmit(Mutex::new(Vec::new()));
        let s2 = hub2.check_and_store(&clock, Some("0.1.4"), &emit2).await;
        assert_eq!(s2.kind, "upToDate");
        assert!(emit2.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    #[tokio::test]
    async fn weird_json_becomes_error_status() {
        let (url, _) = fake_github(json!({"nope": true})).await;
        let hub = UpdateHub::with_url("0.1.0", url);
        let emit = VecEmit(Mutex::new(Vec::new()));
        let s = hub.check_and_store(&FakeClock(UnixMs(1)), None, &emit).await;
        assert_eq!(s.kind, "error");
        assert!(emit.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    #[test]
    fn disabled_setting_skips_the_network() {
        assert_eq!(auto_check_gate(false, false), AutoCheckGate::Disabled);
        assert_eq!(auto_check_gate(false, true), AutoCheckGate::Disabled);
    }

    #[test]
    fn recording_postpones_the_check() {
        assert!(!is_recording(&SessionState::Idle));
        assert_eq!(auto_check_gate(true, true), AutoCheckGate::Recording);
        assert_eq!(auto_check_gate(true, false), AutoCheckGate::Run);
    }

    #[test]
    fn homebrew_path_check_is_a_directory_probe() {
        assert!(!homebrew_cask_present(Path::new("/no/existe/acta-cask")));
    }
}
