import { useEffect, useRef, useState, type ReactNode } from "react";
import type { NetworkCategory, TransferProgress, VisualMatch } from "../lib/ipc";
import { formatBytes, formatDuration } from "../lib/format";

export function Screen({ title, subtitle, children }: { title: string; subtitle?: string; children: ReactNode }) {
  return (
    <div className="w-full max-w-2xl">
      <h1 className="text-2xl font-semibold tracking-tight">{title}</h1>
      {subtitle && <p className="mt-1 text-sm text-slate-600 dark:text-slate-400">{subtitle}</p>}
      <div className="mt-6 flex flex-col gap-4">{children}</div>
    </div>
  );
}

export function Card({ children, className = "" }: { children: ReactNode; className?: string }) {
  return (
    <div className={`rounded-2xl border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900 ${className}`}>
      {children}
    </div>
  );
}

type ButtonProps = {
  children: ReactNode;
  onClick?: () => void;
  kind?: "primary" | "secondary" | "danger";
  disabled?: boolean;
  type?: "button" | "submit";
};

export function Button({ children, onClick, kind = "primary", disabled, type = "button" }: ButtonProps) {
  const styles = {
    primary: "bg-blue-600 text-white hover:bg-blue-700 disabled:bg-blue-300 dark:disabled:bg-blue-900",
    secondary:
      "border border-slate-300 bg-white text-slate-800 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100 dark:hover:bg-slate-800",
    danger: "border border-red-300 text-red-700 hover:bg-red-50 dark:border-red-900 dark:text-red-300 dark:hover:bg-red-950",
  }[kind];
  return (
    <button
      type={type}
      onClick={onClick}
      disabled={disabled}
      className={`rounded-xl px-4 py-2 text-sm font-medium transition focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 disabled:cursor-not-allowed ${styles}`}
    >
      {children}
    </button>
  );
}

export function Notice({ tone = "info", children }: { tone?: "info" | "warn" | "error" | "ok"; children: ReactNode }) {
  const styles = {
    info: "border-slate-200 bg-slate-50 text-slate-700 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-300",
    warn: "border-amber-300 bg-amber-50 text-amber-900 dark:border-amber-800 dark:bg-amber-950/40 dark:text-amber-200",
    error: "border-red-300 bg-red-50 text-red-900 dark:border-red-800 dark:bg-red-950/40 dark:text-red-200",
    ok: "border-emerald-300 bg-emerald-50 text-emerald-900 dark:border-emerald-800 dark:bg-emerald-950/40 dark:text-emerald-200",
  }[tone];
  return (
    <div role={tone === "error" ? "alert" : "status"} className={`rounded-xl border px-4 py-3 text-sm ${styles}`}>
      {children}
    </div>
  );
}

export function PublicNetworkWarning({ category }: { category: NetworkCategory | null }) {
  if (category !== "public") return null;
  return (
    <Notice tone="warn">
      <strong>You're on a public network.</strong> Windows marks this Wi-Fi as Public (like a café). For
      your safety, connect both PCs to your home Wi-Fi or plug in a network cable, or mark this network as
      Private in Windows Settings &gt; Network.
    </Notice>
  );
}

const BADGE_COLORS: Record<string, string> = {
  Blue: "bg-blue-500",
  Green: "bg-green-500",
  Orange: "bg-orange-500",
  Purple: "bg-purple-500",
  Red: "bg-red-500",
  Teal: "bg-teal-500",
  Yellow: "bg-yellow-400",
  Pink: "bg-pink-500",
};

export function MatchBadge({ visual }: { visual: VisualMatch }) {
  return (
    <div className="flex items-center gap-3">
      <span className={`h-10 w-10 rounded-full ${BADGE_COLORS[visual.color] ?? "bg-slate-400"}`} aria-hidden />
      <span className="text-xl font-semibold">
        {visual.color} {visual.animal}
      </span>
    </div>
  );
}

/** Calm progress: one bar, speed, ETA; file names only behind "Show details". */
export function TransferView({
  progress,
  waitingText,
  onCancel,
}: {
  progress: TransferProgress | null;
  waitingText: string;
  onCancel?: () => void;
}) {
  const speed = useSpeed(progress?.bytesDone ?? 0);
  const [details, setDetails] = useState(false);
  if (!progress) {
    return (
      <Card>
        <p className="text-sm text-slate-600 dark:text-slate-400">{waitingText}</p>
      </Card>
    );
  }
  const pct = progress.totalBytes > 0 ? Math.min(100, (progress.bytesDone / progress.totalBytes) * 100) : 0;
  const eta = speed > 0 ? (progress.totalBytes - progress.bytesDone) / speed : NaN;
  return (
    <Card>
      <div className="flex items-baseline justify-between">
        <span className="text-lg font-semibold">Moving your stuff… {pct.toFixed(0)}%</span>
        <span className="text-sm text-slate-500">{speed > 0 ? `${formatBytes(speed)}/s` : ""}</span>
      </div>
      <div
        className="mt-3 h-3 overflow-hidden rounded-full bg-slate-100 dark:bg-slate-800"
        role="progressbar"
        aria-valuenow={Math.round(pct)}
        aria-valuemin={0}
        aria-valuemax={100}
      >
        <div className="h-full rounded-full bg-blue-600 transition-[width] duration-300" style={{ width: `${pct}%` }} />
      </div>
      <div className="mt-2 flex justify-between text-sm text-slate-600 dark:text-slate-400">
        <span>
          {formatBytes(progress.bytesDone)} of {formatBytes(progress.totalBytes)} ·{" "}
          {progress.filesDone.toLocaleString()} of {progress.totalFiles.toLocaleString()} files
        </span>
        <span>{eta ? `About ${formatDuration(eta)} left` : ""}</span>
      </div>
      <div className="mt-4 flex items-center justify-between">
        <button type="button" className="text-sm text-blue-600 hover:underline" onClick={() => setDetails(!details)}>
          {details ? "Hide details" : "Show details"}
        </button>
        {onCancel && (
          <Button kind="danger" onClick={onCancel}>
            Stop (you can continue later)
          </Button>
        )}
      </div>
      {details && progress.currentFile && (
        <p className="mt-2 truncate font-mono text-xs text-slate-500" title={progress.currentFile}>
          {progress.currentFile}
        </p>
      )}
    </Card>
  );
}

/** Smoothed bytes/second from successive progress values. */
function useSpeed(bytes: number): number {
  const last = useRef<{ bytes: number; t: number } | null>(null);
  const [speed, setSpeed] = useState(0);
  useEffect(() => {
    const now = performance.now();
    const prev = last.current;
    last.current = { bytes, t: now };
    if (!prev || now - prev.t < 50 || bytes < prev.bytes) return;
    const instant = ((bytes - prev.bytes) * 1000) / (now - prev.t);
    setSpeed((s) => (s === 0 ? instant : s * 0.85 + instant * 0.15));
  }, [bytes]);
  return speed;
}
