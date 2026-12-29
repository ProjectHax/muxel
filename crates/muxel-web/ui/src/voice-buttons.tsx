// The microphone, and what is being read aloud.

import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import { dictation, dropDictation, type Listener, toggleDictation } from "./dictation";
import { t } from "./i18n";
import { Icon, IconButton } from "./parts";
import { readingNow, stopReading } from "./reading";

const micLabel = (): string => {
  switch (dictation.value.is) {
    case "idle":
      return t("Dictate");
    case "asking":
      return t("Waiting for the microphone…");
    case "recording":
      return t("Stop and type what was said");
    case "transcribing":
      return t("Turning speech into text…");
  }
};

const micColor = (): string =>
  ({ idle: "", asking: "text-warning", recording: "text-danger", transcribing: "animate-pulse text-primary" })[
    dictation.value.is
  ];

/** Starts and ends dictation for whatever `to` says at that moment. */
export function MicButton({ to, class: className = "" }: { to: Listener | null; class?: string }) {
  return (
    <IconButton icon="mic.svg" label={micLabel()} class={`${micColor()} ${className}`} onClick={() => toggleDictation(to)} />
  );
}

export const MicIcon = () => <Icon name="mic.svg" class={micColor()} />;
export { micLabel };

/** What is going on with the microphone or the speakers, with a way to end it. */
export function SpeechStatus() {
  const now = dictation.value;
  if (now.is === "recording") {
    return (
      <Going what={<Recording since={now.since} />} label={t("Throw it away")} end={dropDictation} />
    );
  }
  if (now.is === "transcribing") {
    return <Going what={t("Turning speech into text…")} label={t("Cancel")} end={dropDictation} />;
  }
  if (readingNow()) return <Going what={t("Reading aloud…")} label={t("Stop reading")} end={() => stopReading(null)} />;
  return null;
}

function Recording({ since }: { since: number }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const seconds = Math.max(0, Math.round((now - since) / 1000));
  const time = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
  return <>{t("Listening… {time}", { time })}</>;
}

function Going({ what, label, end }: { what: ComponentChildren; label: string; end(): void }) {
  return (
    <div class="flex items-center gap-1 rounded border border-border bg-secondary py-1 pr-1 pl-3 text-xs shadow-lg">
      <span>{what}</span>
      <IconButton icon="close.svg" label={label} class="pointer-coarse:size-9" onClick={end} />
    </div>
  );
}
