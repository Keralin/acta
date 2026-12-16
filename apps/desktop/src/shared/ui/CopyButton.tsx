import { Check, Copy } from "lucide-react";
import { useEffect, useState } from "react";

interface Props {
  label: string;
  text: string;
  /** El mismo texto con formato: cada app pega la versión que entiende. */
  html?: () => string;
  /** Botón con el texto a la vista, en vez de solo el icono. */
  labelled?: boolean;
  onResult?(ok: boolean): void;
}

async function copy(text: string, html?: () => string): Promise<void> {
  if (html && typeof ClipboardItem !== "undefined") {
    try {
      const blob = (type: string, body: string) => new Blob([body], { type });
      await navigator.clipboard.write([new ClipboardItem({ "text/html": blob("text/html", html()), "text/plain": blob("text/plain", text) })]);
      return;
    } catch {
      // Sin formato sigue siendo útil: se intenta como texto.
    }
  }
  await navigator.clipboard.writeText(text);
}

/** Copia al portapapeles y lo confirma un momento. */
export function CopyButton({ label: idle, text, html, labelled, onResult }: Props) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const id = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(id);
  }, [copied]);
  const label = copied ? "Copiado" : idle;
  return (
    <button
      type="button"
      className={labelled ? "btn btn-secondary btn-sm btn-capsule" : "msg-action"}
      aria-label={label}
      title={label}
      onClick={() => {
        void copy(text, html).then(
          () => {
            setCopied(true);
            onResult?.(true);
          },
          () => onResult?.(false),
        );
      }}
    >
      {copied ? <Check size={13} strokeWidth={2.6} aria-hidden /> : <Copy size={13} strokeWidth={2} aria-hidden />}
      {labelled ? label : null}
    </button>
  );
}
