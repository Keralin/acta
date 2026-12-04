//! Respaldo entre proveedores activados si el elegido falla (Unavailable/timeout).

use acta_core::ids::ProviderId;
use acta_core::llm::*;
use acta_core::{EventStream, PortError, PortResult};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

/// ¿El texto se queda en la máquina o en la red de casa? Built-in u OpenAI
/// compatible en un host local.
pub fn is_local_kind(kind: &ProviderKind) -> bool {
    match kind {
        ProviderKind::BuiltIn { .. } => true,
        ProviderKind::OpenAiCompatible { base_url, .. } => host_is_local(base_url),
        _ => false,
    }
}

/// Esta máquina o la red local: loopback, IP privada, `*.local` o nombre sin puntos.
pub fn host_is_local(base_url: &str) -> bool {
    let s = base_url.trim().to_ascii_lowercase();
    let rest = s.split_once("://").map_or(s.as_str(), |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Sin el `usuario@`: lo que manda es el host de verdad.
    let authority = authority.rsplit('@').next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => !host.is_empty() && (!host.contains('.') || host.ends_with(".local")),
    }
}

fn is_fallbackable(err: &PortError) -> bool {
    matches!(err, PortError::Unavailable(_) | PortError::Timeout(_))
}

/// Índice por el que empezar en el mismo procesado (tras el primer éxito).
#[derive(Debug, Default)]
pub struct FallbackSticky {
    start: Mutex<usize>,
}

impl FallbackSticky {
    pub fn start(&self) -> usize {
        *self.start.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn set_start(&self, i: usize) {
        *self.start.lock().unwrap_or_else(|p| p.into_inner()) = i;
    }
}

/// Quién escribió de verdad la última respuesta ok (para anotar el acta).
pub type FallbackWritten = Arc<Mutex<Option<(ProviderId, Option<String>)>>>;

/// Cómo obtener un eslabón de la cadena (ya montado o al vuelo).
enum Slot {
    Ready(Arc<dyn LlmProvider>),
    Lazy {
        config: ProviderConfig,
        factory: Arc<dyn LlmProviderFactory>,
        cached: Mutex<Option<Arc<dyn LlmProvider>>>,
    },
}

impl Slot {
    fn get(&self) -> PortResult<Arc<dyn LlmProvider>> {
        match self {
            Self::Ready(p) => Ok(p.clone()),
            Self::Lazy { config, factory, cached } => {
                let mut guard = cached.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(p) = guard.as_ref() {
                    return Ok(p.clone());
                }
                let p = factory.build(config)?;
                *guard = Some(p.clone());
                Ok(p)
            }
        }
    }

    /// Sin montar nada: solo lo que ya está listo (para `capabilities`).
    fn peek(&self) -> Option<Arc<dyn LlmProvider>> {
        match self {
            Self::Ready(p) => Some(p.clone()),
            Self::Lazy { cached, .. } => cached.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        }
    }
}

/// Decorador: prueba el resto de la cadena si el actual no está disponible.
pub struct FallbackProvider {
    /// Ids y modelos alineados con `slots`.
    ids: Vec<ProviderId>,
    models: Vec<Option<String>>,
    slots: Vec<Slot>,
    sticky: Arc<FallbackSticky>,
    written: FallbackWritten,
    primary_id: ProviderId,
}

impl FallbackProvider {
    /// Cadena ya montada (tests y casos simples).
    pub fn wrap(
        chain: Vec<(Option<String>, Arc<dyn LlmProvider>)>,
        sticky: Arc<FallbackSticky>,
        written: FallbackWritten,
    ) -> Arc<dyn LlmProvider> {
        if chain.len() <= 1 {
            return match chain.into_iter().next() {
                Some((_, p)) => p,
                None => Arc::new(Self::empty(sticky, written)),
            };
        }
        let primary_id = chain[0].1.id().clone();
        let ids: Vec<_> = chain.iter().map(|(_, p)| p.id().clone()).collect();
        let (models, providers): (Vec<_>, Vec<_>) = chain.into_iter().unzip();
        let slots = providers.into_iter().map(Slot::Ready).collect();
        Arc::new(Self { ids, models, slots, sticky, written, primary_id })
    }

