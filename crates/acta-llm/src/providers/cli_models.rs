//! Listado de modelos de los CLI (`claude`, `codex`, `cursor-agent`, `opencode`) para
//! Ajustes y «Reintentar con…». Un solo sitio: aliases de Claude, `codex debug
//! models`, `cursor-agent models` y `opencode models`.

use super::common::{ensure_binary, tail};
use super::cursor;
use super::opencode;
use acta_core::{PortError, PortResult};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::process::Command;

use crate::process::run_supervised;

/// Alias que acepta `claude --model` (la lista no es completa: el usuario puede
/// escribir el id largo con «Otro…» en la UI).
pub const CLAUDE_MODEL_ALIASES: &[&str] = &["sonnet", "opus", "haiku", "fable"];

/// Qué CLI listamos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CliKind {
    Claude,
    Codex,
    Cursor,
    OpenCode,
}

impl CliKind {
    pub fn parse(s: &str) -> PortResult<Self> {
        match s {
            "claudeCli" | "claude" => Ok(Self::Claude),
            "codexCli" | "codex" => Ok(Self::Codex),
            "cursorCli" | "cursor" => Ok(Self::Cursor),
            "opencodeCli" | "opencode" => Ok(Self::OpenCode),
            other => Err(PortError::InvalidInput(format!(
                "Tipo de CLI desconocido: {other}. Usa claudeCli, codexCli, cursorCli o opencodeCli."
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claudeCli",
            Self::Codex => "codexCli",
            Self::Cursor => "cursorCli",
            Self::OpenCode => "opencodeCli",
        }
    }
}

/// Alias fijos de Claude Code (también para `llm_providers_available`).
pub fn claude_aliases() -> Vec<String> {
    CLAUDE_MODEL_ALIASES.iter().map(|s| (*s).to_owned()).collect()
}

/// Ids con `visibility: "list"` de `codex debug models`.
pub fn parse_codex_models(stdout: &[u8]) -> PortResult<Vec<String>> {
    #[derive(Deserialize)]
    struct Row {
        slug: String,
        visibility: String,
    }
    #[derive(Deserialize)]
    struct Out {
        models: Vec<Row>,
    }
    let out: Out = serde_json::from_slice(stdout).map_err(|e| {
        PortError::InvalidResponse(format!("codex debug models no devolvió JSON ({e}): {}", tail(stdout)))
    })?;
    Ok(out
        .models
        .into_iter()
        .filter(|m| m.visibility == "list")
        .map(|m| m.slug.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect())
}

async fn list_codex(binary: &Path, env: &BTreeMap<String, String>, timeout: Duration) -> PortResult<Vec<String>> {
    ensure_binary(binary, "codex").await?;
    let mut cmd = Command::new(binary);
    cmd.args(["debug", "models"]).envs(env);
    let out = run_supervised(cmd, None, timeout).await?;
    if !out.status.success() {
        return Err(PortError::Unavailable(format!("codex debug models falló: {}", tail(&out.stderr))));
    }
    parse_codex_models(&out.stdout)
}

/// Lista los modelos del CLI. Claude no consulta la red: solo los alias.
pub async fn list_models(
    kind: CliKind,
    binary: &Path,
    env: &BTreeMap<String, String>,
    timeout: Duration,
) -> PortResult<Vec<String>> {
    match kind {
        CliKind::Claude => Ok(claude_aliases()),
        CliKind::Codex => list_codex(binary, env, timeout).await,
        CliKind::Cursor => cursor::list_models(binary, env, timeout).await,
        CliKind::OpenCode => opencode::list_models(binary, env, timeout).await,
    }
}

const CACHE_TTL: Duration = Duration::from_secs(45);

struct CacheEntry {
    at: Instant,
    models: Vec<String>,
}

static CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> = LazyLock::new(Default::default);

fn cache_key(kind: CliKind, binary: &Path, env: &BTreeMap<String, String>) -> String {
    format!("{}|{}|{env:?}", kind.as_str(), binary.display())
}

/// Como [`list_models`], con caché corta en memoria (para «Reintentar con…»).
pub async fn list_models_cached(
    kind: CliKind,
    binary: &Path,
    env: &BTreeMap<String, String>,
    timeout: Duration,
) -> PortResult<Vec<String>> {
    if kind == CliKind::Claude {
        return list_models(kind, binary, env, timeout).await;
    }
    let key = cache_key(kind, binary, env);
    if let Ok(guard) = CACHE.lock()
        && let Some(e) = guard.get(&key)
        && e.at.elapsed() < CACHE_TTL
    {
        return Ok(e.models.clone());
    }
    let models = list_models(kind, binary, env, timeout).await?;
    if let Ok(mut guard) = CACHE.lock() {
        guard.insert(key, CacheEntry { at: Instant::now(), models: models.clone() });
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::fake_script;
    use std::collections::BTreeMap;

    #[test]
    fn claude_aliases_include_fable() {
        assert_eq!(CLAUDE_MODEL_ALIASES, &["sonnet", "opus", "haiku", "fable"]);
        assert_eq!(claude_aliases(), ["sonnet", "opus", "haiku", "fable"]);
    }

    #[test]
    fn codex_keeps_only_list_visibility() {
        let raw = br#"{"models":[
            {"slug":"gpt-6.2-sol","visibility":"list","display_name":"GPT"},
            {"slug":"hidden","visibility":"hide","display_name":"X"},
            {"slug":"  ","visibility":"list","display_name":"empty"}
        ]}"#;
        assert_eq!(parse_codex_models(raw).expect("ok"), ["gpt-6.2-sol"]);
    }

    #[test]
    fn codex_bad_json_is_clear() {
        let e = parse_codex_models(b"no json").expect_err("err");
        assert!(matches!(e, PortError::InvalidResponse(m) if m.contains("codex debug models")));
    }

    #[test]
    fn kind_parse_accepts_ui_names() {
        assert_eq!(CliKind::parse("claudeCli").unwrap(), CliKind::Claude);
        assert_eq!(CliKind::parse("codexCli").unwrap(), CliKind::Codex);
        assert_eq!(CliKind::parse("cursorCli").unwrap(), CliKind::Cursor);
        assert_eq!(CliKind::parse("opencodeCli").unwrap(), CliKind::OpenCode);
        assert!(CliKind::parse("foo").is_err());
    }

    #[tokio::test]
    async fn claude_list_does_not_need_a_binary() {
        let got = list_models(CliKind::Claude, Path::new("/no/existe"), &BTreeMap::new(), Duration::from_secs(1))
            .await
            .expect("ok");
        assert_eq!(got, ["sonnet", "opus", "haiku", "fable"]);
    }

    #[tokio::test]
    #[cfg_attr(not(unix), ignore = "el binario falso es un script #!/bin/sh")]
    async fn codex_runs_debug_models() {
        let dir = tempfile::tempdir().expect("dir");
        let bin = fake_script(
            dir.path(),
            "codex",
            r#"
[ "$1" = debug ] && [ "$2" = models ] || exit 2
echo '{"models":[{"slug":"gpt-6.2-sol","visibility":"list","display_name":"GPT"},{"slug":"x","visibility":"hide","display_name":"X"}]}'
"#,
        );
        assert_eq!(
            list_models(CliKind::Codex, &bin, &BTreeMap::new(), Duration::from_secs(5))
                .await
                .expect("ok"),
            ["gpt-6.2-sol"]
        );
    }

    #[tokio::test]
    #[cfg_attr(not(unix), ignore = "el binario falso es un script #!/bin/sh")]
    async fn cache_avoids_a_second_codex_call() {
        let dir = tempfile::tempdir().expect("dir");
        let counter = dir.path().join("n");
        let bin = fake_script(
            dir.path(),
            "codex",
            &format!(
                r#"
echo x >> "{}"
echo '{{"models":[{{"slug":"a","visibility":"list","display_name":"A"}}]}}'
"#,
                counter.display()
            ),
        );
        let env = BTreeMap::new();
        let t = Duration::from_secs(5);
        assert_eq!(list_models_cached(CliKind::Codex, &bin, &env, t).await.expect("1"), ["a"]);
        assert_eq!(list_models_cached(CliKind::Codex, &bin, &env, t).await.expect("2"), ["a"]);
        let n = std::fs::read_to_string(&counter).expect("n");
        assert_eq!(n.lines().count(), 1, "la caché debía evitar la segunda llamada");
    }
}
