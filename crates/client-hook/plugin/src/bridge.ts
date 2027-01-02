/** Magnolia, through the addresses the DLL answers (`crates/client-hook/src/browser.rs`). */
import type { Message, Reply, SkinIndex } from './types';

const ORIGIN = 'https://magnolia';

export function log(...args: unknown[]): void {
  console.log('[Magnolia]', ...args);
}

/** The answer of `path` as JSON, or `null`. */
async function get<T>(path: string, init?: RequestInit): Promise<T | null> {
  try {
    const res = await fetch(`${ORIGIN}${path}`, { cache: 'no-store', ...init });
    return res.ok ? await res.json() : null;
  } catch {
    return null;
  }
}

export const index = async (): Promise<SkinIndex> => (await get<SkinIndex>('/index.json')) ?? {};

/** `null`: Magnolia is not open. Sent as plain text: the browser asks no permission for that first. */
export const ask = (message: Message): Promise<Reply | null> =>
  get('/event', {
    method: 'POST',
    headers: { 'Content-Type': 'text/plain;charset=UTF-8' },
    body: JSON.stringify(message),
  });
