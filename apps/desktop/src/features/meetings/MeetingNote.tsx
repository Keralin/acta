import { useEffect, useRef, useState } from "react";

interface Props {
  /** Nota guardada (null = sin nota). */
  saved: string | null | undefined;
  onSave: (note: string) => void;
}

/** «Nota para mí»: privada; se guarda al salir del campo y va al acta como contexto. */
export function MeetingNote({ saved, onSave }: Props) {
  const [draft, setDraft] = useState(saved ?? "");
  // Si la nota cambia por fuera (p. ej. la escrita en directo, que acaba de guardarse) y
  // aquí no se ha tocado, se enseña la nueva: si no, al salir del campo se borraría.
  const base = useRef(saved ?? "");
  useEffect(() => {
    const next = saved ?? "";
    const before = base.current;
    base.current = next;
    setDraft((d) => (d === before ? next : d));
  }, [saved]);
  return (
    <div className="meeting-note">
      <label htmlFor="meeting-note">Nota para mí</label>
      <textarea
        id="meeting-note"
        rows={2}
        value={draft}
        placeholder="Algo que quieras recordar o que el acta tenga en cuenta. Solo la ves tú."
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => {
          if (draft.trim() !== (saved ?? "").trim()) onSave(draft);
        }}
      />
    </div>
  );
}
