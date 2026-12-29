// What happened: notifications, and panes that are closing.

import { signal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { t } from "./i18n";
import { RingingCard } from "./logs";
import { Icon, IconButton } from "./parts";
import type { Closing, Notification, NotificationKind } from "./proto";
import { connection, run } from "./session";
import { drawer, narrow } from "./screen";
import { closing, notifications, projects, selectPane } from "./store";
import { SpeechStatus } from "./voice-buttons";

const color: Record<NotificationKind, string> = {
  blocked: "text-warning",
  done: "text-success",
  success: "text-success",
  error: "text-danger",
};

export function Notifications({ chosen }: { chosen(): void }) {
  const all = notifications.value;
  if (!all.length) return null;
  return (
    <section class="border-b border-sidebar-accent pb-2">
      <h2 class="flex items-center justify-between px-3 pt-2 pb-1 text-xs font-semibold text-muted-foreground">
        {t("NOTIFICATIONS")}
        <button
          type="button"
          class="rounded px-1 font-normal hover:bg-sidebar-accent pointer-coarse:py-2"
          onClick={() => run({ name: "clearNotifications" })}
        >
          {t("Clear")}
        </button>
      </h2>
      {all.map((note) => (
        <Note key={note.id} note={note} chosen={chosen} />
      ))}
    </section>
  );
}

function Note({ note, chosen }: { note: Notification; chosen(): void }) {
  const inProject = projects.value?.find(({ panes }) => panes.some(({ id }) => id === note.pane));
  return (
    <div class="group mx-1 flex items-start gap-1 rounded hover:bg-sidebar-accent/50">
      <button
        type="button"
        class="flex min-w-0 flex-1 items-start gap-2 px-2 py-1 text-left text-xs pointer-coarse:py-2"
        onClick={() => {
          run({ name: "dismissNotification", id: note.id });
          if (!inProject || !note.pane) return;
          selectPane(inProject, note.pane);
          chosen();
        }}
      >
        <Icon name="bell.svg" class={`mt-0.5 text-sm ${color[note.kind]}`} />
        <span class="min-w-0">
          <span class="block truncate">{note.title}</span>
          <span class="line-clamp-3 break-words text-muted-foreground">{note.text}</span>
        </span>
      </button>
      <IconButton
        icon="close.svg"
        label={t("Dismiss")}
        class="opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100"
        onClick={() => run({ name: "dismissNotification", id: note.id })}
      />
    </div>
  );
}

/** Files on their way to muxel, by name. */
export const sending = signal<string[]>([]);
/** What was said about it long enough. */
const read = signal<ReadonlySet<string>>(new Set());
const READING = 6000;

/** What came of something done here, for a moment: it stays in the list. */
function Outcome({ note }: { note: Notification }) {
  const done = (): void => void (read.value = new Set(read.value).add(note.id));
  useEffect(() => {
    const timer = setTimeout(done, READING);
    return () => clearTimeout(timer);
  }, []);
  return (
    <button
      type="button"
      class="flex max-w-sm items-start gap-2 rounded border border-border bg-secondary px-3 py-2 text-left text-xs shadow-lg"
      onClick={done}
    >
      <Icon name="bell.svg" class={`mt-0.5 text-sm ${color[note.kind]}`} />
      <span class="min-w-0">
        <span class="block">{note.title}</span>
        <span class="line-clamp-6 break-words whitespace-pre-line text-muted-foreground">{note.text}</span>
      </span>
    </button>
  );
}

/** Closed panes that can still come back, and how things went. */
export function Corner() {
  const me = connection.value?.browser.value;
  const mine = notifications.value.filter(({ id, browser }) => me && browser === me && !read.value.has(id));
  // A phone's menu says which reminders are due, and its last row has to stay in reach.
  const menu = narrow.value && drawer.value;
  const bottom = menu
    ? "bottom-[calc(3.5rem+env(safe-area-inset-bottom)+var(--free-below,0px))]"
    : "bottom-[calc(0.75rem+var(--free-below,0px))]";
  return (
    <div class={`fixed right-3 ${bottom} z-20 flex max-w-[calc(100%-1.5rem)] flex-col items-end gap-1`} role="status">
      {!menu && <RingingCard />}
      <SpeechStatus />
      {mine.slice(0, 3).map((note) => (
        <Outcome key={note.id} note={note} />
      ))}
      {sending.value.length > 0 && (
        <span class="max-w-full truncate rounded border border-border bg-secondary px-3 py-2 text-xs shadow-lg">
          {t("Sending {name}…", { name: sending.value.join(", ") })}
        </span>
      )}
      {closing.value.map((one) => (
        <Chip key={one.id} one={one} />
      ))}
    </div>
  );
}

function Chip({ one }: { one: Closing }) {
  const undo = one.needsDecision ? t("Keep") : t("Undo");
  const looks = "rounded px-2 py-1 hover:bg-muted pointer-coarse:py-2";
  return (
    <div
      class={`flex max-w-full items-center gap-1 rounded border bg-secondary py-1 pr-1 pl-3 text-xs shadow-lg ${one.needsDecision ? "border-warning" : "border-border"}`}
    >
      <span class="min-w-0 truncate">{one.text}</span>
      {one.needsDecision && (
        <button
          type="button"
          class={`${looks} text-danger`}
          onClick={() => run({ name: "finishClose", close: one.id })}
        >
          {t("Close")}
        </button>
      )}
      <button type="button" class={looks} onClick={() => run({ name: "undoClose", close: one.id })}>
        {one.seconds === null ? undo : `${undo} ${one.seconds}`}
      </button>
    </div>
  );
}
