import { Captions, Check, Pencil } from "lucide-react";
import { useMemo, useState } from "react";
import type { Speaker, SpeakerNameSuggestion, Transcript } from "../../api";
import { formatClock, speakerColor } from "../../shared/format";
import { Highlight } from "../../shared/textSearch";
import { FindBar } from "../../shared/ui/FindBar";
import { useFindShortcut, useLineSearch, type RemoteMatch } from "../../shared/useLineSearch";
import { Avatar, Button, EmptyState, IconButton } from "../../shared/ui/ui";

interface Props {
  transcript: Transcript;
  voiceprintNames: string[];
  currentMs: number;
  onSeek(ms: number): void;
  onRename(speakerId: string, name: string, remember: boolean): void;
  /** Búsqueda del backend (`meeting_search_transcript`); sin ella, o si devuelve `null`, se filtra aquí. */
  onSearch?(query: string): Promise<RemoteMatch[] | null>;
}

const nameOf = (s: Speaker): string => s.displayName ?? s.label;

function suggestionsFor(speaker: Speaker, voiceprintNames: string[], others: string[]): SpeakerNameSuggestion[] {
  const out: SpeakerNameSuggestion[] = [...(speaker.nameSuggestions ?? [])];
  const seen = new Set(out.map((s) => s.name.trim().toLowerCase()));
  const push = (name: string, evidence: string, source: string) => {
    const n = name.trim();
    if (!n || seen.has(n.toLowerCase())) return;
    if (speaker.displayName && speaker.displayName.trim().toLowerCase() === n.toLowerCase() && source !== "transcript") return;
    seen.add(n.toLowerCase());
    out.push({ name: n, evidence, source });
  };
  if (speaker.displayName && speaker.nameEvidence) {
    push(speaker.displayName, speaker.nameEvidence, "transcript");
  }
  for (const n of voiceprintNames) push(n, "voz recordada", "voiceprint");
  for (const n of others) push(n, "usado en esta reunión", "history");
  return out;
}

function RenameForm({
  speaker,
  suggestions,
  onSave,
  onCancel,
}: {
  speaker: Speaker;
  suggestions: SpeakerNameSuggestion[];
  onSave(name: string, remember: boolean): void;
  onCancel(): void;
}) {
  const unnamed = !speaker.displayName;
  const [value, setValue] = useState(unnamed ? "" : nameOf(speaker));
  const [remember, setRemember] = useState(true);
  const listId = `vp-${speaker.id}`;
  return (
    <form
      className="rename-form"
      onSubmit={(e) => {
        e.preventDefault();
        if (value.trim()) onSave(value.trim(), remember);
      }}
    >
      {suggestions.length > 0 ? (
        <ul className="rename-suggestions" aria-label="Nombres sugeridos">
          {suggestions.map((s) => (
            <li key={`${s.source}-${s.name}`}>
              <button
                type="button"
                className="rename-suggestion"
                onClick={() => setValue(s.name)}
              >
                <span className="rename-suggestion-name">{s.name}</span>
                {s.evidence ? <span className="rename-suggestion-evidence muted">{s.evidence}</span> : null}
              </button>
            </li>
          ))}
        </ul>
      ) : null}
      <input
        role="combobox"
        aria-label="Nombre del hablante"
        aria-expanded={suggestions.length > 0}
        list={listId}
        value={value}
        onChange={(e) => setValue(e.target.value)}
        autoFocus
      />
      <datalist id={listId}>
        {suggestions.map((s) => (
          <option key={`dl-${s.name}`} value={s.name} />
        ))}
      </datalist>
      <label className="check">
        <input type="checkbox" className="check-box" aria-label="Recordar esta voz" checked={remember} onChange={(e) => setRemember(e.target.checked)} />
        Recordar esta voz
      </label>
      <Button small variant="primary" type="submit" aria-label="Guardar nombre">
        Guardar
      </Button>
      <Button small variant="ghost" onClick={onCancel}>
        Cancelar
      </Button>
    </form>
  );
}

