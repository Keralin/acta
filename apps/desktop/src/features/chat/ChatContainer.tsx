import { useCallback, useEffect, useRef, useState } from "react";
import type { ChatMessage, ChatScope, ChatThread, Citation } from "../../api";
import { useApi, useApiEvent } from "../../app/ApiContext";
import { errorMessage } from "../../shared/ui/ui";
import { ChatTools } from "./ChatTools";
import { ChatView } from "./ChatView";
import { chatScopeKey, useChatModel } from "./useChatModel";

interface Props {
  scope: ChatScope;
  placeholder?: string;
  suggestions?: string[];
  variant?: "page" | "panel";
  onCitation(c: Citation): void;
}

export function ChatContainer({ scope, placeholder, suggestions, variant, onCitation }: Props) {
  const api = useApi();
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [streams, setStreams] = useState<Record<string, string>>({});
  const [stopped, setStopped] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { model, llm, pick, loadProviders, providerNames } = useChatModel(chatScopeKey(scope));
  const thread = useRef<ChatThread | null>(null);
  const [threads, setThreads] = useState<ChatThread[]>([]);
  const [currentId, setCurrentId] = useState<string | null>(null);
  /** Cambia al pasar a otro chat: lo que llegue tarde del anterior no se pinta en este. */
  const turn = useRef(0);
  /** Respuesta que se está esperando, y las que la persona ha detenido. */
  const pending = useRef<string | null>(null);
  /** «Detener» pulsado antes de saber el id de la respuesta: se cancela en cuanto llega. */
  const stopEarly = useRef(false);
  const ignored = useRef(new Set<string>());
  const streamsRef = useRef(streams);
  streamsRef.current = streams;
  const key = JSON.stringify(scope);

  const show = (t: ChatThread | null) => {
    thread.current = t;
    setCurrentId(t?.id ?? null);
  };

  const reload = useCallback(async () => {
    const t = thread.current;
    if (!t) return;
    const msgs = await api.chatMessagesList(t.id);
    if (thread.current?.id === t.id) setMessages(msgs);
  }, [api]);

  /** Deja la pantalla limpia. Lo que esté respondiendo el otro chat sigue y se guarda allí. */
  const clear = () => {
    turn.current += 1;
    pending.current = null;
    stopEarly.current = false;
    setMessages([]);
    setStreams({});
    setStopped({});
    setBusy(false);
    setError(null);
  };

  const refreshThreads = () => {
    const mine = turn.current;
    api.chatThreadsList(scope).then(
      (ts) => turn.current === mine && setThreads(ts),
      () => {},
    );
  };

  const startNew = () => {
    clear();
    show(null);
    refreshThreads();
  };

  const openThread = (t: ChatThread) => {
    clear();
    show(t);
    refreshThreads();
    const mine = turn.current;
    api.chatMessagesList(t.id).then(
      (msgs) => turn.current === mine && setMessages(msgs),
      (e: unknown) => turn.current === mine && setError(errorMessage(e)),
    );
  };

  useEffect(() => {
    let live = true;
    clear();
    show(null);
    setThreads([]);
    const mine = turn.current;
    void api.chatThreadsList(scope).then(async (ts) => {
      if (!live || turn.current !== mine) return;
      setThreads(ts);
      const t = ts[0];
      // Si ya se ha preguntado algo mientras cargaba, manda ese chat.
      if (!t || thread.current) return;
      show(t);
      const msgs = await api.chatMessagesList(t.id);
      if (live && turn.current === mine) setMessages(msgs);
    });
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, key]);

  useApiEvent("chat:delta", (d) => {
    if (d.threadId !== thread.current?.id) return;
    if (ignored.current.has(d.messageId)) return;
    if (d.error) setError(d.error);
    setStreams((prev) => (d.done ? omit(prev, d.messageId) : { ...prev, [d.messageId]: (prev[d.messageId] ?? "") + d.delta }));
    if (d.done) {
      if (pending.current === d.messageId) pending.current = null;
      setBusy(false);
      void reload();
    }
  });

  const send = async (text: string) => {
    setError(null);
    setBusy(true);
    stopEarly.current = false;
    const mine = turn.current;
    try {
      let t = thread.current;
      if (!t) {
        t = await api.chatThreadCreate(scope);
        if (turn.current === mine) show(t);
      }
      // Sin elección propia no se manda nada: responde el proveedor de chat de Ajustes.
      const { userMessage, assistantMessageId } = await api.chatSend(t.id, text, llm);
      // Se ha pasado a otro chat mientras se enviaba: la respuesta se guarda en el suyo.
      if (turn.current !== mine) return refreshThreads();
      setMessages((prev) => (prev.some((m) => m.id === userMessage.id) ? prev : [...prev, userMessage]));
      if (stopEarly.current) {
        stopEarly.current = false;
        ignored.current.add(assistantMessageId);
        cancel(assistantMessageId);
        return;
      }
      pending.current = assistantMessageId;
    } catch (e) {
      if (turn.current !== mine) return;
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  // Corta la generación en el backend. Si falla, la pantalla ya está detenida:
  // se deja constancia en la consola y nada más.
  const cancel = (id: string) => {
    api.chatCancel(id).catch((e: unknown) => console.warn("No se pudo detener la respuesta", e));
  };

  // «Detener»: se cancela la generación, se deja de escuchar esa respuesta y se
  // conserva lo que había llegado.
  const stop = () => {
    const id = pending.current;
    pending.current = null;
    if (!id) {
      // Aún no se sabe qué respuesta es: se cancela en cuanto `chatSend` la devuelva.
      stopEarly.current = busy;
      setBusy(false);
      return;
    }
    setBusy(false);
    ignored.current.add(id);
    cancel(id);
    const partial = streamsRef.current[id] ?? "";
    const t = thread.current;
    setStopped((prev) => ({ ...prev, [id]: partial }));
    setStreams((prev) => omit(prev, id));
    if (t) setMessages((prev) => (prev.some((m) => m.id === id) ? prev : [...prev, { id, threadId: t.id, role: "assistant", content: partial, citations: [], provider: null, createdAt: Date.now() }]));
  };

  const retry = () => {
    const lastQuestion = [...messages].reverse().find((m) => m.role === "user");
    if (lastQuestion) void send(lastQuestion.content);
  };

  return (
    <ChatView
      messages={messages}
      streams={streams}
      stopped={stopped}
      busy={busy}
      error={error}
      placeholder={placeholder}
      suggestions={suggestions}
      variant={variant}
      model={model}
      onPickModel={pick}
      loadProviders={loadProviders}
      providerNames={providerNames}
      onSend={(t) => void send(t)}
      onStop={stop}
      onRetry={messages.some((m) => m.role === "user") ? retry : undefined}
      onCitation={onCitation}
      tools={<ChatTools canStartNew={messages.length > 0} others={threads.filter((t) => t.id !== currentId)} onNew={startNew} onOpen={openThread} />}
    />
  );
}

function omit(rec: Record<string, string>, key: string): Record<string, string> {
  const { [key]: _gone, ...rest } = rec;
  return rest;
}
