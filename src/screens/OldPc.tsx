import { useEffect, useMemo, useState } from "react";
import {
  api,
  useTauriEvent,
  type NetworkCategory,
  type Peer,
  type ScanReport,
  type TransferProgress,
  type TransferSummary,
  type VisualMatch,
} from "../lib/ipc";
import { formatBytes, formatDuration, plural } from "../lib/format";
import { Button, Card, MatchBadge, Notice, PublicNetworkWarning, Screen, TransferView } from "../components/ui";
import { SummaryView } from "../components/Summary";

type Step =
  | { name: "connect" }
  | { name: "choose"; visual: VisualMatch }
  | { name: "moving" }
  | { name: "done"; summary: TransferSummary }
  | { name: "failed"; message: string };

export function OldPc({ onExit }: { onExit: () => void }) {
  const [step, setStep] = useState<Step>({ name: "connect" });
  const [progress, setProgress] = useState<TransferProgress | null>(null);

  useTauriEvent("transfer-progress", setProgress);
  useTauriEvent("transfer-finished", (summary) => setStep({ name: "done", summary }));
  useTauriEvent("transfer-failed", (message) => setStep({ name: "failed", message }));

  switch (step.name) {
    case "connect":
      return <Connect onPaired={(visual) => setStep({ name: "choose", visual })} onBack={onExit} />;
    case "choose":
      return (
        <Choose
          visual={step.visual}
          onStart={() => {
            setProgress(null);
            setStep({ name: "moving" });
          }}
        />
      );
    case "moving":
      return (
        <Screen title="Moving to your new PC" subtitle="Keep both PCs on and nearby. You can use this PC meanwhile.">
          <TransferView
            progress={progress}
            waitingText="Waiting for the new PC to accept the move…"
            onCancel={() => void api.cancelTransfer()}
          />
        </Screen>
      );
    case "done":
      return (
        <Screen title={step.summary.cancelled ? "Move stopped" : "Your stuff is on the new PC"}>
          <SummaryView summary={step.summary} />
          <Notice>Nothing on this PC was changed or deleted.</Notice>
          <div>
            <Button onClick={() => setStep({ name: "connect" })}>Move more (or retry)</Button>
          </div>
        </Screen>
      );
    case "failed":
      return (
        <Screen title="The move stopped">
          <Notice tone="error">{step.message}</Notice>
          <div>
            <Button onClick={() => setStep({ name: "connect" })}>Connect again</Button>
          </div>
        </Screen>
      );
  }
}

