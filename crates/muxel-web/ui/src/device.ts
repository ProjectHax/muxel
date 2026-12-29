// What this browser itself does, kept here and not in muxel: each device that has the
// panel open may be somewhere else.

import { type Signal, signal } from "@preact/signals";

/** On the computer muxel runs on, which rings by itself. */
const HERE = /^(localhost|127\.|\[::1\])/.test(location.hostname);

function kept<T extends string>(name: string, usual: T, known: readonly T[]): Signal<T> {
  const key = `muxel-${name}`;
  let first = usual;
  try {
    const there = localStorage.getItem(key) as T | null;
    if (there && known.includes(there)) first = there;
  } catch {
    // It has the usual ones for as long as the page is open.
  }
  const value = signal(first);
  value.subscribe((now) => {
    try {
      if (now === usual) localStorage.removeItem(key);
      else localStorage.setItem(key, now);
    } catch {
      // As above.
    }
  });
  return value;
}

const SWITCH = ["on", "off"] as const;
export type Switch = (typeof SWITCH)[number];

export const sounds = kept<Switch>("sounds", HERE ? "off" : "on", SWITCH);
export const notes = kept<Switch>("notifications", "off", SWITCH);
export const readsNew = kept("read-aloud", "off", ["off", "focused", "all"] as const);

/** What a browser only does over HTTPS, or on the computer itself. */
export const isSecure = window.isSecureContext;
