import { useEffect, useRef, useState } from "react";
import {
  api,
  useTauriEvent,
  type InstallOutcome,
  type NetworkCategory,
  type OfferSummary,
  type ReceiveInfo,
  type TransferProgress,
  type TransferSummary,
  type VisualMatch,
} from "../lib/ipc";
import { formatBytes, plural, rootLabel } from "../lib/format";
import { Button, Card, MatchBadge, Notice, PublicNetworkWarning, Screen, TransferView } from "../components/ui";
import { SummaryView } from "../components/Summary";

type Step =
  | { name: "waiting" }
  | { name: "offer"; offer: OfferSummary }
  | { name: "moving" }
  | { name: "done"; summary: TransferSummary; offer: OfferSummary | null }
  | { name: "failed"; message: string };

export function NewPc({ onExit }: { onExit: () => void }) {
  const [step, setStep] = useState<Step>({ name: "waiting" });
  const [visual, setVisual] = useState<VisualMatch | null>(null);
  const [progress, setProgress] = useState<TransferProgress | null>(null);
  const lastOffer = useRef<OfferSummary | null>(null);
  const [round, setRound] = useState(0); // bump to wait for another move

  useTauriEvent("paired", setVisual);
  useTauriEvent("offer", (offer) => {
    lastOffer.current = offer;
    setStep({ name: "offer", offer });
  });
  useTauriEvent("transfer-progress", setProgress);
  useTauriEvent("transfer-finished", (summary) => setStep({ name: "done", summary, offer: lastOffer.current }));
  useTauriEvent("transfer-failed", (message) => setStep({ name: "failed", message }));

  const again = () => {
    setVisual(null);
    setProgress(null);
    lastOffer.current = null;
    setStep({ name: "waiting" });
    setRound((r) => r + 1);
  };

  switch (step.name) {
    case "waiting":
      return <Waiting key={round} visual={visual} onBack={onExit} />;
    case "offer":
      return (
        <Approve
          offer={step.offer}
          visual={visual}
          onAnswer={(accept) => {
            void api.respondToOffer(accept);
            // Declining ends the session; the backend then reports a stopped move.
            if (accept) setStep({ name: "moving" });
          }}
        />
      );
    case "moving":
      return (
        <Screen title="Receiving your stuff" subtitle="Keep both PCs on and nearby.">
          <TransferView progress={progress} waitingText="Starting…" />
        </Screen>
      );
    case "done":
      return (
        <Screen title={step.summary.cancelled ? "Move stopped" : "Welcome to your new PC"}>
          <SummaryView summary={step.summary} />
          {!step.summary.cancelled && step.offer && step.offer.apps.length > 0 && <InstallApps offer={step.offer} />}
          {!step.summary.cancelled && (
            <Notice>A report of what moved is saved in Documents\FreshMove\FreshMove report.txt.</Notice>
          )}
          <Notice>
            Don't forget: sign in to your browser to bring back saved passwords, and sign in to Steam/game launchers
            and OneDrive.
          </Notice>
          <div>
            <Button kind="secondary" onClick={again}>
              Receive more from the old PC
            </Button>
          </div>
        </Screen>
      );
    case "failed":
      return (
        <Screen title="The move stopped">
          <Notice tone="error">{step.message}</Notice>
          <div>
            <Button onClick={again}>Wait for the old PC again</Button>
          </div>
        </Screen>
      );
  }
}

function Waiting({ visual, onBack }: { visual: VisualMatch | null; onBack: () => void }) {
  const [info, setInfo] = useState<ReceiveInfo | null>(null);
  const [code, setCode] = useState<string | null>(null);
  const [category, setCategory] = useState<NetworkCategory | null>(null);
  const [error, setError] = useState<string | null>(null);
  const started = useRef(false); // StrictMode runs effects twice in dev

  useTauriEvent("pairing-code", setCode);
  useEffect(() => {
    if (started.current) return;
    started.current = true;
    api.networkCategory().then(setCategory, () => {});
    api.startReceiving().then(
      (i) => {
        setInfo(i);
        setCode(i.code);
      },
      (e) => setError(String(e)),
    );
  }, []);

  const back = () => {
    void api.stopReceiving();
    onBack();
  };

  return (
    <Screen title="Get ready to receive" subtitle='On your old PC, open FreshMove and click "This is my old PC".'>
      <PublicNetworkWarning category={category} />
      {error && <Notice tone="error">{error}</Notice>}
      {visual ? (
        <Card>
          <div className="text-sm text-slate-500">Connected. Check the old PC shows the same badge:</div>
          <div className="mt-2">
            <MatchBadge visual={visual} />
          </div>
          <p className="mt-3 text-sm text-slate-600 dark:text-slate-400">
            Waiting for the old PC to choose what to send…
          </p>
        </Card>
      ) : (
        <Card className="text-center">
          <div className="text-sm text-slate-500">Type this code on your old PC</div>
          <div className="my-3 font-mono text-5xl font-semibold tracking-[0.25em]" aria-live="polite">
            {code ? `${code.slice(0, 3)} ${code.slice(3)}` : "··· ···"}
          </div>
          {info?.ip && (
            <div className="text-sm text-slate-500">
              If the old PC can't find this one, type this address there: <span className="font-mono">{info.ip}</span>
            </div>
          )}
          <p className="mt-3 text-xs text-slate-500">
            The code never travels over the network. After 5 wrong tries a new code appears.
          </p>
        </Card>
      )}
      <Notice>
        If Windows asks whether to allow FreshMove on private networks, click <strong>Allow</strong>.
      </Notice>
      <div>
        <Button kind="secondary" onClick={back}>
          Back
        </Button>
      </div>
    </Screen>
  );
}

