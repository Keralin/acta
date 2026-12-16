import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createMockApi } from "../../api";
import { sampleMeeting } from "../../api/mock";
import { ApiProvider } from "../../app/ApiContext";
import { Sidebar } from "../../app/Sidebar";
import { SettingsContainer } from "../settings/SettingsContainer";
import { MeetingDetailContainer } from "./MeetingDetailContainer";

function detail(
  withAudio = true,
  mutate: (d: ReturnType<typeof sampleMeeting>, controls: ReturnType<typeof createMockApi>["controls"]) => void = () => {},
) {
  const { api, controls } = createMockApi();
  const d = controls.state.meetings[0]!;
  d.audio = withAudio ? { mic: "/m/mic.wav", system: "/m/system.wav", mix: "/m/mix.wav" } : { mic: null, system: null, mix: null };
  mutate(d, controls);
  render(
    <ApiProvider api={api}>
      <MeetingDetailContainer meetingId={d.meeting.id} onBack={() => {}} onOpenMeeting={() => {}} />
    </ApiProvider>,
  );
  return { api, controls, d };
}

describe("descargas de la reunión", () => {
  describe("copiar acta", () => {
    class FakeItem {
      constructor(readonly data: Record<string, Blob>) {}
    }
    // El Blob de jsdom no tiene text().
    const read = (b: Blob) =>
      new Promise<string>((done) => {
        const r = new FileReader();
        r.onload = () => done(String(r.result));
        r.readAsText(b);
      });
    const clipboard = (methods: object) => {
      const u = userEvent.setup();
      vi.stubGlobal("ClipboardItem", FakeItem);
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: methods });
      return u;
    };
    const withNote = () =>
      detail(true, (x) => {
        x.minutes!.summaryMd += "\n\n## Nota personal\n\nPedir descuento";
      });
    afterEach(() => {
      vi.unstubAllGlobals();
    });

    it("copia con formato y en Markdown, sin la nota personal, y dice dónde pegarla", async () => {
      const write = vi.fn((_: FakeItem[]) => Promise.resolve());
      const u = clipboard({ write });
      const { d } = withNote();
      await u.click(await screen.findByRole("button", { name: "Copiar acta" }));
      expect(await screen.findByRole("button", { name: "Copiado" })).toBeInTheDocument();
      expect(screen.getByRole("status")).toHaveTextContent(/Google Docs/);
      const data = write.mock.calls[0]![0][0]!.data;
      const html = await read(data["text/html"]!);
      const md = await read(data["text/plain"]!);
      expect(html).toContain(`<h1>${d.meeting.title}</h1>`);
      expect(html).toContain("<h2>Tareas</h2>");
      expect(html).toMatch(/^<div style="color:#000">/);
      expect(html).toContain("<li>Enviar presupuesto");
      expect(md).toContain("- [ ] Enviar presupuesto");
      expect(html + md).not.toContain("Pedir descuento");
    });

    it("si no se puede copiar con formato, copia el Markdown", async () => {
      const writeText = vi.fn((_: string) => Promise.resolve());
      const u = clipboard({ write: () => Promise.reject(new Error("no")), writeText });
      withNote();
      await u.click(await screen.findByRole("button", { name: "Copiar acta" }));
      await screen.findByRole("button", { name: "Copiado" });
      expect(writeText.mock.calls[0]![0]).toContain("## Tareas");
    });

    it("si no se puede copiar, lo dice", async () => {
      const no = () => Promise.reject(new Error("no"));
      const u = clipboard({ write: no, writeText: no });
      withNote();
      await u.click(await screen.findByRole("button", { name: "Copiar acta" }));
      expect(await screen.findByRole("alert")).toHaveTextContent(/No se ha podido copiar/);
    });
  });

  it("descarga la transcripción en texto y en markdown y avisa de dónde queda", async () => {
    const { controls, d } = detail();
    await userEvent.click(await screen.findByRole("button", { name: "Descargar" }));
    await userEvent.click(screen.getByRole("menuitem", { name: /Transcripción \(\.txt\)/ }));
    await waitFor(() => expect(controls.state.exports).toEqual([{ kind: "transcript", meetingId: d.meeting.id, format: "txt" }]));
    expect(await screen.findByRole("status")).toHaveTextContent(/Descargas/);
    await userEvent.click(screen.getByRole("button", { name: "Descargar" }));
    await userEvent.click(screen.getByRole("menuitem", { name: /Transcripción \(\.md\)/ }));
    await waitFor(() => expect(controls.state.exports[1]).toEqual({ kind: "transcript", meetingId: d.meeting.id, format: "md" }));
  });

  it("ofrece la transcripción provisional mientras se identifican los hablantes", async () => {
    const { controls, d } = detail(true, (x, c) => {
      x.meeting.status = "processing";
      x.transcript.utterances = [];
      c.state.live[x.meeting.id] = [{ id: "system-0", speaker: "otros", text: "Seguimos con el plan.", startMs: 1_000, endMs: 2_000, final: true }];
    });
    await userEvent.click(await screen.findByRole("button", { name: "Descargar" }));
    const item = screen.getByRole("menuitem", { name: /Transcripción \(\.txt\)/ });
    expect(item).toBeEnabled();
    await userEvent.click(item);
    await waitFor(() => expect(controls.state.exports).toEqual([{ kind: "transcript", meetingId: d.meeting.id, format: "txt" }]));
  });

  it("sin texto, la transcripción está desactivada y dice por qué", async () => {
    detail(true, (x) => {
      x.meeting.status = "processing";
      x.transcript.utterances = [];
    });
    await userEvent.click(await screen.findByRole("button", { name: "Descargar" }));
    expect(screen.getByRole("menuitem", { name: /Transcripción \(\.txt\)/ })).toBeDisabled();
    expect(screen.getByText("Aún no hay texto que descargar.")).toBeInTheDocument();
  });

  it("si la descarga de la transcripción falla, lo cuenta", async () => {
    const { api } = detail();
    api.meetingExportTranscript = () => Promise.reject({ code: "notFound", message: "Esta reunión todavía no tiene transcripción." });
    await userEvent.click(await screen.findByRole("button", { name: "Descargar" }));
    await userEvent.click(screen.getByRole("menuitem", { name: /Transcripción \(\.txt\)/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("todavía no tiene transcripción");
  });

  it("descarga el audio y abre la carpeta de la reunión", async () => {
    const { controls, d } = detail();
    await userEvent.click(await screen.findByRole("button", { name: "Descargar" }));
    await userEvent.click(screen.getByRole("menuitem", { name: /Audio/ }));
    await waitFor(() => expect(controls.state.exports).toEqual([{ kind: "audio", meetingId: d.meeting.id }]));
    await userEvent.click(screen.getByRole("button", { name: "Descargar" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "Abrir carpeta de la reunión" }));
    await waitFor(() => expect(controls.state.folders).toEqual([`meeting:${d.meeting.id}`]));
  });

  it("sin audio, la opción de audio está desactivada", async () => {
    detail(false);
    await userEvent.click(await screen.findByRole("button", { name: "Descargar" }));
    expect(screen.getByRole("menuitem", { name: /Audio/ })).toBeDisabled();
  });

  it("si la descarga falla, lo cuenta", async () => {
    const { api } = detail();
    api.meetingExportAudio = () => Promise.reject({ code: "notFound", message: "Esta reunión no tiene audio disponible." });
    await userEvent.click(await screen.findByRole("button", { name: "Descargar" }));
    await userEvent.click(screen.getByRole("menuitem", { name: /Audio/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("no tiene audio");
  });
});

describe("carpeta de datos y versión", () => {
  it("Ajustes abre la carpeta de datos", async () => {
    const { api, controls } = createMockApi();
    render(
      <ApiProvider api={api}>
        <SettingsContainer />
      </ApiProvider>,
    );
    await userEvent.click(await screen.findByRole("button", { name: /Acerca de/ }));
    await userEvent.click(await screen.findByRole("button", { name: "Abrir carpeta de datos" }));
    await waitFor(() => expect(controls.state.folders).toEqual(["data"]));
  });

  it("la barra lateral enseña la versión que da la app", async () => {
    const { api } = createMockApi();
    render(
      <ApiProvider api={api}>
        <Sidebar view="meetings" onView={() => {}} onSearch={() => {}} />
      </ApiProvider>,
    );
    expect(await screen.findByText("v0.1.0-mock")).toBeInTheDocument();
  });
});
