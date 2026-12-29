// Sound from this browser's speakers.

let context: AudioContext | null = null;

function speakers(): AudioContext {
  context ??= new AudioContext();
  return context;
}

/** Browsers keep a page silent until somebody touches it. */
export function allowSound(): () => void {
  const touched = (): void => {
    const now = speakers();
    if (now.state !== "running") void now.resume().catch(() => {});
  };
  const heard = ["pointerdown", "keydown"] as const;
  for (const name of heard) addEventListener(name, touched, { capture: true, passive: true });
  return () => {
    for (const name of heard) removeEventListener(name, touched, { capture: true });
  };
}

export interface Playing {
  /** Once it is over, whichever way. */
  done: Promise<void>;
  stop(): void;
}

export async function play(sound: Blob): Promise<Playing> {
  const now = speakers();
  if (now.state !== "running") await now.resume();
  const source = now.createBufferSource();
  source.buffer = await now.decodeAudioData(await sound.arrayBuffer());
  source.connect(now.destination);
  const done = new Promise<void>((resolve) => (source.onended = () => resolve()));
  source.start();
  return { done, stop: () => source.stop() };
}