function Connect({ onPaired, onBack }: { onPaired: (v: VisualMatch) => void; onBack: () => void }) {
  const [category, setCategory] = useState<NetworkCategory | null>(null);
  const [peers, setPeers] = useState<Peer[] | null>(null);
  const [address, setAddress] = useState("");
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showManual, setShowManual] = useState(false);

  const search = () => {
    setPeers(null);
    api.findPeers().then(setPeers, () => setPeers([]));
  };
  useEffect(() => {
    api.networkCategory().then(setCategory, () => {});
    search();
  }, []);

  const connect = async () => {
    setBusy(true);
    setError(null);
    try {
      onPaired(await api.pairWith(address, code));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const codeOk = /^\d{6}$/.test(code);
  return (
    <Screen title="Connect to your new PC" subtitle='On the new PC, open FreshMove and click "This is my new PC".'>
      <PublicNetworkWarning category={category} />
      <Card>
        <div className="mb-3 flex items-center justify-between">
          <h2 className="font-semibold">1. Pick your new PC</h2>
          <button type="button" className="text-sm text-blue-600 hover:underline" onClick={search}>
            Search again
          </button>
        </div>
        {peers === null ? (
          <p className="text-sm text-slate-500">Looking for PCs on this network…</p>
        ) : peers.length === 0 ? (
          <p className="text-sm text-slate-600 dark:text-slate-400">
            No PC found yet. Make sure the new PC shows its code, then search again, or type its address below.
          </p>
        ) : (
          <ul className="flex flex-col gap-2">
            {peers.map((p) => (
              <li key={p.addr}>
                <label className="flex cursor-pointer items-center gap-3 rounded-xl border border-slate-200 p-3 has-[:checked]:border-blue-600 has-[:checked]:bg-blue-50 dark:border-slate-800 dark:has-[:checked]:bg-blue-950/40">
                  <input
                    type="radio"
                    name="peer"
                    checked={address === p.addr}
                    onChange={() => setAddress(p.addr)}
                  />
                  <span className="font-medium">{p.name}</span>
                </label>
              </li>
            ))}
          </ul>
        )}
        <button
          type="button"
          className="mt-3 text-sm text-slate-500 hover:underline"
          onClick={() => setShowManual(!showManual)}
        >
          {showManual ? "Hide" : "Can't see it? Type its address"}
        </button>
        {showManual && (
          <div className="mt-2">
            <input
              className="w-full rounded-xl border border-slate-300 bg-transparent px-3 py-2 dark:border-slate-700"
              placeholder="e.g. 192.168.1.20 (shown on the new PC)"
              value={address}
              onChange={(e) => setAddress(e.target.value)}
              aria-label="New PC address"
            />
            <p className="mt-2 text-xs text-slate-500">
              Still nothing? Your Wi-Fi may block PCs from talking to each other ("AP isolation"). Connect both PCs
              with a network cable or a phone hotspot.
            </p>
          </div>
        )}
      </Card>
      <Card>
        <h2 className="mb-3 font-semibold">2. Type the 6-digit code shown on the new PC</h2>
        <input
          className="w-48 rounded-xl border border-slate-300 bg-transparent px-3 py-2 text-center font-mono text-2xl tracking-[0.3em] dark:border-slate-700"
          inputMode="numeric"
          maxLength={6}
          value={code}
          onChange={(e) => setCode(e.target.value.replace(/\D/g, ""))}
          aria-label="Pairing code"
        />
      </Card>
      {error && <Notice tone="error">{error}</Notice>}
      <div className="flex gap-3">
        <Button kind="secondary" onClick={onBack}>
          Back
        </Button>
        <Button onClick={connect} disabled={!address || !codeOk || busy}>
          {busy ? "Connecting…" : "Connect securely"}
        </Button>
      </div>
    </Screen>
  );
}

function Choose({ visual, onStart }: { visual: VisualMatch; onStart: () => void }) {
  const [report, setReport] = useState<ScanReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [roots, setRoots] = useState<Set<string>>(new Set());
  const [apps, setApps] = useState<Set<string>>(new Set());
  const [tab, setTab] = useState<"folders" | "settings" | "apps">("folders");
  const [windowsPrefs, setWindowsPrefs] = useState(true);
  const [starting, setStarting] = useState(false);

  useEffect(() => {
    api.scanPc().then((r) => {
      setReport(r);
      setRoots(
        new Set([
          ...r.folders.map((f) => f.rootId),
          ...r.settings.filter((s) => s.defaultSelected).flatMap((s) => s.rootIds),
        ]),
      );
      setApps(new Set(r.apps.automatic.map((a) => a.id)));
    }, (e) => setError(String(e)));
  }, []);

  const totals = useMemo(() => {
    const t = { bytes: 0, files: 0, clutterBytes: 0, clutterFiles: 0, cloudFiles: 0 };
    if (!report) return t;
    const items = [
      ...report.folders.filter((f) => roots.has(f.rootId)),
      ...report.settings.filter((s) => s.rootIds.some((id) => roots.has(id))),
    ];
    for (const { size } of items) {
      t.bytes += size.totalBytes;
      t.files += size.fileCount;
      t.clutterBytes += size.clutterBytesSkipped;
      t.clutterFiles += size.clutterFilesSkipped;
      t.cloudFiles += size.cloudOnlyFilesSkipped;
    }
    return t;
  }, [report, roots]);

  const toggle = (set: Set<string>, ids: string[], on: boolean) => {
    const next = new Set(set);
    ids.forEach((id) => (on ? next.add(id) : next.delete(id)));
    return next;
  };

  const [picking, setPicking] = useState(false);
  const addFolder = async () => {
    setPicking(true);
    setError(null);
    try {
      const f = await api.pickFolder();
      if (f) {
        setReport((r) => r && (r.folders.some((x) => x.rootId === f.rootId) ? r : { ...r, folders: [...r.folders, f] }));
        setRoots((s) => toggle(s, [f.rootId], true));
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setPicking(false);
    }
  };

  const start = async () => {
    if (!report) return;
    setStarting(true);
    setError(null);
    try {
      await api.startSending(
        [...roots],
        report.apps.automatic.filter((a) => apps.has(a.id)),
        windowsPrefs,
      );
      onStart();
    } catch (e) {
      setError(String(e));
      setStarting(false);
    }
  };

  return (
    <Screen title="Choose what to move" subtitle="Everything is pre-selected. Untick anything you don't need.">
      <Card className="flex items-center justify-between">
        <div>
          <div className="text-sm text-slate-500">Connected. Check the new PC shows the same badge:</div>
          <div className="mt-1">
            <MatchBadge visual={visual} />
          </div>
        </div>
      </Card>

      {!report && !error && (
        <Card>
          <p className="text-sm text-slate-600 dark:text-slate-400">
            Looking around this PC… big folders can take a minute. Nothing is changed.
          </p>
        </Card>
      )}
      {error && <Notice tone="error">{error}</Notice>}

      {report && (
        <>
          <Card>
            <div className="text-lg font-semibold">
              Moving {formatBytes(totals.bytes)} · {plural(totals.files, "file")} · {plural(apps.size, "app")} to
              reinstall
            </div>
            <div className="mt-1 text-sm text-slate-600 dark:text-slate-400">
              About {formatDuration(totals.bytes / 40e6)} on Wi-Fi, {formatDuration(totals.bytes / 110e6)} with a
              network cable.
            </div>
            {totals.clutterFiles > 0 && (
              <div className="mt-3 inline-block rounded-full bg-emerald-100 px-3 py-1 text-sm text-emerald-800 dark:bg-emerald-950 dark:text-emerald-200">
                Skipping clutter saves {formatBytes(totals.clutterBytes)} and {plural(totals.clutterFiles, "file")}
              </div>
            )}
            {totals.bytes > 15e9 && (
              <p className="mt-3 text-sm text-slate-600 dark:text-slate-400">
                Tip: plugging both PCs into your router with a network cable makes this much faster.
              </p>
            )}
          </Card>

          <div role="tablist" className="flex gap-2">
            {(["folders", "settings", "apps"] as const).map((t) => (
              <button
                key={t}
                role="tab"
                aria-selected={tab === t}
                type="button"
                onClick={() => setTab(t)}
                className={`rounded-xl px-4 py-2 text-sm font-medium capitalize ${
                  tab === t ? "bg-blue-600 text-white" : "bg-slate-100 dark:bg-slate-800"
                }`}
              >
                {t}
              </button>
            ))}
          </div>

          {tab === "folders" && (
            <Card>
              <ul className="flex flex-col gap-1">
                {report.folders.map((f) => (
                  <CheckRow
                    key={f.rootId}
                    checked={roots.has(f.rootId)}
                    onChange={(on) => setRoots(toggle(roots, [f.rootId], on))}
                    label={f.label}
                    detail={`${formatBytes(f.size.totalBytes)} · ${plural(f.size.fileCount, "file")}`}
                    note={
                      f.size.cloudOnlyFilesSkipped > 0
                        ? `${plural(f.size.cloudOnlyFilesSkipped, "file")} only in OneDrive online. They'll appear when you sign in to OneDrive on the new PC.`
                        : undefined
                    }
                  />
                ))}
              </ul>
              <div className="mt-3 flex items-center gap-3">
                <Button kind="secondary" onClick={addFolder} disabled={picking}>
                  {picking ? "Measuring folder…" : "Add another folder…"}
                </Button>
                <span className="text-sm text-slate-500">Lands in Documents\FreshMove on the new PC.</span>
              </div>
            </Card>
          )}

          {tab === "settings" && (
            <Card>
              <ul className="flex flex-col gap-1">
                <CheckRow
                  checked={windowsPrefs}
                  onChange={setWindowsPrefs}
                  label="Light/dark mode and mouse speed"
                  note="Applied on the new PC when the move finishes."
                />
                {report.settings.map((s) => (
                  <CheckRow
                    key={s.id}
                    checked={s.rootIds.every((id) => roots.has(id))}
                    onChange={(on) => setRoots(toggle(roots, s.rootIds, on))}
                    label={s.label}
                    detail={formatBytes(s.size.totalBytes)}
                    note={s.note ?? undefined}
                    warn={s.sensitive}
                  />
                ))}
              </ul>
            </Card>
          )}

          {tab === "apps" && (
            <AppsTab report={report} selected={apps} onChange={(id, on) => setApps(toggle(apps, [id], on))} />
          )}

          <ul className="list-disc pl-5 text-sm text-slate-600 dark:text-slate-400">
            {report.notes.map((n) => (
              <li key={n}>{n}</li>
            ))}
          </ul>

          <div>
            <Button onClick={start} disabled={starting || (roots.size === 0 && apps.size === 0)}>
              {starting ? "Starting…" : "Start moving"}
            </Button>
          </div>
        </>
      )}
    </Screen>
  );
}

function AppsTab({
  report,
  selected,
  onChange,
}: {
  report: ScanReport;
  selected: Set<string>;
  onChange: (id: string, on: boolean) => void;
}) {
  const [copied, setCopied] = useState(false);
  const manualText = report.apps.manual.map((a) => a.name).join("\n");
  return (
    <>
      <Card>
        <h2 className="mb-2 font-semibold">Reinstall automatically on the new PC</h2>
        {!report.apps.wingetAvailable ? (
          <p className="text-sm text-slate-500">
            Windows Package Manager (winget) isn't available on this PC, so apps can't be reinstalled automatically.
          </p>
        ) : (
          <ul className="flex max-h-72 flex-col gap-1 overflow-auto">
            {report.apps.automatic.map((a) => (
              <CheckRow
                key={a.id}
                checked={selected.has(a.id)}
                onChange={(on) => onChange(a.id, on)}
                label={a.id}
                detail={a.source === "msstore" ? "Microsoft Store" : (a.version ?? "")}
              />
            ))}
          </ul>
        )}
      </Card>
      {report.apps.manual.length > 0 && (
        <Card>
          <div className="mb-2 flex items-center justify-between">
            <h2 className="font-semibold">Download these yourself</h2>
            <Button
              kind="secondary"
              onClick={() =>
                navigator.clipboard.writeText(manualText).then(() => {
                  setCopied(true);
                  setTimeout(() => setCopied(false), 1500);
                })
              }
            >
              {copied ? "Copied" : "Copy list"}
            </Button>
          </div>
          <ul className="max-h-56 overflow-auto text-sm">
            {report.apps.manual.map((a) => (
              <li key={a.name} className="py-1">
                {a.name}
                {a.publisher && <span className="text-slate-500"> · {a.publisher}</span>}
              </li>
            ))}
          </ul>
        </Card>
      )}
    </>
  );
}

function CheckRow(props: {
  checked: boolean;
  onChange: (on: boolean) => void;
  label: string;
  detail?: string;
  note?: string;
  warn?: boolean;
}) {
  return (
    <li>
      <label className="flex cursor-pointer items-start gap-3 rounded-xl p-2 hover:bg-slate-50 dark:hover:bg-slate-800/60">
        <input
          type="checkbox"
          className="mt-1"
          checked={props.checked}
          onChange={(e) => props.onChange(e.target.checked)}
        />
        <span className="flex-1">
          <span className="flex justify-between gap-3">
            <span className="font-medium">{props.label}</span>
            <span className="text-sm text-slate-500">{props.detail}</span>
          </span>
          {props.note && (
            <span className={`block text-sm ${props.warn ? "text-amber-700 dark:text-amber-300" : "text-slate-500"}`}>
              {props.note}
            </span>
          )}
        </span>
      </label>
    </li>
  );
}
