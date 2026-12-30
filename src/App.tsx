import { useEffect, useState } from "react";
import { api, type SystemInfo } from "./lib/ipc";
import { OldPc } from "./screens/OldPc";
import { NewPc } from "./screens/NewPc";

type Role = "old" | "new" | null;

export default function App() {
  const [info, setInfo] = useState<SystemInfo | null>(null);
  const [offline, setOffline] = useState(false);
  const [role, setRole] = useState<Role>(null);

  useEffect(() => {
    api.systemInfo().then(setInfo, () => setOffline(true));
  }, []);

  return (
    <main className="flex min-h-full flex-col items-center px-6 py-10">
      {role === "old" ? (
        <OldPc onExit={() => setRole(null)} />
      ) : role === "new" ? (
        <NewPc onExit={() => setRole(null)} />
      ) : (
        <Welcome info={info} offline={offline} onPick={setRole} />
      )}
    </main>
  );
}

function Welcome({ info, offline, onPick }: { info: SystemInfo | null; offline: boolean; onPick: (r: Role) => void }) {
  return (
    <div className="my-auto w-full max-w-2xl">
      <header className="mb-8 text-center">
        <div className="mx-auto mb-4 flex h-12 w-12 items-center justify-center rounded-2xl bg-blue-600 text-lg font-bold text-white shadow-sm">
          FM
        </div>
        <h1 className="text-3xl font-semibold tracking-tight">FreshMove</h1>
        <p className="mt-2 text-sm text-slate-600 dark:text-slate-400">
          Move your files, apps, and settings straight to a new Windows PC. No cloud, no account, fully encrypted.
        </p>
      </header>

      <section className="grid gap-4 sm:grid-cols-2">
        <RoleButton
          title="This is my old PC"
          text="Choose the folders, apps, and settings you want to send over."
          onClick={() => onPick("old")}
        />
        <RoleButton
          title="This is my new PC"
          text="Get a 6-digit code so your old PC can connect securely."
          onClick={() => onPick("new")}
        />
      </section>

      <footer className="mt-8 flex flex-col items-center gap-2 text-center text-xs text-slate-500 dark:text-slate-400">
        {info ? (
          <div className="inline-flex items-center gap-2 rounded-full border border-slate-200 bg-white px-3 py-1 dark:border-slate-800 dark:bg-slate-900">
            <span className="h-2 w-2 rounded-full bg-emerald-500" />
            <span>
              This PC: <strong>{info.friendlyName}</strong> · FreshMove v{info.appVersion}
            </span>
          </div>
        ) : offline ? (
          <div className="text-amber-600 dark:text-amber-400">
            Running in browser preview mode (desktop engine unavailable).
          </div>
        ) : (
          <span>Starting FreshMove…</span>
        )}
        <p>Tip: keep both PCs on the same home Wi-Fi, or plug both into your router with a network cable.</p>
      </footer>
    </div>
  );
}

function RoleButton({ title, text, onClick }: { title: string; text: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="rounded-2xl border border-slate-200 bg-white p-6 text-left transition hover:border-blue-500 hover:shadow-sm focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 dark:border-slate-800 dark:bg-slate-900 dark:hover:border-blue-500"
    >
      <div className="text-base font-semibold">{title}</div>
      <p className="mt-1 text-sm text-slate-600 dark:text-slate-400">{text}</p>
    </button>
  );
}
