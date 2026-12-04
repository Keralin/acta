import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { LiveSegment } from "../../api";
import { LiveLines, groupBySpeaker, liveSpeakerName, speakerTint } from "./LiveLines";

const seg = (id: string, speaker: string, text: string, startMs: number): LiveSegment => ({
  id,
  speaker,
  text,
  startMs,
  endMs: startMs + 1_500,
  final: true,
});

describe("LiveLines", () => {
  it("agrupa por hablante y enseña el nombre en cada cambio", () => {
    const segments = [
      seg("system-0", "Hablante 1", "Buenos días.", 0),
      seg("system-1", "Hablante 1", "Empezamos con el plan.", 2_000),
      seg("mic-0", "yo", "De acuerdo.", 5_000),
      seg("system-2", "Hablante 2", "Paso a las subcuentas.", 8_000),
      seg("system-3", "Hablante 1", "Gracias.", 12_000),
    ];
    expect(groupBySpeaker(segments).map((g) => [g.speaker, g.segments.length])).toEqual([
      ["Hablante 1", 2],
      ["yo", 1],
      ["Hablante 2", 1],
      ["Hablante 1", 1],
    ]);
    render(<LiveLines segments={segments} />);
    const heads = document.querySelectorAll(".live-turn-head .line-speaker");
    expect([...heads].map((el) => el.textContent)).toEqual(["Hablante 1", "Yo", "Hablante 2", "Hablante 1"]);
    expect(screen.getByText("Buenos días.")).toBeInTheDocument();
    expect(screen.getByText("Empezamos con el plan.")).toBeInTheDocument();
    // Cabecera por grupo (CSS sticky en .live-turn-head).
    expect(document.querySelectorAll(".live-turn-head")).toHaveLength(4);
  });

  it("Hablante N tiene color estable distinto de Otros", () => {
    expect(liveSpeakerName("Hablante 1")).toBe("Hablante 1");
    expect(speakerTint("Hablante 1")).not.toBe(speakerTint("otros"));
    expect(speakerTint("Hablante 1")).toBe(speakerTint("Hablante 1"));
    expect(speakerTint("Hablante 1")).not.toBe(speakerTint("Hablante 2"));
  });

  it("muestra Otros y un nombre real con su cabecera", () => {
    render(
      <LiveLines
        segments={[
          seg("system-0", "otros", "Todavía sin diarizar.", 0),
          seg("system-1", "Ana García", "Ya con nombre.", 3_000),
        ]}
      />,
    );
    expect(screen.getByText("Otros")).toBeInTheDocument();
    expect(screen.getByText("Ana García")).toBeInTheDocument();
    expect(document.querySelectorAll(".live-turn")).toHaveLength(2);
  });
});
