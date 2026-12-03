import { Check, Copy } from "lucide-react";
import { useState } from "react";
import type { UpdateAvailable } from "../../api";
import { Button } from "../../shared/ui/ui";
import { BREW_UPGRADE, isActaReleaseUrl } from "./releaseUrl";

function CopyCmd({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <Button
      small
      aria-label="Copiar comando"
      onClick={() => {
        void navigator.clipboard?.writeText(text).then(() => {
          setCopied(true);
          window.setTimeout(() => setCopied(false), 1500);
        });
      }}
    >
      {copied ? <Check size={13} strokeWidth={2.6} aria-hidden /> : <Copy size={13} strokeWidth={2} aria-hidden />}
      {copied ? "Copiado" : "Copiar"}
    </Button>
  );
}

export function UpdateHowTo({ homebrew }: { homebrew: boolean }) {
  if (homebrew) {
    return (
      <div className="update-howto">
        <p className="muted">Como la instalaste con Homebrew:</p>
        <code className="path selectable update-cmd">{BREW_UPGRADE}</code>
        <CopyCmd text={BREW_UPGRADE} />
      </div>
    );
  }
  return (
    <div className="update-howto">
      <p className="muted">Descarga la última versión desde GitHub y sustituye acta.app en Aplicaciones.</p>
    </div>
  );
}

interface UpdateNoticeProps {
  info: UpdateAvailable;
  homebrew: boolean;
  open: boolean;
  onToggle(): void;
  onOpenNotes(url: string): void;
  onLater(): void;
}

/** Aviso discreto junto a la versión de la barra lateral. */
export function UpdateNotice({ info, homebrew, open, onToggle, onOpenNotes, onLater }: UpdateNoticeProps) {
  return (
    <div className={`update-notice${open ? " update-notice-open" : ""}`} role="status">
      <button type="button" className="update-notice-toggle" aria-expanded={open} onClick={onToggle}>
        Hay una versión nueva: {info.version}
      </button>
      {open ? <UpdateHowTo homebrew={homebrew} /> : null}
      <div className="update-notice-actions">
        <Button
          small
          capsule
          variant="primary"
          onClick={() => {
            if (isActaReleaseUrl(info.url)) onOpenNotes(info.url);
          }}
          disabled={!isActaReleaseUrl(info.url)}
        >
          Ver novedades
        </Button>
        <Button small capsule variant="ghost" onClick={onLater}>
          Más tarde
        </Button>
      </div>
    </div>
  );
}
