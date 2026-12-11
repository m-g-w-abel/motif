/** The phone's network for jams (#354): on a trusted Wi-Fi a jam opens the LAN (`apps/desktop/src/wifi.rs`). Android only. */
export type Wifi = { wifi: boolean; ssid: string | null; trusted: boolean };

const call = async <T>(command: string, args?: Record<string, unknown>) => (await import('@tauri-apps/api/core')).invoke<T>(command, args);

export const jamWifi = () => call<Wifi>('jam_wifi');
/** Trusts the Wi-Fi in use, asking for Location the first time: its name; rejects with why it can't. */
export const trustWifi = () => call<string>('trust_wifi');
export const trustedWifi = () => call<string[]>('trusted_wifi');
export const forgetWifi = (ssid: string) => call<void>('forget_wifi', { ssid });
