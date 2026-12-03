import { Headphones } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { formatClock, formatDuration } from "../../shared/format";
import { Button, Modal, errorMessage } from "../../shared/ui/ui";
import { voiceActivity } from "../player/AudioPlayer";

interface Span {
  start: number;
  end: number;
}

interface Props {
  /** Duración de la reunión (ms). */
  duration: number;
  /** Donde está el reproductor: lo normal es pararlo donde acabó la llamada. */
  startAt: number;
  /** Intervalos con voz (ms): se ve dónde dejó de hablar la gente. */
  activity: Span[];
  /** Reproduce desde ese punto (ms). */
  onListen(at: number): void;
  onClose(): void;
  onTrim(end: number): Promise<void>;
}

const BARS = 120;
/** «Escuchar el corte» arranca un poco antes para oír cómo termina. */
const LISTEN_BEFORE_MS = 5_000;

/** «1:02:03», «12:30» o «45» (segundos) → ms. `null` si no se entiende. */
export function parseClock(text: string): number | null {
  const parts = text.trim().split(":");
  if (parts.length > 3 || parts.some((p) => !/^\d+$/.test(p))) return null;
  return parts.reduce((acc, p) => acc * 60 + Number(p), 0) * 1000;
}

/** Confirmación del recorte: lo grabado desde ese punto se borra y se reprocesa. */
export function TrimMeetingDialog({ duration, startAt, activity, onListen, onClose, onTrim }: Props) {
  const [text, setText] = useState(startAt > 0 && startAt < duration ? formatClock(startAt) : "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const slider = useRef<HTMLInputElement>(null);
  const bars = useMemo(() => voiceActivity(activity, duration, BARS), [activity, duration]);

  useEffect(() => {
    slider.current?.focus();
  }, []);

  const end = parseClock(text);
  const valid = end !== null && end > 0 && end < duration;
  const cutAt = valid ? end / duration : 1;
  const close = () => {
    if (!busy) onClose();
  };
  const trim = async () => {
    if (!valid || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onTrim(end);
    } catch (e) {
      setBusy(false);
      setError(errorMessage(e));
      return;
    }
    onClose();
  };

  return (
    <Modal label="Recortar reunión" onClose={close} className="delete-meeting-dialog trim-meeting-dialog">
      <form
        aria-busy={busy}
        onSubmit={(e) => {
          e.preventDefault();
          void trim();
        }}
      >
        <h2>¿Recortar la reunión?</h2>
        <p className="muted">Arrastra sobre la onda hasta donde acabó la llamada. Lo de la derecha se borra.</p>
        <div className="trim-wave">
          <div className="wave" aria-hidden>
            {bars.map((v, i) => (
              <span key={i} className={`wave-bar${(i + 0.5) / bars.length > cutAt ? " wave-bar-cut" : " wave-bar-played"}`} style={{ height: `${Math.round(14 + 86 * Math.sqrt(v))}%` }} />
            ))}
          </div>
          {valid ? <span className="trim-line" style={{ left: `${cutAt * 100}%` }} aria-hidden /> : null}
          <input
            ref={slider}
            type="range"
            className="player-seek"
            aria-label="Punto de corte"
            aria-valuetext={valid ? formatClock(end) : "sin elegir"}
            min={0}
            max={Math.round(duration)}
            step={1000}
            value={valid ? end : duration}
            disabled={busy}
            onChange={(e) => setText(formatClock(Number(e.target.value)))}
          />
        </div>
        <div className="trim-at">
          <label>
            Cortar en
            <input aria-label="Cortar en" inputMode="numeric" placeholder="mm:ss" autoComplete="off" value={text} disabled={busy} onChange={(e) => setText(e.target.value)} />
          </label>
          <span className="muted">de {formatClock(duration)}</span>
          <span className="spacer" />
          <Button small capsule type="button" icon={<Headphones size={14} aria-hidden />} disabled={!valid || busy} onClick={() => valid && onListen(Math.max(0, end - LISTEN_BEFORE_MS))}>
            Escuchar el corte
          </Button>
        </div>
        <p>
          {valid
            ? `Se borrarán los últimos ${formatDuration(duration - end)}: audio, transcripción y capturas de ese tramo. Después se vuelve a procesar la reunión. No se puede deshacer.`
            : `Elige un momento entre 00:01 y ${formatClock(duration - 1000)}.`}
        </p>
        {error ? <p role="alert" className="error">{error}</p> : null}
        <div className="delete-meeting-actions">
          <Button capsule type="button" disabled={busy} onClick={close}>Cancelar</Button>
          <Button capsule variant="danger" type="submit" disabled={!valid || busy}>
            {busy ? "Recortando…" : "Recortar"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
