// muxel's own updates: what there is, and going on to it.

import { t } from "./i18n";
import { Markdown } from "./markdown";
import { closeDialog, Dialog, DialogButton, dialog } from "./menu";
import { Icon } from "./parts";
import type { UpdateStep } from "./proto";
import { run } from "./session";
import { update } from "./store";

/** What the button in the title bar says, if there is something to do. */
function news(step: UpdateStep): string | null {
  switch (step.is) {
    case "available":
      return t("muxel {version} is available", { version: step.version });
    case "downloading":
      return t("Downloading the update…");
    case "ready":
      return t("Restart to update");
    case "restarting":
      return t("Restarting…");
    default:
      return null;
  }
}

export const showUpdate = (): void => void (dialog.value = <UpdateDialog />);

export function UpdateButton() {
  const label = update.value && news(update.value.step);
  if (!label) return null;
  return (
    <button
      type="button"
      class="flex flex-none items-center gap-1 rounded bg-primary px-1.5 py-1 text-xs text-primary-foreground"
      title={label}
      aria-label={label}
      onClick={showUpdate}
    >
      <Icon name="arrow-up.svg" class="text-sm" />
      <span class="max-md:hidden">{label}</span>
    </button>
  );
}

function UpdateDialog() {
  const now = update.value;
  if (!now) return null;
  const { step, version } = now;
  return (
    <Dialog title={t("muxel updates")} cancel={closeDialog}>
      <p class="text-muted-foreground">{t("This is muxel {version}.", { version })}</p>
      <div class="mt-2 max-h-[50vh] overflow-y-auto">
        <State step={step} />
      </div>
      <div class="mt-4 flex flex-wrap justify-end gap-2">
        <DialogButton onClick={closeDialog}>{t("Close")}</DialogButton>
        <Go step={step} />
      </div>
    </Dialog>
  );
}

function State({ step }: { step: UpdateStep }) {
  switch (step.is) {
    case "off":
      return <p>{t("It was built from source, so it doesn't look for updates.")}</p>;
    case "idle":
      return null;
    case "checking":
      return <p>{t("Looking for updates…")}</p>;
    case "upToDate":
      return <p>{t("There is nothing newer.")}</p>;
    case "available":
      return (
        <>
          <p class="font-medium">{t("muxel {version} is available", { version: step.version })}</p>
          {step.byHand !== null && (
            <p class="mt-1">
              {t("Update it on the computer it runs on:")} <code class="break-words">{step.byHand}</code>
            </p>
          )}
          {step.notes && <Markdown text={step.notes} from={{ project: "", path: null }} />}
        </>
      );
    case "downloading":
      return <p>{t("Downloading the update…")}</p>;
    case "ready":
      return (
        <>
          <p>{t("The update is there. muxel restarts for it, and this page comes back by itself.")}</p>
          {step.error && <p class="mt-1 text-danger">{step.error}</p>}
        </>
      );
    case "restarting":
      return <p>{step.text}</p>;
    case "failed":
      return <p class="text-danger">{step.why}</p>;
  }
}

function Go({ step }: { step: UpdateStep }) {
  switch (step.is) {
    case "idle":
    case "upToDate":
    case "failed":
      return (
        <DialogButton kind="primary" onClick={() => run({ name: "checkForUpdates" })}>
          {t("Check for updates")}
        </DialogButton>
      );
    case "available":
      return step.byHand === null ? (
        <DialogButton kind="primary" onClick={() => run({ name: "downloadUpdate" })}>
          {t("Download")}
        </DialogButton>
      ) : null;
    case "ready":
      return (
        <DialogButton kind="primary" onClick={() => run({ name: "restartMuxel" })}>
          {t("Restart")}
        </DialogButton>
      );
    default:
      return null;
  }
}
