import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockApi } from "../../api";
import { ApiProvider } from "../../app/ApiContext";
import { LiveNote } from "./LiveNote";

function mount(note: string | null = null, tweak: (m: ReturnType<typeof createMockApi>) => void = () => {}) {
  const mock = createMockApi();
  const d = mock.controls.state.meetings[0]!;
  d.meeting = { ...d.meeting, userNote: note };
  tweak(mock);
  const view = render(
    <ApiProvider api={mock.api}>
      <LiveNote meetingId={d.meeting.id} />
    </ApiProvider>,
  );
  return { ...mock, ...view, id: d.meeting.id, saved: () => mock.controls.state.meetings[0]!.meeting.userNote };
}

describe("nota durante la reunión", () => {
  it("enseña la que ya había y no guarda si no cambia", async () => {
    const { api } = mount("Pedir descuento");
    const set = vi.spyOn(api, "meetingSetNote");
    const box = await screen.findByLabelText("Nota para mí");
    expect(box).toHaveValue("Pedir descuento");
    await userEvent.click(box);
    await userEvent.tab();
    expect(set).not.toHaveBeenCalled();
  });

  it("se guarda sola al dejar de escribir, sin salir del campo", async () => {
    const { api, saved } = mount();
    const set = vi.spyOn(api, "meetingSetNote");
    const box = await screen.findByLabelText("Nota para mí");
    await userEvent.type(box, "Llamar a Ana");
    await waitFor(() => expect(saved()).toBe("Llamar a Ana"), { timeout: 5_000 });
    expect(set).toHaveBeenCalledOnce();
    expect(box).toHaveFocus();
  });

  it("parar la grabación no pierde lo último escrito", async () => {
    const { saved, unmount } = mount();
    await userEvent.type(await screen.findByLabelText("Nota para mí"), "Último");
    unmount();
    await waitFor(() => expect(saved()).toBe("Último"));
  });

  it("si no se puede leer la nota no se enseña, para no pisarla", async () => {
    const { api } = mount("Importante", (m) => {
      m.api.meetingGet = () => Promise.reject(new Error("no"));
    });
    const set = vi.spyOn(api, "meetingSetNote");
    await Promise.resolve();
    expect(screen.queryByLabelText("Nota para mí")).not.toBeInTheDocument();
    expect(set).not.toHaveBeenCalled();
  });

  it("si falla al guardar lo dice y lo vuelve a intentar al salir del campo", async () => {
    const { api, saved } = mount();
    vi.spyOn(api, "meetingSetNote").mockRejectedValueOnce({ message: "disco lleno" });
    const box = await screen.findByLabelText("Nota para mí");
    await userEvent.type(box, "Hola");
    expect(await screen.findByRole("alert", {}, { timeout: 5_000 })).toHaveTextContent("disco lleno");
    await userEvent.tab();
    await waitFor(() => expect(saved()).toBe("Hola"));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  });
});
