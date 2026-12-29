// What happened: notifications, and panes that are closing.

import { t } from "./i18n";
import { Icon, IconButton } from "./parts";
import type { Closing, Notification, NotificationKind } from "./proto";
import { run } from "./session";
import { closing, notifications, projects, selectPane } from "./store";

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

/** Closed panes that can still come back. */
export function ClosingNow() {
  if (!closing.value.length) return null;
  return (
    <div class="fixed right-3 bottom-3 z-20 flex max-w-[calc(100%-1.5rem)] flex-col items-end gap-1" role="status">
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
