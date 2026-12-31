import type { SkipReason } from "./ipc";

export function formatBytes(n: number): string {
  if (n < 1000) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n;
  let i = -1;
  do {
    v /= 1000;
    i++;
  } while (v >= 1000 && i < units.length - 1);
  return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

export function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "";
  if (seconds < 60) return "less than a minute";
  const m = Math.round(seconds / 60);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  return `${h} h ${m % 60} min`;
}

export function plural(n: number, word: string): string {
  return `${n.toLocaleString()} ${word}${n === 1 ? "" : "s"}`;
}

export function reasonText(r: SkipReason): string {
  if (typeof r === "string") {
    return {
      identicalAlreadyPresent: "Already on the new PC",
      alreadyExists: "A file with this name already exists",
      locked: "In use by another app. Close it and run the move again",
      symlinkOrJunction: "A shortcut link, not a real file",
      integrityMismatch: "Arrived damaged and was thrown away. Run the move again",
    }[r];
  }
  if ("unsafePath" in r) return `Not allowed on this PC (${r.unsafePath})`;
  return `Couldn't read or write it (${r.ioError})`;
}

/** "folder:desktop" -> "Desktop", "settings:chrome-bookmarks:0" -> "Chrome bookmarks". */
export function rootLabel(id: string): string {
  const [kind, name = ""] = id.split(":");
  if (kind === "custom") return name;
  const words = name.replace(/-/g, " ");
  const text = kind === "folder" ? words : words.replace(/\bsettings\b/, "").trim();
  return text.charAt(0).toUpperCase() + text.slice(1);
}
