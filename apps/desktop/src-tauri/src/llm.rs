//! Elección del proveedor LLM según Ajustes y resolución de claves del Llavero.

use acta_core::ids::ProviderId;
use acta_core::llm::{LlmProvider, LlmProviderFactory, ProviderConfig, ProviderKind, SecretRef};
use acta_core::settings::Settings;
use acta_core::{PortError, PortResult};
use acta_llm::providers::{
    FallbackProvider, FallbackSticky, FallbackWritten, SecretResolver, fallback_candidates,
};
use acta_store::secrets::SecretStore;
use std::sync::{Arc, Mutex};

/// `SecretResolver` de acta-llm sobre el `SecretStore` (Llavero) de acta-store.
pub struct KeychainResolver(pub Arc<dyn SecretStore>);

impl SecretResolver for KeychainResolver {
    fn resolve(&self, secret: &SecretRef) -> PortResult<String> {
        self.0.get(secret)?.ok_or_else(|| {
            PortError::NotFound("falta la clave de API en el Llavero: guárdala en Ajustes › Proveedores".into())
        })
    }
}

/// Modelo configurado (para apuntarlo en el acta).
pub fn model_of(cfg: &ProviderConfig) -> Option<String> {
    match &cfg.kind {
        ProviderKind::ClaudeCli { model, .. }
        | ProviderKind::CodexCli { model, .. }
        | ProviderKind::CursorCli { model, .. }
        | ProviderKind::OpenCodeCli { model, .. } => model.clone(),
        ProviderKind::OpenAiCompatible { model, .. } | ProviderKind::Anthropic { model, .. } => Some(model.clone()),
        ProviderKind::BuiltIn { model_id } => Some(model_id.clone()),
    }
}

/// El proveedor pedido si existe y está activo; si no, el primero activo.
pub fn pick_provider<'a>(settings: &'a Settings, wanted: Option<&ProviderId>) -> PortResult<&'a ProviderConfig> {
    let enabled = || settings.llm.providers.iter().filter(|p| p.enabled);
    wanted
        .and_then(|w| enabled().find(|p| &p.id == w))
        .or_else(|| enabled().next())
        .ok_or_else(|| {
            PortError::Unavailable(if settings.llm.providers.is_empty() {
                // Instalación nueva (o el usuario los quitó todos).
                "No hay ningún proveedor de IA configurado. Añade uno en Ajustes › Proveedores.".into()
            } else {
                "No hay ningún proveedor de IA activo. Actívalo en Ajustes › Proveedores.".into()
            })
        })
}

/// Opciones al montar el proveedor (respaldo entre activados).
#[derive(Clone, Default)]
pub struct BuildOpts {
    /// Si false, solo el elegido (p. ej. «Reintentar con…» o ajuste apagado).
    pub fallback: bool,
    /// Índice compartido entre pasos del mismo procesado.
    pub sticky: Option<Arc<FallbackSticky>>,
    /// Quién escribió de verdad (para anotar el acta).
    pub written: Option<FallbackWritten>,
}

pub fn build_provider(
    settings: &Settings,
    factory: Arc<dyn LlmProviderFactory>,
    wanted: Option<&ProviderId>,
) -> PortResult<(ProviderConfig, Arc<dyn LlmProvider>)> {
    build_provider_with(settings, factory, wanted, BuildOpts::default())
}

