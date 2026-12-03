import { History, SquarePen } from "lucide-react";
import { useState } from "react";
import type { ChatThread } from "../../api";
import { useApi } from "../../app/ApiContext";
import { usePopover } from "../../shared/ui/usePopover";

interface Props {
  /** Hay algo en pantalla: si no, ya se está en un chat nuevo. */
  canStartNew: boolean;
  /** Los demás chats de este mismo sitio, el más reciente primero. */
  others: ChatThread[];
  onNew(): void;
  onOpen(t: ChatThread): void;
}

interface Row {
  thread: ChatThread;
  question: string;
}

const when = (ms: number): string => new Date(ms).toLocaleString("es-ES", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

/** «Chat nuevo» y «Chats anteriores», en la barra de escribir para tenerlos siempre a mano. */
export function ChatTools({ canStartNew, others, onNew, onOpen }: Props) {
  const api = useApi();
  const { open, setOpen, close, root, trigger } = usePopover<HTMLSpanElement>();
  const [rows, setRows] = useState<Row[] | null>(null);
  const [failed, setFailed] = useState(false);

  // Todos los chats de una reunión se llaman igual: se distinguen por su primera pregunta.
  const load = async () => {
    setRows(null);
    setFailed(false);
    try {
      const all = await Promise.all(
        others.map(async (thread) => ({ thread, question: (await api.chatMessagesList(thread.id)).find((m) => m.role === "user")?.content ?? "" })),
      );
      setRows(all.filter((r) => r.question !== ""));
    } catch {
      setFailed(true);
    }
  };

  return (
    <>
      {canStartNew ? (
        <button type="button" className="chat-tool" onClick={onNew}>
          <SquarePen size={13} strokeWidth={2.1} aria-hidden />
          Chat nuevo
        </button>
      ) : null}
      {others.length > 0 ? (
        <span className="chat-history" ref={root}>
          <button
            ref={trigger}
            type="button"
            className="chat-tool"
            aria-haspopup="menu"
            aria-expanded={open}
            onClick={() => {
              if (!open) void load();
              setOpen(!open);
            }}
          >
            <History size={13} strokeWidth={2.1} aria-hidden />
            Anteriores
          </button>
          {open ? (
            <div role="menu" aria-label="Chats anteriores" className="menu glass-thick">
              {failed ? <p className="menu-empty">No se han podido leer los chats.</p> : null}
              {!failed && rows === null ? <p className="menu-empty">Buscando…</p> : null}
              {rows?.length === 0 ? <p className="menu-empty">No hay otros chats.</p> : null}
              {rows?.map(({ thread, question }) => (
                <button
                  key={thread.id}
                  type="button"
                  role="menuitem"
                  className="menu-item"
                  title={question}
                  onClick={() => {
                    close();
                    onOpen(thread);
                  }}
                >
                  <span className="menu-item-text">{question}</span>
                  <span className="menu-note">{when(thread.updatedAt)}</span>
                </button>
              ))}
            </div>
          ) : null}
        </span>
      ) : null}
    </>
  );
}
