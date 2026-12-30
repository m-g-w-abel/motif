/** What `MainActivity.Storage` (`MainActivity.kt`) adds to the Android app's WebView: keep the two in step. */
export interface AndroidBridge {
  /** All files access (Android 11+) or storage read permission (older). */
  hasAllFilesAccess(): boolean;
  /** Opens the system toggle (or asks, before Android 11). */
  openAllFilesSettings(): void;
  /** Opens the system folder picker; the tree URI (or null) arrives at `window.motifFolderPicked`. */
  pickFolder(): void;
  /** Dark status and navigation bar icons (for a light theme), or light ones. */
  setBarIconsDark(dark: boolean): void;
  /** Holds Wi-Fi's multicast lock (for mDNS) while on. */
  setMulticast(on: boolean): void;
  /** The motif:// link the app was opened with, once. */
  takeLink(): string | null;
  /** Asks the launcher to pin a shortcut; false if it can't pin any. */
  pinShortcut(link: string, label: string, cover: string | null): boolean;
  /** The app icon the launcher shows: an `APP_ICONS` id (`appIcons.ts`). */
  appIcon(): string;
  setAppIcon(id: string): void;
  /** Sends system back (swipe and press) to `window.motifBack` ahead of Tauri's own handler. */
  followBack(): void;
  /** Android's font size setting (1 is the default). */
  fontScale(): number;
  /** Sends the volume keys to `window.motifVolumeKey` while on. */
  setVolumeKeys(on: boolean): void;
  /** A remote engine's playback (`RemoteMedia` JSON) for the notification, or null for the phone's. */
  setRemoteMedia(json: string | null): void;
  /** Opens YouTube's sign-in page; its cookies (a cookies.txt) or null arrive at `window.motifYouTubeSignedIn`. */
  signInToYouTube(): void;
  /** The app's version; null in the debug (`.dev`) build, which isn't released. */
  releaseVersion(): string | null;
  /** The installed yt-dlp add-on's version name, `0.8.0 (youtubedl-android 0.18.1)`; null without one signed like Motif. */
  addOnVersion(): string | null;
  /** The youtubedl-android version this Motif was built with. */
  addOnRuntime(): string;
}

/** The Android app's bridge; undefined anywhere else. */
export const android = (globalThis as { MotifAndroid?: AndroidBridge }).MotifAndroid;
