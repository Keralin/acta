//! Utilidades compartidas por los proveedores.

use acta_core::llm::{LlmMessage, LlmRequest, Role};
use acta_core::{EventStream, PortError, PortResult};
use std::path::Path;

/// Aplana el historial a un único prompt de texto (CLI, que reciben stdin).
/// Un único mensaje de usuario va tal cual.
pub fn flatten_messages(messages: &[LlmMessage]) -> String {
    if let [only] = messages
        && only.role == Role::User
    {
        return only.content.clone();
    }
    messages
        .iter()
        .map(|m| {
            let who = match m.role {
                Role::User => "Usuario",
                Role::Assistant => "Asistente",
            };
            format!("[{who}]\n{}", m.content)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Esquema tal como se envía a un proveedor: sin `$schema`.
///
/// `claude --json-schema` valida con ajv en modo draft-07 y rechaza el
/// meta-esquema 2020-12 ("no schema with key or ref …"); los modos estrictos de
/// OpenAI/Codex y el `input_schema` de Anthropic tampoco lo necesitan. `$defs`
/// y `$ref` locales (recursivos) sí funcionan en los cuatro, así que se dejan.
pub fn wire_schema(schema: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match schema {
        Value::Object(map) => Value::Object(
            map.iter().filter(|(k, _)| k.as_str() != "$schema").map(|(k, v)| (k.clone(), wire_schema(v))).collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(wire_schema).collect()),
        other => other.clone(),
    }
}

/// ¿Aparece la clave `key` en algún objeto del valor?
pub fn contains_key(value: &serde_json::Value, key: &str) -> bool {
    use serde_json::Value;
    match value {
        Value::Object(map) => map.contains_key(key) || map.values().any(|v| contains_key(v, key)),
        Value::Array(items) => items.iter().any(|v| contains_key(v, key)),
        _ => false,
    }
}

/// Texto que describe el esquema para proveedores sin salida estructurada nativa.
pub fn schema_instruction(schema: &serde_json::Value) -> String {
    format!(
        "Responde SOLO con un objeto JSON que cumpla este JSON Schema, sin texto adicional ni bloques de código:\n{}",
        serde_json::to_string_pretty(&wire_schema(schema)).unwrap_or_default()
    )
}

/// `system` + (opcional) instrucción de esquema.
pub fn system_with_schema(request: &LlmRequest, include_schema: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = &request.system {
        parts.push(s.clone());
    }
    if include_schema && let Some(schema) = &request.json_schema {
        parts.push(schema_instruction(schema));
    }
    if parts.is_empty() { None } else { Some(parts.join("\n\n")) }
}

/// Un único trozo (proveedores sin streaming real).
pub fn single_chunk(text: String) -> EventStream<PortResult<String>> {
    Box::pin(futures::stream::iter(vec![Ok(text)]))
}

/// Comprueba que el binario existe ANTES de lanzar, con mensaje claro.
pub async fn ensure_binary(path: &Path, name: &str) -> PortResult<()> {
    match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() => Ok(()),
        _ => Err(PortError::Unavailable(format!(
            "{name} no encontrado en {}. Revisa la ruta en Ajustes > IA.",
            path.display()
        ))),
    }
}

/// Últimas líneas de stderr para mensajes de error.
pub fn tail(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let s = s.trim();
    let n = s.chars().count();
    if n > 600 {
        format!("…{}", s.chars().skip(n - 600).collect::<String>())
    } else {
        s.to_owned()
    }
}

/// Principio de un texto largo (para personas: el motivo suele ir al inicio).
pub fn head(text: &str, max_chars: usize) -> String {
    let s = text.trim();
    let n = s.chars().count();
    if n > max_chars {
        format!("{}…", s.chars().take(max_chars).collect::<String>())
    } else {
        s.to_owned()
    }
}

/// Motivo útil en un JSON de CLI (`result`, `error` o `errors`) si lo hay.
pub fn useful_cli_json_error(stdout: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(stdout).ok()?;
    if let Some(s) = v.get("result").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    if let Some(msg) = json_error_message(v.get("error")) {
        return Some(msg);
    }
    if let Some(arr) = v.get("errors").and_then(|x| x.as_array()) {
        let parts: Vec<String> = arr.iter().filter_map(|e| json_error_message(Some(e))).collect();
        if !parts.is_empty() {
            return Some(parts.join("; "));
        }
    }
    None
}

fn json_error_message(v: Option<&serde_json::Value>) -> Option<String> {
    let v = v?;
    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    if let Some(s) = v.get("message").and_then(|m| m.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    None
}

/// Detalle cuando un CLI termina con código ≠ 0: JSON útil de stdout, si no
/// stderr, si no el principio de stdout; nunca las estadísticas del final.
pub fn cli_failure_detail(stdout: &[u8], stderr: &[u8]) -> String {
    if let Some(msg) = useful_cli_json_error(stdout) {
        return head(&msg, 600);
    }
    let err = String::from_utf8_lossy(stderr);
    let err = err.trim();
    if !err.is_empty() {
        return head(err, 600);
    }
    let out = String::from_utf8_lossy(stdout);
    let out = out.trim();
    if !out.is_empty() {
        return head(out, 600);
    }
    "el CLI no dio detalles".into()
}

pub fn temp_dir() -> PortResult<tempfile::TempDir> {
    tempfile::tempdir().map_err(|e| PortError::Io(format!("directorio temporal: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(role: Role, c: &str) -> LlmMessage {
        LlmMessage { role, content: c.into() }
    }

    #[test]
    fn single_user_message_is_verbatim() {
        assert_eq!(flatten_messages(&[m(Role::User, "hola")]), "hola");
    }

    #[test]
    fn multi_turn_is_labelled() {
        let s = flatten_messages(&[m(Role::User, "a"), m(Role::Assistant, "b"), m(Role::User, "c")]);
        assert_eq!(s, "[Usuario]\na\n\n[Asistente]\nb\n\n[Usuario]\nc");
    }

    #[test]
    fn wire_schema_strips_meta_schema_everywhere_and_keeps_defs() {
        let raw = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"t": {"$ref": "#/$defs/t"}, "x": {"$schema": "x", "type": "string"}},
            "$defs": {"t": {"type": "object", "properties": {"sub": {"type": "array", "items": {"$ref": "#/$defs/t"}}}}}
        });
        let w = wire_schema(&raw);
        assert!(!contains_key(&w, "$schema"));
        assert_eq!(w["$defs"]["t"]["type"], "object");
        assert_eq!(w["properties"]["t"]["$ref"], "#/$defs/t");
        assert_eq!(w["properties"]["x"]["type"], "string");
    }

    #[tokio::test]
    async fn missing_binary_has_clear_spanish_message() {
        let err = ensure_binary(Path::new("/no/existe/claude"), "claude").await.expect_err("err");
        assert!(matches!(&err, PortError::Unavailable(m) if m.starts_with("claude no encontrado en /no/existe/claude")));
    }

    #[test]
    fn head_keeps_the_beginning_not_the_end() {
        let long = "motivo al inicio ".to_owned() + &"x".repeat(700);
        let h = head(&long, 600);
        assert!(h.starts_with("motivo al inicio"), "{h}");
        assert!(h.ends_with('…'), "{h}");
        assert_eq!(h.chars().count(), 601); // 600 + …
    }

    #[test]
    fn cli_failure_prefers_json_result_over_trailing_stats() {
        // Como `claude -p`: el motivo va en `result` al principio; al final hay estadísticas.
        let json = format!(
            r#"{{"type":"result","is_error":true,"result":"You've hit your limit · resets 8pm","depth":0,"spawned_by_subagents":0,"padding":"{}"}}"#,
            "z".repeat(800)
        );
        let detail = cli_failure_detail(json.as_bytes(), b"");
        assert!(detail.starts_with("You've hit your limit"), "{detail}");
        assert!(!detail.contains("padding") && !detail.contains("spawned"), "{detail}");
    }

    #[test]
    fn cli_failure_reads_error_and_errors_fields() {
        assert_eq!(
            cli_failure_detail(br#"{"error":"not logged in"}"#, b""),
            "not logged in"
        );
        assert_eq!(
            cli_failure_detail(br#"{"error":{"message":"quota exceeded"}}"#, b""),
            "quota exceeded"
        );
        assert_eq!(
            cli_failure_detail(br#"{"errors":[{"message":"a"},{"message":"b"}]}"#, b""),
            "a; b"
        );
    }

    #[test]
    fn cli_failure_falls_back_to_stderr_then_stdout_head_then_default() {
        assert_eq!(cli_failure_detail(b"", b"  Invalid API key  \n"), "Invalid API key");
        let long_out = format!("inicio-del-error {}", "t".repeat(700));
        let d = cli_failure_detail(long_out.as_bytes(), b"");
        assert!(d.starts_with("inicio-del-error"), "{d}");
        assert!(d.ends_with('…'), "{d}");
        assert_eq!(cli_failure_detail(b"", b""), "el CLI no dio detalles");
        // Sin JSON útil: stderr gana a un stdout largo de estadísticas.
        assert_eq!(cli_failure_detail(br#"{"depth":0}"#, b"boom"), "boom");
    }
}