function Approve({
  offer,
  visual,
  onAnswer,
}: {
  offer: OfferSummary;
  visual: VisualMatch | null;
  onAnswer: (accept: boolean) => void;
}) {
  return (
    <Screen title="Accept this move?" subtitle="Nothing is copied until you accept.">
      {visual && (
        <Card>
          <div className="text-sm text-slate-500">From the PC showing</div>
          <div className="mt-1">
            <MatchBadge visual={visual} />
          </div>
        </Card>
      )}
      <Card>
        <div className="text-lg font-semibold">
          {formatBytes(offer.totalBytes)} · {plural(offer.fileCount, "file")}
          {offer.apps.length > 0 && ` · ${plural(offer.apps.length, "app")} to reinstall`}
          {offer.windows && " · Windows settings"}
        </div>
        <ul className="mt-2 flex flex-wrap gap-2">
          {offer.roots.map((r) => (
            <li key={r} className="rounded-full bg-slate-100 px-3 py-1 text-sm dark:bg-slate-800">
              {rootLabel(r)}
            </li>
          ))}
        </ul>
        <p className="mt-3 text-sm text-slate-600 dark:text-slate-400">
          Files go into your matching folders (Desktop, Documents…). Nothing here is overwritten: if a different
          file with the same name exists, both are kept.
        </p>
      </Card>
      {offer.spaceShortBy > 0 && (
        <Notice tone="warn">
          Not enough free space: this PC needs about {formatBytes(offer.spaceShortBy)} more. Free up space first, or
          ask the old PC to choose less. (Files already copied in an earlier try don't count, so a resumed move may
          still fit.)
        </Notice>
      )}
      <div className="flex gap-3">
        <Button kind="secondary" onClick={() => onAnswer(false)}>
          Decline
        </Button>
        <Button onClick={() => onAnswer(true)}>Accept and start</Button>
      </div>
    </Screen>
  );
}

function InstallApps({ offer }: { offer: OfferSummary }) {
  const [selected, setSelected] = useState<Set<string>>(new Set(offer.apps.map((a) => a.id)));
  const [status, setStatus] = useState<Record<string, InstallOutcome | "installing">>({});
  const [running, setRunning] = useState(false);
  const [finished, setFinished] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useTauriEvent("app-install", (e) => setStatus((s) => ({ ...s, [e.id]: e.outcome ?? "installing" })));
  useTauriEvent("apps-finished", () => {
    setRunning(false);
    setFinished(true);
  });

  const start = () => {
    setError(null);
    setRunning(true);
    api.installApps([...selected]).catch((e) => {
      setError(String(e));
      setRunning(false);
    });
  };

  return (
    <Card>
      <h2 className="font-semibold">Reinstall your apps</h2>
      <p className="mb-2 text-sm text-slate-600 dark:text-slate-400">
        Downloaded from the internet with Windows Package Manager. Some apps may ask for permission.
      </p>
      <ul className="flex max-h-72 flex-col gap-1 overflow-auto">
        {offer.apps.map((a) => {
          const s = status[a.id];
          return (
            <li key={a.id}>
              <label className="flex items-center gap-3 rounded-xl p-2">
                <input
                  type="checkbox"
                  disabled={running || finished}
                  checked={selected.has(a.id)}
                  onChange={(e) => {
                    const next = new Set(selected);
                    if (e.target.checked) next.add(a.id);
                    else next.delete(a.id);
                    setSelected(next);
                  }}
                />
                <span className="flex-1 font-medium">{a.id}</span>
                <span className="text-sm text-slate-500">{statusText(s)}</span>
              </label>
            </li>
          );
        })}
      </ul>
      {error && <Notice tone="error">{error}</Notice>}
      {!finished && (
        <div className="mt-3">
          <Button onClick={start} disabled={running || selected.size === 0}>
            {running ? "Installing… you can keep using the PC" : `Install ${plural(selected.size, "app")}`}
          </Button>
        </div>
      )}
    </Card>
  );
}

function statusText(s: InstallOutcome | "installing" | undefined): string {
  if (!s) return "";
  if (s === "installing") return "Installing…";
  switch (s.status) {
    case "installed":
      return "✓ Installed";
    case "alreadyInstalled":
      return "✓ Already installed";
    case "failed":
      return `Failed (${s.detail})`;
    case "rejected":
      return "Skipped (not a valid app id)";
  }
}
