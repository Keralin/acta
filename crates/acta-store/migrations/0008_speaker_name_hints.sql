-- Evidencia y candidatos de nombre (LLM / huella cercana / historial) para
-- renombrar con más contexto. Ajustes viejos: columnas con default vacío.
ALTER TABLE speakers ADD COLUMN name_evidence TEXT;
ALTER TABLE speakers ADD COLUMN name_suggestions TEXT NOT NULL DEFAULT '[]';
