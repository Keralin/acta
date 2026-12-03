import { useState } from "react";
import type { AppInfo, Settings, UpdateStatus } from "../../api";
import { ActaMark } from "../../shared/brand/ActaMark";
import { Button, Disclosure, Spinner } from "../../shared/ui/ui";
import { Field, Group, Row, Section, ToggleRow } from "./fields";

function checkLabel(status: UpdateStatus | null, busy: boolean): string {
  if (busy) return "Buscando…";
  if (!status) return "";
  if (status.kind === "upToDate") return "Estás al día.";
  if (status.kind === "available" && status.available) return `Hay una versión nueva: ${status.available.version}.`;
  if (status.kind === "error") return "No se ha podido comprobar.";
  if (status.kind === "disabled") return "Los avisos están apagados.";
  return "";
}

export function AboutSection({
  info,
  updates,
  onUpdates,
  onOpenDataFolder,
  onCheckUpdate,
}: {
  info: AppInfo | null;
  updates: Settings["updates"];
  onUpdates(u: Settings["updates"]): void;
  onOpenDataFolder?: () => void;
  onCheckUpdate(): Promise<UpdateStatus>;
}) {
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<UpdateStatus | null>(null);

  const check = () => {
    setBusy(true);
    void onCheckUpdate().then(
      (s) => {
        setResult(s);
        setBusy(false);
      },
      () => {
        setResult({ kind: "error", current: info?.version ?? "", available: null, checkedAt: null });
        setBusy(false);
      },
    );
  };

  return (
    <Section title="Acerca de">
      <div className="about-hero card">
        <ActaMark size={64} />
        <div>
          <p className="about-name">acta</p>
          <p className="muted">Tus reuniones, transcritas y resumidas en tu Mac.</p>
        </div>
      </div>
      <Group>
        <Row label="Versión">
          <span className="muted num selectable">{info?.version ?? "No disponible"}</span>
        </Row>
        <ToggleRow
          label="Avisarme cuando haya una versión nueva"
          hint="Una vez al día pregunta a GitHub qué versión es la última. No envía nada de tus reuniones; GitHub ve tu IP y la versión de acta."
          checked={updates.check}
          onChange={(check) => onUpdates({ ...updates, check })}
        />
        <Row label="Comprobar ahora" hint="Pregunta a GitHub sin esperar al aviso automático.">
          <div className="about-update-row">
            <Button small onClick={check} disabled={busy}>
              {busy ? <Spinner /> : null}
              Buscar ahora
            </Button>
            {checkLabel(result, busy) ? (
              <span className="muted" role="status">
                {checkLabel(result, busy)}
              </span>
            ) : null}
          </div>
        </Row>
        <Row label="Carpeta de reuniones" hint="Audio, transcripciones y capturas de todas las reuniones.">
          <Button small onClick={onOpenDataFolder} disabled={!onOpenDataFolder}>
            Abrir carpeta de datos
          </Button>
        </Row>
        <Row label="macOS">
          <span className="muted num selectable">{info?.macosVersion ?? "Desconocido"}</span>
        </Row>
        <Row label="Componente de captura" hint="El ayudante nativo que graba el audio y detecta las reuniones.">
          <span className="muted num selectable">{info?.sidecarVersion ?? "No disponible"}</span>
        </Row>
      </Group>
      <Disclosure label="Avanzado">
        <div className="card advanced">
          <Field label="Carpeta de datos" hint="Aquí están el audio, las capturas, los modelos y la base de datos.">
            <code className="path selectable">{info?.dataDir ?? "No disponible"}</code>
          </Field>
        </div>
      </Disclosure>
    </Section>
  );
}
