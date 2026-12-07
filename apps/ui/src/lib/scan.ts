/**
 * Scans a QR code with the phone's camera (Android): its text, `denied` without the camera permission, or
 * null when backed out of. Other failures throw, with the plugin's message. `scanning` is told while the
 * camera is up, so system back closes the camera rather than the dialog under it.
 */
export async function scanQr(scanning: (on: boolean) => void): Promise<string | 'denied' | null> {
  try {
    const scanner = await import('@tauri-apps/plugin-barcode-scanner');
    let permission = await scanner.checkPermissions();
    if (permission !== 'granted') permission = await scanner.requestPermissions();
    if (permission !== 'granted') return 'denied';
    scanning(true);
    return (await scanner.scan({ formats: [scanner.Format.QRCode] })).content;
  } catch (err) {
    // Plugins reject with `{ message }`. Backing out of the camera rejects too; that needs no message.
    const reason = (err as { message?: string } | null)?.message ?? String(err);
    if (/cancel/i.test(reason)) return null;
    throw new Error(`Can't scan: ${reason}`);
  } finally {
    scanning(false);
  }
}

/** Opens Android's settings for this app, to allow the camera. */
export const openAppSettings = () => import('@tauri-apps/plugin-barcode-scanner').then((s) => s.openAppSettings());
