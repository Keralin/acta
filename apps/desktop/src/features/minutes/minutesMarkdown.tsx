import { renderToStaticMarkup } from "react-dom/server";
import type { ActionItem, MeetingSummary, Minutes } from "../../api";
import { Markdown } from "../../shared/Markdown";

// El acta guardada termina con la nota privada en esta sección (`with_note_section`, en acta-llm).
const PRIVATE_NOTE = /(^|\n)## Nota personal\n[\s\S]*$/;

/** Un salto de línea en el texto partiría la lista. */
const oneLine = (text: string): string => text.replace(/\s+/g, " ").trim();

function taskLine(t: ActionItem): string {
  const meta = [t.ownerName, t.due].filter(Boolean).join(", ");
  return `- [${t.done ? "x" : " "}] ${oneLine(t.text)}${meta ? ` (${meta})` : ""}`;
}

/** El acta en Markdown para pegarla fuera de acta, sin la nota personal. */
export function minutesMarkdown({ title, startedAt }: Pick<MeetingSummary, "title" | "startedAt">, { summaryMd, decisions, actionItems }: Minutes): string {
  const date = new Intl.DateTimeFormat("es-ES", { dateStyle: "long", timeStyle: "short" }).format(startedAt);
  const parts = [`# ${oneLine(title)}`, `*${date}*`, summaryMd.replace(PRIVATE_NOTE, "").trim()];
  if (decisions.length > 0) parts.push("## Decisiones", decisions.map((d) => `- ${oneLine(d.text)}`).join("\n"));
  if (actionItems.length > 0) parts.push("## Tareas", actionItems.map(taskLine).join("\n"));
  return `${parts.filter(Boolean).join("\n\n")}\n`;
}

/** El Markdown de `minutesMarkdown` con formato, para Google Docs, Notion o un correo. */
export function minutesHtml(md: string): string {
  // Google Docs no convierte las casillas al pegar: viñetas, y ✓ en las hechas.
  const source = md.replace(/^- \[ \] /gm, "- ").replace(/^- \[x\] /gm, "- ✓ ");
  // WebKit copia el color del tema: en oscuro el texto llegaría en blanco.
  return renderToStaticMarkup(
    <div style={{ color: "#000" }}>
      <Markdown document source={source} />
    </div>,
  );
}
