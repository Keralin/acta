import { describe, expect, it } from "vitest";
import { sampleMeeting } from "../../api/mock";
import { minutesHtml, minutesMarkdown } from "./minutesMarkdown";

const { meeting, minutes } = sampleMeeting();
const task = minutes!.actionItems[0]!;
const at = { title: "Plan Q1", startedAt: new Date(2026, 10, 20, 9, 5).getTime() };

describe("minutesMarkdown", () => {
  it("lleva título, fecha, resumen, decisiones y tareas con responsable y fecha", () => {
    const md = minutesMarkdown(at, {
      ...minutes!,
      actionItems: [task, { ...task, text: "Revisar contrato", ownerName: "Ana", isMine: false, due: null, done: true }, { ...task, text: "Reservar sala", ownerName: null, due: null }],
    });
    expect(md).toMatch(/^# Plan Q1\n\n\*20 de noviembre de 2026.*9:05\*\n\n- Se revisó el plan del trimestre\.\n\n/);
    expect(md).toContain("## Decisiones\n\n- Lanzar el lunes\n\n");
    expect(md).toContain("## Tareas\n\n- [ ] Enviar presupuesto (Edu, viernes)\n- [x] Revisar contrato (Ana)\n- [ ] Reservar sala\n");
  });

  it("sin decisiones ni tareas no deja secciones vacías", () => {
    expect(minutesMarkdown(meeting, { ...minutes!, decisions: [], actionItems: [] })).not.toContain("##");
  });

  it("un salto de línea en una tarea o decisión no parte la lista", () => {
    const md = minutesMarkdown(at, { ...minutes!, decisions: [{ ...minutes!.decisions[0]!, text: "Lanzar\n\nel lunes" }], actionItems: [{ ...task, text: "Enviar\npresupuesto" }] });
    expect(md).toContain("- Lanzar el lunes\n");
    expect(md).toContain("- [ ] Enviar presupuesto (Edu, viernes)\n");
  });

  it("nunca incluye la nota personal", () => {
    const md = minutesMarkdown(meeting, { ...minutes!, summaryMd: "## Plan\n\n- Uno\n\n## Nota personal\n\nPedir descuento a Ana\n\n## Otra cosa mía\n\nSecreto" });
    expect(md).toContain("## Plan\n\n- Uno\n\n## Decisiones");
    expect(md).not.toMatch(/Nota personal|descuento|Secreto/);
  });
});

describe("minutesHtml", () => {
  it("las tareas son viñetas y las hechas llevan ✓", () => {
    const html = minutesHtml("## Tareas\n\n- [ ] Una (Ana)\n- [x] Otra");
    expect(html).toContain("<li>Una (Ana)</li><li>✓ Otra</li>");
  });
});
