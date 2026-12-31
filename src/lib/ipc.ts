// Typed wrappers for the Rust commands and events (see src-tauri/src/ipc).
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useEffect, useRef } from "react";

export interface SystemInfo {
  friendlyName: string;
  hostname: string;
  osVersion: string;
  appVersion: string;
}

export interface SizeSummary {
  fileCount: number;
  totalBytes: number;
  clutterFilesSkipped: number;
  clutterBytesSkipped: number;
  cloudOnlyFilesSkipped: number;
  cloudOnlyBytesSkipped: number;
}

export interface FolderScan {
  rootId: string;
  /** Scanner id; absent for folders picked by hand (`custom:<name>` root ids). */
  id?: string;
  label: string;
  path: string;
  inOnedrive: boolean;
  size: SizeSummary;
}

export interface SettingsItem {
  id: string;
  label: string;
  category: "browser" | "developer" | "games";
  paths: string[];
  rootIds: string[];
  defaultSelected: boolean;
  sensitive: boolean;
  note: string | null;
  size: SizeSummary;
}

export interface WingetPackage {
  id: string;
  version: string | null;
  source: string;
}

export interface InstalledApp {
  name: string;
  version: string | null;
  publisher: string | null;
}

export interface ScanReport {
  folders: FolderScan[];
  settings: SettingsItem[];
  apps: { wingetAvailable: boolean; automatic: WingetPackage[]; manual: InstalledApp[] };
  notes: string[];
}

export type NetworkCategory = "private" | "public" | "unknown";
export interface Peer {
  name: string;
  addr: string;
}
export interface VisualMatch {
  color: string;
  animal: string;
}
export interface ReceiveInfo {
  code: string;
  port: number;
  ip: string | null;
}

export interface WindowsPrefs {
  appsLight: boolean | null;
  systemLight: boolean | null;
  mouseSpeed: number | null;
}

export interface OfferSummary {
  roots: string[];
  fileCount: number;
  totalBytes: number;
  clutterFilesSkipped: number;
  clutterBytesSkipped: number;
  apps: WingetPackage[];
  windows: WindowsPrefs | null;
  /** Bytes missing on this PC's drives; 0 means enough room. */
  spaceShortBy: number;
}

export interface TransferProgress {
  phase: string;
  filesDone: number;
  totalFiles: number;
  bytesDone: number;
  totalBytes: number;
  currentFile: string | null;
}

// Rust enum `SkipReason`: unit variants are strings, the others `{ variant: detail }`.
export type SkipReason =
  | "identicalAlreadyPresent"
  | "alreadyExists"
  | "locked"
  | "symlinkOrJunction"
  | "integrityMismatch"
  | { unsafePath: string }
  | { ioError: string };

export interface TransferSummary {
  filesMoved: number;
  bytesMoved: number;
  bytesResumed: number;
  filesSkippedIdentical: number;
  filesSkippedOther: number;
  filesFailed: number;
  cancelled: boolean;
  skipped: { relPath: string; reason: SkipReason }[];
  elapsedMs: number;
}

export type InstallOutcome =
  | { status: "installed" }
  | { status: "alreadyInstalled" }
  | { status: "failed"; detail: string }
  | { status: "rejected"; detail: string };

export interface AppInstallEvent {
  id: string;
  /** null = installing now */
  outcome: InstallOutcome | null;
}

export interface EventMap {
  "pairing-code": string;
  paired: VisualMatch;
  offer: OfferSummary;
  "transfer-progress": TransferProgress;
  "transfer-finished": TransferSummary;
  "transfer-failed": string;
  "app-install": AppInstallEvent;
  "apps-finished": null;
}

export const api = {
  systemInfo: () => invoke<SystemInfo>("get_system_info"),
  networkCategory: () => invoke<NetworkCategory>("network_category"),
  scanPc: () => invoke<ScanReport>("scan_pc", { excludeClutter: true }),
  // new PC
  startReceiving: () => invoke<ReceiveInfo>("start_receiving"),
  respondToOffer: (accept: boolean) => invoke<void>("respond_to_offer", { accept }),
  stopReceiving: () => invoke<void>("stop_receiving"),
  installApps: (ids: string[]) => invoke<void>("install_apps", { ids }),
  // old PC
  findPeers: () => invoke<Peer[]>("find_peers"),
  pairWith: (address: string, code: string) => invoke<VisualMatch>("pair_with", { address, code }),
  /** Windows folder dialog; null when the user cancels. */
  pickFolder: () => invoke<FolderScan | null>("pick_folder"),
  startSending: (rootIds: string[], apps: WingetPackage[], windowsPrefs: boolean) =>
    invoke<void>("start_sending", { rootIds, apps, windowsPrefs, excludeClutter: true }),
  cancelTransfer: () => invoke<void>("cancel_transfer"),
};

/** Subscribe to a backend event for the component's lifetime. */
export function useTauriEvent<K extends keyof EventMap>(name: K, handler: (payload: EventMap[K]) => void) {
  const ref = useRef(handler);
  ref.current = handler;
  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    let gone = false;
    listen<EventMap[K]>(name, (e) => ref.current(e.payload))
      .then((u) => (gone ? u() : (unlisten = u)))
      .catch(() => {}); // browser preview: no backend
    return () => {
      gone = true;
      unlisten?.();
    };
  }, [name]);
}
