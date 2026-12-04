import { useEffect, useRef, useState } from "react";
import { useApi } from "../../app/ApiContext";
import { errorMessage } from "../../shared/ui/ui";

/** Se guarda sola al dejar de escribir este rato. */
const SAVE_AFTER_MS = 700;

/**
 * «Nota para mí» durante la reunión: la misma que luego sale en su ficha. Se guarda al
 * dejar de escribir, al salir del campo y al cerrarse la vista (parar la grabación).
 */
export function LiveNote({ meetingId }: { meetingId: string }) {
  const api = useApi();
  const [draft, setDraft] = useState("");
  const [ready, setReady] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const latest = useRef("");
  /** Lo último guardado; `null` si no se sabe (falló): hay que volver a intentarlo. */
  const saved = useRef<string | null>("");
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const mounted = useRef(true);

  const save = () => {
    clearTimeout(timer.current);
    const note = latest.current;
    if (saved.current !== null && note.trim() === saved.current.trim()) return;
    saved.current = note;
    api.meetingSetNote(meetingId, note).then(
      () => mounted.current && setError(null),
      (e: unknown) => {
        saved.current = null;
        if (mounted.current) setError(`No se ha podido guardar la nota: ${errorMessage(e)}`);
      },
    );
  };
  const saveNow = useRef(save);
  saveNow.current = save;

  useEffect(() => {
    mounted.current = true;
    let current = true;
    // Sin saber qué hay guardado no se enseña: escribir encima borraría la nota.
    api.meetingGet(meetingId).then(
      (d) => {
        if (!current) return;
        const note = d.meeting.userNote ?? "";
        latest.current = note;
        saved.current = note;
        setDraft(note);
        setReady(true);
      },
      () => {},
    );
    return () => {
      current = false;
      mounted.current = false;
      saveNow.current();
    };
  }, [api, meetingId]);

  if (!ready) return null;
  return (
    <div className="meeting-note live-note">
      <label htmlFor="live-note">Nota para mí</label>
      <textarea
        id="live-note"
        rows={3}
        value={draft}
        placeholder="Algo que quieras recordar o que el acta tenga en cuenta. Solo la ves tú."
        onChange={(e) => {
          latest.current = e.target.value;
          setDraft(e.target.value);
          clearTimeout(timer.current);
          timer.current = setTimeout(() => saveNow.current(), SAVE_AFTER_MS);
        }}
        onBlur={save}
      />
      {error ? <p role="alert" className="error">{error}</p> : null}
    </div>
  );
}