export function TranscriptTab({ transcript, voiceprintNames, currentMs, onSeek, onRename, onSearch }: Props) {
  const [editing, setEditing] = useState<string | null>(null);
  const lines = useMemo(() => transcript.utterances.map((u) => ({ id: u.idx, text: u.text, at: u.start })), [transcript.utterances]);
  const search = useLineSearch(lines, { remote: onSearch, onJump: (hit) => onSeek(hit.at) });
  useFindShortcut(search.input);
  const index = new Map(transcript.speakers.map((s, i) => [s.id, i]));
  const byId = new Map(transcript.speakers.map((s) => [s.id, s]));
  const namedOthers = transcript.speakers.filter((s) => !s.isMe && s.displayName).map((s) => s.displayName!);

  if (transcript.utterances.length === 0) {
    return <EmptyState icon={<Captions size={26} strokeWidth={1.7} />} title="Sin transcripción" hint="Aparecerá aquí cuando termine la transcripción." />;
  }

  return (
    <div className="transcript" ref={search.container}>
      <div className="transcript-find">
        <FindBar label="Buscar en la transcripción" placeholder="Buscar en la transcripción…" query={search.query} onQuery={search.setQuery} count={search.count} index={search.index} onNext={search.next} onPrev={search.prev} inputRef={search.input} />
      </div>
      <ul className="speakers" aria-label="Hablantes">
        {transcript.speakers.map((s, i) => {
          const suggested = !s.isMe && !s.confirmed && (s.nameSource === "voiceprint" || s.nameSource === "appUi" || s.nameSource === "transcript") && s.displayName;
          const unnamed = !s.isMe && !s.displayName;
          return (
            <li key={s.id} className={`speaker-chip${editing === s.id ? " speaker-chip-editing" : ""}`}>
              <Avatar name={nameOf(s)} color={speakerColor(i)} size="sm" />
              {editing === s.id ? (
                <RenameForm
                  speaker={s}
                  suggestions={suggestionsFor(s, voiceprintNames, namedOthers.filter((n) => n !== s.displayName))}
                  onCancel={() => setEditing(null)}
                  onSave={(n, r) => {
                    onRename(s.id, n, r);
                    setEditing(null);
                  }}
                />
              ) : (
                <>
                  {unnamed ? (
                    <button type="button" className="speaker-name speaker-name-btn" onClick={() => setEditing(s.id)}>
                      {nameOf(s)}
                    </button>
                  ) : (
                    <span className="speaker-name">{nameOf(s)}</span>
                  )}
                  {s.isMe ? <span className="speaker-me">tú</span> : null}
                  {suggested ? (
                    <span className="suggestion">
                      ¿Es {s.displayName}?
                      {s.nameEvidence ? <span className="suggestion-evidence muted"> «{s.nameEvidence}»</span> : null}
                      <Button small capsule variant="primary" icon={<Check size={11} strokeWidth={2.8} aria-hidden />} aria-label={`Confirmar a ${s.displayName}`} onClick={() => onRename(s.id, s.displayName!, true)}>
                        Confirmar
                      </Button>
                    </span>
                  ) : null}
                  {!s.isMe ? (
                    <IconButton small label={`Renombrar a ${nameOf(s)}`} onClick={() => setEditing(s.id)}>
                      <Pencil size={11} strokeWidth={2.2} aria-hidden />
                    </IconButton>
                  ) : null}
                </>
              )}
            </li>
          );
        })}
      </ul>
      <ol className="lines card">
        {transcript.utterances.map((u, i) => {
          const s = byId.get(u.speakerId);
          const active = currentMs >= u.start && currentMs < u.end;
          const first = transcript.utterances[i - 1]?.speakerId !== u.speakerId;
          const color = speakerColor(index.get(u.speakerId) ?? 0);
          const name = s ? nameOf(s) : "?";
          const found = search.rangesFor(u.idx);
          return (
            <li key={u.idx} className={first ? "turn" : undefined}>
              <button type="button" className={`line${active ? " line-active" : ""}`} aria-current={active ? "true" : undefined} onClick={() => onSeek(u.start)}>
                <span className="line-gutter">{first ? <Avatar name={name} color={color} /> : null}</span>
                <span className="line-body">
                  {first ? (
                    <span className="line-speaker" style={{ color }}>
                      {name}
                    </span>
                  ) : null}
                  <span className="line-text">
                    <Highlight text={u.text} ranges={found.ranges} activeIndex={found.activeIndex} />
                  </span>
                </span>
                <span className="line-time num">{formatClock(u.start)}</span>
              </button>
            </li>
          );
        })}
      </ol>
    </div>
  );
}
