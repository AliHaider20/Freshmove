import type { TransferSummary } from "../lib/ipc";
import { formatBytes, formatDuration, plural, reasonText } from "../lib/format";
import { Card, Notice } from "./ui";

export function SummaryView({ summary }: { summary: TransferSummary }) {
  const problems = summary.skipped.filter((s) => s.reason !== "identicalAlreadyPresent");
  return (
    <>
      {summary.cancelled ? (
        <Notice tone="warn">The move was stopped. Start it again any time; finished files won't be sent twice.</Notice>
      ) : problems.length === 0 ? (
        <Notice tone="ok">
          <strong>Everything arrived safely.</strong> Every file was checked with a digital fingerprint.
        </Notice>
      ) : (
        <Notice tone="warn">
          Moved everything except {plural(problems.length, "item")}. They're listed below. Your old PC still has them.
        </Notice>
      )}
      <Card>
        <dl className="grid grid-cols-2 gap-y-2 text-sm sm:grid-cols-4">
          <Stat label="Files moved" value={summary.filesMoved.toLocaleString()} />
          <Stat label="Data moved" value={formatBytes(summary.bytesMoved + summary.bytesResumed)} />
          <Stat label="Already there" value={summary.filesSkippedIdentical.toLocaleString()} />
          <Stat label="Took" value={formatDuration(summary.elapsedMs / 1000) || "-"} />
        </dl>
      </Card>
      {problems.length > 0 && (
        <Card>
          <h2 className="mb-2 font-semibold">Not moved</h2>
          <ul className="max-h-56 divide-y divide-slate-100 overflow-auto text-sm dark:divide-slate-800">
            {problems.slice(0, 500).map((s) => (
              <li key={s.relPath} className="py-2">
                <div className="truncate font-mono text-xs" title={s.relPath}>
                  {s.relPath}
                </div>
                <div className="text-slate-600 dark:text-slate-400">{reasonText(s.reason)}</div>
              </li>
            ))}
          </ul>
          {problems.length > 500 && <p className="mt-2 text-xs text-slate-500">…and {problems.length - 500} more.</p>}
        </Card>
      )}
    </>
  );
}

function Stat({ label, value }: { label: string; value: string }) {
  return (
    <div>
      <dt className="text-slate-500">{label}</dt>
      <dd className="text-lg font-semibold">{value}</dd>
    </div>
  );
}
