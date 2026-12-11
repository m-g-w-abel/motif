/** The phone's network (#354): only on a trusted Wi-Fi does it open the LAN, for jams and paired devices (`apps/desktop/src/wifi.rs`). Android only. */
export type Wifi = { wifi: boolean; ssid: string | null; trusted: boolean };

const call = async <T>(command: string, args?: Record<string, unknown>) => (await import('@tauri-apps/api/core')).invoke<T>(command, args);

export const wifiNow = () => call<Wifi>('wifi_now');
/** Trusts the Wi-Fi in use, asking for Location the first time: its name; rejects with why it can't. */
export const trustWifi = () => call<string>('trust_wifi');
export const trustedWifi = () => call<string[]>('trusted_wifi');
export const forgetWifi = (ssid: string) => call<void>('forget_wifi', { ssid });
