// A diff on the page: green and red lines, one below the other or side by side.

import { signal } from "@preact/signals";
import { useMemo } from "preact/hooks";
import { type FileDiff, type Line, parseDiff, sideBySide } from "./diff";
import { t } from "./i18n";
import { useLook } from "./look";
import { closeDialog, Dialog, DialogButton, dialog } from "./menu";
import { openFile } from "./open";
import { Notice } from "./parts";
import type { DiffOf, Repo } from "./proto";
import { narrow } from "./screen";

const SIDE_BY_SIDE = "muxel-diff-split";
const split = signal(remembered());

function remembered(): boolean {
  try {
    return localStorage.getItem(SIDE_BY_SIDE) !== null;
  } catch {
    return false;
  }
}

function toggleSplit(): void {
  split.value = !split.value;
  try {
    if (split.value) localStorage.setItem(SIDE_BY_SIDE, "yes");
    else localStorage.removeItem(SIDE_BY_SIDE);
  } catch {
    // It is only for as long as the page is open then.
  }
}

/** Lines that are drawn at once. Beyond that a browser gets slow. */
const MOST_LINES = 20_000;

const paint: Record<Line["kind"], string> = {
  same: "",
  added: "bg-success/15",
  removed: "bg-danger/15",
  hunk: "bg-muted text-muted-foreground",
  note: "text-muted-foreground",
};
const sign: Record<Line["kind"], string> = { same: " ", added: "+", removed: "-", hunk: "", note: "" };

export function DiffText({ text }: { text: string }) {
  const files = useMemo(() => parseDiff(text), [text]);
  const all = files.reduce((sum, { lines }) => sum + lines.length, 0);
  if (!all) return <Notice title={t("No changes")} />;
  let left = MOST_LINES;
  return (
    <div class="h-full overflow-auto font-mono text-(length:--code-size) leading-[1.6] select-text">
      {files.map((file, index) => {
        const lines = file.lines.slice(0, Math.max(0, left));
        left -= file.lines.length;
        return lines.length > 0 && <OneFile key={file.path ?? index} file={{ ...file, lines }} alone={files.length === 1} />;
      })}
      {all > MOST_LINES && (
        <p class="p-2 text-muted-foreground">
          {t("{count} more lines aren't shown", { count: String(all - MOST_LINES) })}
        </p>
      )}
    </div>
  );
}

function OneFile({ file, alone }: { file: FileDiff; alone: boolean }) {
  const lines = split.value && !narrow.value ? <SideBySide lines={file.lines} /> : <Unified lines={file.lines} />;
  if (alone || !file.path) return lines;
  return (
    <details open class="[contain-intrinsic-size:auto_500px] [content-visibility:auto]">
      <summary class="sticky top-0 z-10 cursor-pointer border-y border-border bg-title-bar px-2 py-1 font-sans">
        {file.path} <Counts file={file} />
      </summary>
      {lines}
    </details>
  );
}

function Counts({ file: { added, removed } }: { file: Pick<FileDiff, "added" | "removed"> }) {
  return (
    <span class="ml-1 whitespace-nowrap">
      {added > 0 && <span class="text-success">+{added} </span>}
      {removed > 0 && <span class="text-danger">−{removed}</span>}
    </span>
  );
}

function Unified({ lines }: { lines: Line[] }) {
  if (narrow.value) {
    // Nothing is wider than a phone, and one number says enough.
    return (
      <div>
        {lines.map((line, index) => (
          <div key={index} class={`flex ${paint[line.kind]}`}>
            {line.kind !== "hunk" && line.kind !== "note" && (
              <span class="w-8 flex-none pr-1 text-right text-muted-foreground/70 select-none">
                {line.new ?? line.old ?? ""}
              </span>
            )}
            <span class="w-3 flex-none text-center text-muted-foreground select-none">{sign[line.kind]}</span>
            <span class="min-w-0 flex-1 pr-1 break-words whitespace-pre-wrap">{line.text || " "}</span>
          </div>
        ))}
      </div>
    );
  }
  return (
    <div class="w-max min-w-full">
      {lines.map((line, index) => (
        <div key={index} class={`flex whitespace-pre ${paint[line.kind]}`}>
          <Number line={line} side="old" />
          <Number line={line} side="new" />
          <span class="w-4 flex-none text-center text-muted-foreground select-none">{sign[line.kind]}</span>
          <span class="pr-4">{line.text || " "}</span>
        </div>
      ))}
    </div>
  );
}

function Number({ line, side }: { line: Line; side: "old" | "new" }) {
  return (
    <span class="w-10 flex-none pr-1 text-right text-muted-foreground/70 select-none">{line[side] ?? ""}</span>
  );
}

function SideBySide({ lines }: { lines: Line[] }) {
  return (
    <div class="grid grid-cols-2">
      {sideBySide(lines).map(({ left, right }, index) =>
        left && left === right && left.kind !== "same" ? (
          <div key={index} class={`col-span-2 px-2 break-all whitespace-pre-wrap ${paint[left.kind]}`}>
            {left.text}
          </div>
        ) : (
          <>
            <Half key={`${index}l`} line={left} side="old" />
            <Half key={`${index}r`} line={right} side="new" />
          </>
        ),
      )}
    </div>
  );
}

function Half({ line, side }: { line: Line | null; side: "old" | "new" }) {
  return (
    <div class={`flex min-w-0 ${side === "new" ? "border-l border-border" : ""} ${line ? paint[line.kind] : "bg-muted/50"}`}>
      {line && <Number line={line} side={side} />}
      <span class="min-w-0 flex-1 px-1 break-all whitespace-pre-wrap">{line?.text}</span>
    </div>
  );
}

export function SplitButton() {
  if (narrow.value) return null;
  return (
    <button type="button" class="rounded bg-muted px-2 py-1 text-xs hover:opacity-90" onClick={toggleSplit}>
      {split.value ? t("Unified") : t("Split")}
    </button>
  );
}

interface OneDiff {
  of: DiffOf;
  title: string;
  at: Repo;
  /** Its file, if that can be opened. */
  file: string | null;
}

/** One file's diff in front of everything, with the file itself a press away. */
export const showDiff = (what: OneDiff): void => void (dialog.value = <FileDiffDialog {...what} />);

function FileDiffDialog({ of, title, at, file }: OneDiff) {
  const { told, why } = useLook({ about: "diff", of });
  return (
    <Dialog title={title} cancel={closeDialog} large>
      <div class="min-h-0 flex-1 rounded border border-border bg-background">
        {told ? <DiffText text={told.text} /> : <Notice title={why ?? t("Loading…")} />}
      </div>
      <div class="mt-3 flex flex-none items-center justify-end gap-2">
        <SplitButton />
        <span class="flex-1" />
        {file !== null && (
          <DialogButton
            onClick={() => {
              closeDialog();
              openFile(at, file);
            }}
          >
            {t("Open file")}
          </DialogButton>
        )}
        <DialogButton onClick={closeDialog}>{t("Close")}</DialogButton>
      </div>
    </Dialog>
  );
}

const REFRESH = 3000;

/** What a diff pane shows. */
export function DiffPane({ pane }: { pane: string }) {
  const { told, why } = useLook({ about: "diff", of: { kind: "pane", pane } }, REFRESH);
  if (!told) return <Notice title={why ?? t("Loading…")} />;
  return (
    <div class="relative size-full bg-background">
      <DiffText text={told.text} />
      <div class="absolute right-3 bottom-2">
        <SplitButton />
      </div>
    </div>
  );
}