    /// Primario ya montado; el resto se construye solo si hace falta.
    pub fn wrap_lazy(
        primary: (Option<String>, Arc<dyn LlmProvider>),
        backups: Vec<(Option<String>, ProviderConfig)>,
        factory: Arc<dyn LlmProviderFactory>,
        sticky: Arc<FallbackSticky>,
        written: FallbackWritten,
    ) -> Arc<dyn LlmProvider> {
        if backups.is_empty() {
            return primary.1;
        }
        let primary_id = primary.1.id().clone();
        let mut ids = vec![primary_id.clone()];
        let mut models = vec![primary.0];
        let mut slots = vec![Slot::Ready(primary.1)];
        for (model, config) in backups {
            ids.push(config.id.clone());
            models.push(model);
            slots.push(Slot::Lazy {
                config,
                factory: factory.clone(),
                cached: Mutex::new(None),
            });
        }
        Arc::new(Self { ids, models, slots, sticky, written, primary_id })
    }

    fn empty(sticky: Arc<FallbackSticky>, written: FallbackWritten) -> Self {
        Self {
            ids: Vec::new(),
            models: Vec::new(),
            slots: Vec::new(),
            sticky,
            written,
            primary_id: ProviderId("(ninguno)".into()),
        }
    }

    fn order(&self) -> Vec<usize> {
        let n = self.slots.len();
        if n == 0 {
            return Vec::new();
        }
        let start = self.sticky.start().min(n - 1);
        (start..n).chain(0..start).collect()
    }

    fn remember_ok(&self, index: usize) {
        self.sticky.set_start(index);
        let id = self.ids[index].clone();
        let model = self.models.get(index).cloned().flatten();
        *self.written.lock().unwrap_or_else(|p| p.into_inner()) = Some((id, model));
    }

    fn combine_errors(&self, primary: PortError, others: &[(ProviderId, PortError)]) -> PortError {
        if others.is_empty() {
            return primary;
        }
        let mentions: Vec<String> = others.iter().map(|(id, e)| format!("{id} ({e})")).collect();
        let extra = format!(" También fallaron: {}.", mentions.join("; "));
        match primary {
            PortError::Unavailable(m) => PortError::Unavailable(format!("{m}{extra}")),
            PortError::Timeout(m) => PortError::Timeout(format!("{m}{extra}")),
            other => other,
        }
    }

    async fn run_chain<T, F, Fut>(&self, mut call: F) -> PortResult<T>
    where
        F: FnMut(Arc<dyn LlmProvider>) -> Fut,
        Fut: std::future::Future<Output = PortResult<T>>,
    {
        if self.slots.is_empty() {
            return Err(PortError::Unavailable("no hay proveedores de respaldo".into()));
        }
        let mut primary_err: Option<PortError> = None;
        let mut other_errs: Vec<(ProviderId, PortError)> = Vec::new();
        for i in self.order() {
            let id = self.ids[i].clone();
            let provider = match self.slots[i].get() {
                Ok(p) => p,
                Err(e) => {
                    // Un respaldo mal configurado no para la cadena ni tapa el error del elegido.
                    tracing::warn!(provider = %id, error = %e, "no se pudo montar el proveedor de respaldo");
                    if i == 0 {
                        primary_err = Some(e);
                    } else {
                        other_errs.push((id, e));
                    }
                    continue;
                }
            };
            match call(provider).await {
                Ok(r) => {
                    self.remember_ok(i);
                    return Ok(r);
                }
                // El elegido solo cede el sitio si no está disponible; un respaldo, con
                // cualquier fallo salvo que se cancele.
                Err(e) if is_fallbackable(&e) || (i != 0 && !matches!(e, PortError::Cancelled)) => {
                    tracing::warn!(provider = %id, error = %e, "proveedor no disponible; se prueba otro");
                    if i == 0 {
                        primary_err = Some(e);
                    } else {
                        other_errs.push((id, e));
                    }
                }
                Err(e) => return Err(e),
            }
        }
        let primary = primary_err.unwrap_or_else(|| {
            other_errs
                .first()
                .map(|(_, e)| e.clone())
                .unwrap_or_else(|| PortError::Unavailable("todos los proveedores fallaron".into()))
        });
        Err(self.combine_errors(primary, &other_errs))
    }
}

#[async_trait]
impl LlmProvider for FallbackProvider {
    fn id(&self) -> &ProviderId {
        &self.primary_id
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let i = self.sticky.start().min(self.slots.len().saturating_sub(1));
        self.slots
            .get(i)
            .and_then(Slot::peek)
            .or_else(|| self.slots.first().and_then(Slot::peek))
            .map(|p| p.capabilities())
            .unwrap_or(ProviderCapabilities {
                streaming: false,
                native_json_schema: false,
                context_tokens: 4_096,
            })
    }

