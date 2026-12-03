import type { LiveSegment } from "../../api";
import { colorForName, formatClock } from "../../shared/format";
import { Highlight, type Range } from "../../shared/textSearch";
import { Avatar } from "../../shared/ui/ui";

/** `"yo"` y `"otros"` son las dos pistas; lo demás ya es un nombre (Hablante N, huella, Teams). */
export const liveSpeakerName = (speaker: string): string => (speaker === "yo" ? "Yo" : speaker === "otros" ? "Otros" : speaker);

/** Color estable: Yo / Otros fijos; «Hablante N» y nombres reales por hash. */
export const speakerTint = (speaker: string): string =>
  speaker === "yo" ? "var(--accent)" : speaker === "otros" ? "#2f9e7a" : colorForName(speaker);

interface Props {
  segments: LiveSegment[];
  /** Coincidencias de la búsqueda para cada segmento. */
  rangesFor?(id: string): { ranges: Range[]; activeIndex: number };
  /** Segmento señalado (una cita de la respuesta). */
  flashId?: string | null;
}

/** Agrupa frases consecutivas del mismo hablante. */
export function groupBySpeaker(segments: LiveSegment[]): { speaker: string; segments: LiveSegment[] }[] {
  const groups: { speaker: string; segments: LiveSegment[] }[] = [];
  for (const s of segments) {
    const last = groups[groups.length - 1];
    if (last && last.speaker === s.speaker) {
      last.segments.push(s);
    } else {
      groups.push({ speaker: s.speaker, segments: [s] });
    }
  }
  return groups;
}

/** Transcripción tomada en directo: quién, qué y cuándo. Cabecera por cambio de hablante (pegajosa al hacer scroll). */
export function LiveLines({ segments, rangesFor, flashId }: Props) {
  const groups = groupBySpeaker(segments);
  return (
    <ol className="lines live-lines">
      {groups.map((g, gi) => {
        const name = liveSpeakerName(g.speaker);
        const color = speakerTint(g.speaker);
        return (
          <li key={`${g.speaker}-${g.segments[0]?.id ?? gi}`} className="live-turn">
            <div className="live-turn-head" style={{ color }}>
              <Avatar name={name} color={color} />
              <span className="line-speaker" style={{ color }}>
                {name}
              </span>
            </div>
            <ol className="live-turn-lines">
              {g.segments.map((s) => {
                const found = rangesFor?.(s.id) ?? { ranges: [], activeIndex: -1 };
                return (
                  <li key={s.id} data-seg={s.id}>
                    <div className={`line live-line${s.final ? "" : " line-partial"}${flashId === s.id ? " line-flash" : ""}`}>
                      <span className="line-gutter" />
                      <span className="line-body">
                        <span className="line-text">
                          <Highlight text={s.text} ranges={found.ranges} activeIndex={found.activeIndex} />
                        </span>
                      </span>
                      <span className="line-time num">{formatClock(s.startMs)}</span>
                    </div>
                  </li>
                );
              })}
            </ol>
          </li>
        );
      })}
    </ol>
  );
}
