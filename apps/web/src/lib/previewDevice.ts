/**
 * Device frames of the Preview browser (BrowserFrame): the size of each device and how much a
 * frame is scaled down to fit the area. Pure, tested in apps/server/test/web-logic2.test.ts.
 */

export type Device = 'fill' | 'phone' | 'tablet' | 'laptop';

export const DEVICE_SIZES: Record<Exclude<Device, 'fill'>, [number, number]> = { phone: [390, 844], tablet: [820, 1180], laptop: [1366, 768] };

/** A device frame is never drawn smaller than this (a tiny or hidden panel would flip or vanish it). */
export const MIN_SCALE = 0.05;

/** The page size of a device, width × height (swapped when rotated); null — the page fills the area. */
export function deviceSize(device: Device, rotated: boolean): [number, number] | null {
  if (device === 'fill') return null;
  const [w, h] = DEVICE_SIZES[device];
  return rotated ? [h, w] : [w, h];
}

/** Scale that fits a frame of `size` into an area (8 px padding on each side), never above 1. */
export const fitScale = (areaWidth: number, areaHeight: number, size: [number, number]) => Math.max(MIN_SCALE, Math.min(1, (areaWidth - 16) / size[0], (areaHeight - 16) / size[1]));