    async fn complete(&self, request: LlmRequest) -> PortResult<LlmResponse> {
        self.run_chain(|p| {
            let request = request.clone();
            async move { p.complete(request).await }
        })
        .await
    }

    async fn stream(&self, request: LlmRequest) -> PortResult<EventStream<PortResult<String>>> {
        self.run_chain(|p| {
            let request = request.clone();
            async move { p.stream(request).await }
        })
        .await
    }
}

/// Candidatos de respaldo: activados, distintos del elegido, respetando privacidad.
pub fn fallback_candidates<'a>(
    providers: &'a [ProviderConfig],
    primary: &ProviderConfig,
) -> Vec<&'a ProviderConfig> {
    let primary_local = is_local_kind(&primary.kind);
    providers
        .iter()
        .filter(|p| p.enabled && p.id != primary.id)
        .filter(|p| !primary_local || is_local_kind(&p.kind))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structured::testing::FakeProvider;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fake(id: &str, replies: Vec<Result<String, PortError>>) -> Arc<dyn LlmProvider> {
        Arc::new(FakeProvider::with_id(id, replies))
    }

    fn wrap(chain: Vec<(Option<String>, Arc<dyn LlmProvider>)>, sticky: Arc<FallbackSticky>) -> (Arc<dyn LlmProvider>, FallbackWritten) {
        let written: FallbackWritten = Arc::default();
        (FallbackProvider::wrap(chain, sticky, written.clone()), written)
    }

    fn req() -> LlmRequest {
        LlmRequest {
            system: None,
            messages: vec![LlmMessage { role: Role::User, content: "hola".into() }],
            json_schema: None,
            max_tokens: None,
            temperature: None,
        }
    }

    #[test]
    fn local_hosts_and_cloud_urls() {
        assert!(host_is_local("http://127.0.0.1:11434/v1"));
        assert!(host_is_local("http://localhost:1234/v1"));
        assert!(host_is_local("http://[::1]:8080/v1"));
        assert!(!host_is_local("https://api.openai.com/v1"));
        assert!(!host_is_local("https://openrouter.ai/api/v1"));
        assert!(host_is_local("http://192.168.1.20:11434/v1"), "Ollama en otro equipo de casa");
        assert!(host_is_local("http://mi-mac.local:11434/v1"));
        assert!(!host_is_local("http://127.0.0.1.malo.com/v1"));
        assert!(!host_is_local("http://localhost@malo.com/v1"));
        assert!(!host_is_local("http://8.8.8.8/v1"));
        assert!(!host_is_local(""));
        assert!(is_local_kind(&ProviderKind::BuiltIn { model_id: "x".into() }));
        assert!(is_local_kind(&ProviderKind::OpenAiCompatible {
            base_url: "http://127.0.0.1:11434/v1".into(),
            model: "m".into(),
            api_key: None,
        }));
        assert!(!is_local_kind(&ProviderKind::ClaudeCli {
            binary_path: "/x".into(),
            model: None,
            effort: None,
            extra_env: BTreeMap::new(),
        }));
        assert!(!is_local_kind(&ProviderKind::OpenCodeCli {
            binary_path: "/x".into(),
            model: None,
            extra_env: BTreeMap::new(),
        }));
    }

    #[test]
    fn local_primary_never_lists_cloud_fallbacks() {
        let local = ProviderConfig {
            id: "ollama".into(),
            label: "Ollama".into(),
            enabled: true,
            kind: ProviderKind::OpenAiCompatible {
                base_url: "http://127.0.0.1:11434/v1".into(),
                model: "m".into(),
                api_key: None,
            },
            timeout_s: 30,
        };
        let cloud = ProviderConfig {
            id: "nan".into(),
            label: "NaN".into(),
            enabled: true,
            kind: ProviderKind::OpenAiCompatible {
                base_url: "https://api.nan.builders/v1".into(),
                model: "m".into(),
                api_key: None,
            },
            timeout_s: 30,
        };
        let builtin = ProviderConfig {
            id: "builtin".into(),
            label: "Local".into(),
            enabled: true,
            kind: ProviderKind::BuiltIn { model_id: "q".into() },
            timeout_s: 30,
        };
        let all = [local.clone(), cloud.clone(), builtin.clone()];
        let ids: Vec<_> = fallback_candidates(&all, &local).iter().map(|p| p.id.0.as_str()).collect();
        assert_eq!(ids, ["builtin"]);
        let ids: Vec<_> = fallback_candidates(&all, &cloud).iter().map(|p| p.id.0.as_str()).collect();
        assert_eq!(ids, ["ollama", "builtin"]);
    }

    #[tokio::test]
    async fn falls_back_on_unavailable_and_records_writer() {
        let sticky = Arc::new(FallbackSticky::default());
        let (p, written) = wrap(
            vec![
                (Some("m-a".into()), fake("a", vec![Err(PortError::Unavailable("caído".into()))])),
                (Some("m-b".into()), fake("b", vec![Ok("ok-b".into())])),
            ],
            sticky.clone(),
        );
        let r = p.complete(req()).await.expect("ok");
        assert_eq!(r.text, "ok-b");
        assert_eq!(sticky.start(), 1);
        assert_eq!(
            written.lock().unwrap_or_else(|p| p.into_inner()).clone(),
            Some(("b".into(), Some("m-b".into())))
        );
    }

    #[tokio::test]
    async fn does_not_fall_back_on_invalid_response_or_cancel() {
        let sticky = Arc::new(FallbackSticky::default());
        let (p, _) = wrap(
            vec![
                (None, fake("a", vec![Err(PortError::InvalidResponse("basura".into()))])),
                (None, fake("b", vec![Ok("no-debe".into())])),
            ],
            sticky,
        );
        let e = p.complete(req()).await.expect_err("err");
        assert!(matches!(e, PortError::InvalidResponse(m) if m.contains("basura")));

        let sticky = Arc::new(FallbackSticky::default());
        let (p, _) = wrap(
            vec![
                (None, fake("a", vec![Err(PortError::Cancelled)])),
                (None, fake("b", vec![Ok("no-debe".into())])),
            ],
            sticky,
        );
        assert!(matches!(p.complete(req()).await.expect_err("err"), PortError::Cancelled));
    }

    #[tokio::test]
    async fn sticky_skips_the_failed_primary_on_the_next_call() {
        let sticky = Arc::new(FallbackSticky::default());
        let calls_a = Arc::new(AtomicUsize::new(0));
        let calls_b = Arc::new(AtomicUsize::new(0));
        let a = {
            let n = calls_a.clone();
            Arc::new(CountingFake {
                id: "a".into(),
                n,
                fail: true,
            }) as Arc<dyn LlmProvider>
        };
        let b = {
            let n = calls_b.clone();
            Arc::new(CountingFake {
                id: "b".into(),
                n,
                fail: false,
            }) as Arc<dyn LlmProvider>
        };
        let (p, _) = wrap(vec![(None, a), (Some("mb".into()), b)], sticky.clone());
        assert_eq!(p.complete(req()).await.expect("1").text, "ok");
        assert_eq!((calls_a.load(Ordering::SeqCst), calls_b.load(Ordering::SeqCst)), (1, 1));
        assert_eq!(p.complete(req()).await.expect("2").text, "ok");
        assert_eq!((calls_a.load(Ordering::SeqCst), calls_b.load(Ordering::SeqCst)), (1, 2));
        assert_eq!(sticky.start(), 1);
    }

    #[tokio::test]
    async fn final_error_keeps_primary_and_mentions_the_others() {
        let sticky = Arc::new(FallbackSticky::default());
        let (p, _) = wrap(
            vec![
                (None, fake("a", vec![Err(PortError::Unavailable("límite de a".into()))])),
                (None, fake("b", vec![Err(PortError::Timeout("b lento".into()))])),
            ],
            sticky,
        );
        let e = p.complete(req()).await.expect_err("err");
        let PortError::Unavailable(m) = e else { panic!("{e:?}") };
        assert!(m.contains("límite de a") && m.contains("También fallaron") && m.contains("b") && m.contains("b lento"), "{m}");
    }

    #[tokio::test]
    async fn a_backup_that_cannot_be_built_or_fails_does_not_hide_the_first_error() {
        struct Broken;
        impl LlmProviderFactory for Broken {
            fn build(&self, _c: &ProviderConfig) -> PortResult<Arc<dyn LlmProvider>> {
                Err(PortError::InvalidInput("la URL base está vacía".into()))
            }
        }
        let cfg = ProviderConfig {
            id: "b".into(),
            label: "B".into(),
            enabled: true,
            kind: ProviderKind::BuiltIn { model_id: "x".into() },
            timeout_s: 5,
        };
        let p = FallbackProvider::wrap_lazy(
            (None, fake("a", vec![Err(PortError::Unavailable("límite de a".into()))])),
            vec![(None, cfg)],
            Arc::new(Broken),
            Arc::default(),
            Arc::default(),
        );
        let e = p.complete(req()).await.expect_err("err");
        assert!(matches!(&e, PortError::Unavailable(m) if m.contains("límite de a") && m.contains("URL base")), "{e:?}");

        let (p, _) = wrap(
            vec![
                (None, fake("a", vec![Err(PortError::Unavailable("límite de a".into()))])),
                (None, fake("b", vec![Err(PortError::InvalidResponse("no cabe".into()))])),
                (None, fake("c", vec![Ok("ok-c".into())])),
            ],
            Arc::default(),
        );
        assert_eq!(p.complete(req()).await.expect("ok").text, "ok-c");
    }

    #[tokio::test]
    async fn timeout_also_triggers_fallback() {
        let sticky = Arc::new(FallbackSticky::default());
        let (p, _) = wrap(
            vec![
                (None, fake("a", vec![Err(PortError::Timeout("tarde".into()))])),
                (None, fake("b", vec![Ok("rescate".into())])),
            ],
            sticky,
        );
        assert_eq!(p.complete(req()).await.expect("ok").text, "rescate");
    }

    #[tokio::test]
    async fn lazy_backup_is_not_built_until_primary_fails() {
        let sticky = Arc::new(FallbackSticky::default());
        let written: FallbackWritten = Arc::default();
        let builds = Arc::new(AtomicUsize::new(0));
        let factory: Arc<dyn LlmProviderFactory> = Arc::new(CountingFactory {
            builds: builds.clone(),
            fail_primary: false,
        });
        let primary_cfg = ProviderConfig {
            id: "a".into(),
            label: "A".into(),
            enabled: true,
            kind: ProviderKind::BuiltIn { model_id: "x".into() },
            timeout_s: 5,
        };
        let backup_cfg = ProviderConfig {
            id: "b".into(),
            label: "B".into(),
            enabled: true,
            kind: ProviderKind::BuiltIn { model_id: "y".into() },
            timeout_s: 5,
        };
        // Primario ya montado (como hace build_provider_with).
        let primary = factory.build(&primary_cfg).expect("primary");
        assert_eq!(builds.load(Ordering::SeqCst), 1);
        let p = FallbackProvider::wrap_lazy(
            (None, primary),
            vec![(Some("y".into()), backup_cfg)],
            factory,
            sticky,
            written,
        );
        assert_eq!(p.complete(req()).await.expect("ok").text, "ok");
        assert_eq!(builds.load(Ordering::SeqCst), 1, "el respaldo no se monta si el primario va bien");
    }

    struct CountingFake {
        id: ProviderId,
        n: Arc<AtomicUsize>,
        fail: bool,
    }

    #[async_trait]
    impl LlmProvider for CountingFake {
        fn id(&self) -> &ProviderId {
            &self.id
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities { streaming: false, native_json_schema: false, context_tokens: 8_000 }
        }
        async fn complete(&self, _request: LlmRequest) -> PortResult<LlmResponse> {
            self.n.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err(PortError::Unavailable("no".into()))
            } else {
                Ok(LlmResponse { text: "ok".into(), json: None, model: None, usage: Usage::default() })
            }
        }
        async fn stream(&self, request: LlmRequest) -> PortResult<EventStream<PortResult<String>>> {
            Ok(Box::pin(futures::stream::iter(vec![self.complete(request).await.map(|r| r.text)])))
        }
    }

    struct CountingFactory {
        builds: Arc<AtomicUsize>,
        fail_primary: bool,
    }

    impl LlmProviderFactory for CountingFactory {
        fn build(&self, config: &ProviderConfig) -> PortResult<Arc<dyn LlmProvider>> {
            self.builds.fetch_add(1, Ordering::SeqCst);
            let fail = self.fail_primary && config.id.0 == "a";
            Ok(Arc::new(CountingFake {
                id: config.id.clone(),
                n: Arc::new(AtomicUsize::new(0)),
                fail,
            }))
        }
    }
}
