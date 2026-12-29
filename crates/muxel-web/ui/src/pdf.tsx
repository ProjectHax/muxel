// A PDF in the browser's own viewer. As a file of its own the page couldn't show it:
// muxel never sends a project's file as something to look at.

import { t } from "./i18n";
import { type FileAt, useFile } from "./look";
import { closeDialog, Dialog, DialogButton, dialog } from "./menu";
import type { Repo } from "./proto";
import { narrow } from "./screen";
import { nameOf } from "./tree";

export function previewPdf(at: Repo, path: string): void {
  const file: FileAt = at.kind === "project" ? { project: at.id, path } : { worktree: at.id, path };
  dialog.value = <Pdf file={file} name={nameOf(path)} />;
}

function Pdf({ file, name }: { file: FileAt; name: string }) {
  const { address, why } = useFile(file, "application/pdf");
  // Phones only show the first page, or nothing, inside of another one.
  const inside = navigator.pdfViewerEnabled && !narrow.value;
  const looks = "rounded bg-muted px-3 py-1.5 hover:opacity-90 pointer-coarse:py-2.5";
  return (
    <Dialog title={name} cancel={closeDialog} large={inside}>
      {!address && <p class="flex-1 text-muted-foreground">{why ?? t("Loading…")}</p>}
      {address && inside && <iframe src={address} title={name} class="min-h-0 w-full flex-1 rounded bg-background" />}
      <div class="mt-3 flex flex-none justify-end gap-2">
        {address && (
          <>
            <a href={address} download={name} class={looks}>
              {t("Download")}
            </a>
            <a href={address} target="_blank" rel="noreferrer" class={looks}>
              {t("Open in a new tab")}
            </a>
          </>
        )}
        <DialogButton onClick={closeDialog}>{t("Close")}</DialogButton>
      </div>
    </Dialog>
  );
}