pub fn build_provider_with(
    settings: &Settings,
    factory: Arc<dyn LlmProviderFactory>,
    wanted: Option<&ProviderId>,
    opts: BuildOpts,
) -> PortResult<(ProviderConfig, Arc<dyn LlmProvider>)> {
    let cfg = pick_provider(settings, wanted)?.clone();
    let primary = factory.build(&cfg)?;
    let use_fallback = opts.fallback && settings.llm.fallback;
    if !use_fallback {
        return Ok((cfg, primary));
    }
    let backups: Vec<(Option<String>, ProviderConfig)> = fallback_candidates(&settings.llm.providers, &cfg)
        .into_iter()
        .map(|c| (model_of(c), c.clone()))
        .collect();
    if backups.is_empty() {
        return Ok((cfg, primary));
    }
    let sticky = opts.sticky.unwrap_or_default();
    let written = opts.written.unwrap_or_else(|| Arc::new(Mutex::new(None)));
    let provider = FallbackProvider::wrap_lazy((model_of(&cfg), primary), backups, factory, sticky, written);
    Ok((cfg, provider))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acta_core::llm::{LlmMessage, LlmRequest, LlmResponse, ProviderCapabilities, Role, Usage};
    use acta_llm::providers::is_local_kind;
    use acta_store::secrets::{InMemorySecretStore, secret_ref_for_provider};
    use async_trait::async_trait;
    use std::collections::HashMap;

    fn provider(id: &str, enabled: bool) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            label: id.into(),
            enabled,
            kind: ProviderKind::OpenAiCompatible { base_url: "http://127.0.0.1:9/v1".into(), model: "m".into(), api_key: None },
            timeout_s: 5,
        }
    }

    #[test]
    fn picks_wanted_enabled_then_first_enabled() {
        let mut s = Settings::default();
        s.llm.providers = vec![provider("uno", true), provider("dos", false)];
        assert_eq!(pick_provider(&s, Some(&"uno".into())).map(|p| p.id.0.as_str()).ok(), Some("uno"));
        // «dos» existe pero está desactivado → cae al primero activo.
        assert_eq!(pick_provider(&s, Some(&"dos".into())).map(|p| p.id.0.as_str()).ok(), Some("uno"));
        for p in &mut s.llm.providers {
            p.enabled = false;
        }
        assert!(matches!(pick_provider(&s, None), Err(PortError::Unavailable(_))));
    }

    /// Instalación nueva: no hay proveedores y se explica qué hacer.
    #[test]
    fn a_fresh_install_has_no_provider_and_says_where_to_add_one() {
        let e = pick_provider(&Settings::default(), None).map(|p| p.id.clone()).expect_err("sin proveedores");
        assert!(matches!(&e, PortError::Unavailable(m) if m.contains("Ajustes › Proveedores")), "{e:?}");
    }

    #[test]
    fn keychain_resolver_reads_the_secret_store() {
        let store = Arc::new(InMemorySecretStore::default());
        let r = secret_ref_for_provider("openrouter");
        let resolver = KeychainResolver(store.clone());
        assert!(matches!(resolver.resolve(&r), Err(PortError::NotFound(_))));
        store.set(&r, "sk-1").unwrap_or_default();
        assert_eq!(resolver.resolve(&r).ok().as_deref(), Some("sk-1"));
    }

    struct MapFactory(HashMap<String, Arc<dyn LlmProvider>>);

    impl LlmProviderFactory for MapFactory {
        fn build(&self, config: &ProviderConfig) -> PortResult<Arc<dyn LlmProvider>> {
            self.0.get(&config.id.0).cloned().ok_or_else(|| PortError::NotFound(config.id.0.clone()))
        }
    }

    struct Stub {
        id: ProviderId,
        fail: bool,
    }

    #[async_trait]
    impl LlmProvider for Stub {
        fn id(&self) -> &ProviderId {
            &self.id
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities { streaming: false, native_json_schema: false, context_tokens: 8_000 }
        }
        async fn complete(&self, _request: LlmRequest) -> PortResult<LlmResponse> {
            if self.fail {
                Err(PortError::Unavailable(format!("{} caído", self.id)))
            } else {
                Ok(LlmResponse {
                    text: format!("ok-{}", self.id),
                    json: None,
                    model: None,
                    usage: Usage::default(),
                })
            }
        }
        async fn stream(&self, request: LlmRequest) -> PortResult<acta_core::EventStream<PortResult<String>>> {
            Ok(Box::pin(futures::stream::iter(vec![self.complete(request).await.map(|r| r.text)])))
        }
    }

    fn cloud(id: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            label: id.into(),
            enabled: true,
            kind: ProviderKind::OpenAiCompatible {
                base_url: "https://api.example.com/v1".into(),
                model: "m".into(),
                api_key: None,
            },
            timeout_s: 5,
        }
    }

    #[tokio::test]
    async fn build_with_fallback_tries_the_next_enabled_provider() {
        let mut s = Settings::default();
        s.llm.providers = vec![cloud("a"), cloud("b")];
        s.llm.minutes_provider = Some("a".into());
        s.llm.fallback = true;
        let factory: Arc<dyn LlmProviderFactory> = Arc::new(MapFactory(
            [
                ("a".into(), Arc::new(Stub { id: "a".into(), fail: true }) as Arc<dyn LlmProvider>),
                ("b".into(), Arc::new(Stub { id: "b".into(), fail: false }) as Arc<dyn LlmProvider>),
            ]
            .into(),
        ));
        let written: FallbackWritten = Arc::new(Mutex::new(None));
        let (cfg, p) = build_provider_with(
            &s,
            factory,
            Some(&"a".into()),
            BuildOpts { fallback: true, sticky: None, written: Some(written.clone()) },
        )
        .expect("build");
        assert_eq!(cfg.id.0, "a");
        let r = p
            .complete(LlmRequest {
                system: None,
                messages: vec![LlmMessage { role: Role::User, content: "x".into() }],
                json_schema: None,
                max_tokens: None,
                temperature: None,
            })
            .await
            .expect("ok");
        assert_eq!(r.text, "ok-b");
        assert_eq!(
            written.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|(id, _)| id.0.as_str()),
            Some("b")
        );
    }

    #[test]
    fn local_kind_helper_matches_privacy_rule() {
        assert!(is_local_kind(&provider("x", true).kind));
        assert!(!is_local_kind(&cloud("y").kind));
    }

    #[tokio::test]
    async fn no_fallback_when_disabled_or_opt_out() {
        let mut s = Settings::default();
        s.llm.providers = vec![cloud("a"), cloud("b")];
        s.llm.fallback = false;
        let factory: Arc<dyn LlmProviderFactory> = Arc::new(MapFactory(
            [
                ("a".into(), Arc::new(Stub { id: "a".into(), fail: true }) as Arc<dyn LlmProvider>),
                ("b".into(), Arc::new(Stub { id: "b".into(), fail: false }) as Arc<dyn LlmProvider>),
            ]
            .into(),
        ));
        let (_, p) = build_provider_with(&s, factory, Some(&"a".into()), BuildOpts { fallback: true, ..Default::default() })
            .expect("build");
        let e = p
            .complete(LlmRequest {
                system: None,
                messages: vec![LlmMessage { role: Role::User, content: "x".into() }],
                json_schema: None,
                max_tokens: None,
                temperature: None,
            })
            .await
            .expect_err("sin respaldo");
        assert!(matches!(e, PortError::Unavailable(m) if m.contains("a caído")));
    }
}
