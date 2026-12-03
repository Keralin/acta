import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createMockApi } from "../../api";
import { ApiProvider } from "../../app/ApiContext";
import { Sidebar } from "../../app/Sidebar";
import { UpdateHowTo, UpdateNotice } from "./UpdateNotice";
import { BREW_UPGRADE, isActaReleaseUrl } from "./releaseUrl";

const info = {
  version: "0.1.4",
  url: "https://github.com/edunavajas/acta/releases/tag/v0.1.4",
  notes: "arreglos",
};

describe("releaseUrl", () => {
  it("solo admite URLs de este repo", () => {
    expect(isActaReleaseUrl(info.url)).toBe(true);
    expect(isActaReleaseUrl("https://evil.example/x")).toBe(false);
    expect(isActaReleaseUrl("http://github.com/edunavajas/acta/x")).toBe(false);
  });
});

describe("UpdateNotice", () => {
  it("enseña la versión y cómo actualizar al abrirlo", async () => {
    const user = userEvent.setup();
    const onOpen = vi.fn();
    const onLater = vi.fn();
    const { rerender } = render(
      <UpdateNotice info={info} homebrew open={false} onToggle={() => {}} onOpenNotes={onOpen} onLater={onLater} />,
    );
    expect(screen.getByText("Hay una versión nueva: 0.1.4")).toBeInTheDocument();
    expect(screen.queryByText(/Homebrew/)).not.toBeInTheDocument();
    rerender(<UpdateNotice info={info} homebrew open onToggle={() => {}} onOpenNotes={onOpen} onLater={onLater} />);
    expect(screen.getByText(BREW_UPGRADE)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Ver novedades" }));
    expect(onOpen).toHaveBeenCalledWith(info.url);
    await user.click(screen.getByRole("button", { name: "Más tarde" }));
    expect(onLater).toHaveBeenCalled();
  });

  it("rechaza una URL ajena en Ver novedades", async () => {
    const user = userEvent.setup();
    const onOpen = vi.fn();
    render(
      <UpdateNotice
        info={{ ...info, url: "https://evil.example/pwn" }}
        homebrew={false}
        open
        onToggle={() => {}}
        onOpenNotes={onOpen}
        onLater={() => {}}
      />,
    );
    expect(screen.getByRole("button", { name: "Ver novedades" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Ver novedades" }));
    expect(onOpen).not.toHaveBeenCalled();
    expect(screen.getByText(/Descarga la última versión/)).toBeInTheDocument();
  });

  it("el aviso de la barra lateral guarda Más tarde en los ajustes", async () => {
    const user = userEvent.setup();
    const { api, controls } = createMockApi({
      update: { kind: "available", current: "0.1.0-mock", available: info, checkedAt: 1 },
    });
    render(
      <ApiProvider api={api}>
        <Sidebar view="meetings" onView={() => {}} onSearch={() => {}} />
      </ApiProvider>,
    );
    expect(await screen.findByText("Hay una versión nueva: 0.1.4")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Más tarde" }));
    await waitFor(() => expect(controls.state.settings.updates.dismissedVersion).toBe("0.1.4"));
    expect(screen.queryByText("Hay una versión nueva: 0.1.4")).not.toBeInTheDocument();
  });
});

describe("UpdateHowTo", () => {
  it.each([true, false])("avisa de que hay que volver a dar los permisos (Homebrew: %s)", (homebrew) => {
    render(<UpdateHowTo homebrew={homebrew} />);
    expect(screen.getByText(/dar los permisos otra vez/)).toBeInTheDocument();
    expect(screen.getByText(/quítala con «−» y vuelve a añadirla/)).toBeInTheDocument();
    expect(screen.getByText(/Tus reuniones no se tocan/)).toBeInTheDocument();
  });

  it("copia el comando de Homebrew", async () => {
    const user = userEvent.setup();
    render(<UpdateHowTo homebrew />);
    await user.click(screen.getByRole("button", { name: "Copiar comando" }));
    expect(await navigator.clipboard.readText()).toBe(BREW_UPGRADE);
  });
});
