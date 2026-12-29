// Web pages. Those of the computer muxel runs on show here, by way of muxel. Any other
// site opens in a tab of its own: most of them refuse to be part of another page.

import { signal } from "@preact/signals";
import { useEffect, useState } from "preact/hooks";
import { t } from "./i18n";
import { addressOf, isLocal, relayed } from "./local";
import { IconButton, Notice, SmallButton } from "./parts";
import { connection, report } from "./session";

/** The page beside the panes, empty until it has an address. */
export const previewing = signal<string | null>(null);

/** Open `url` the way that works for it. Needs a press: browsers stop other new tabs. */
export function openPage(url: string): void {
  if (!url || isLocal(url)) previewing.value = url;
  else openOutside(url);
}

const openOutside = (url: string): void => void window.open(url, "_blank", "noopener,noreferrer");

export function PreviewPanel() {
  const url = previewing.value;
  if (url === null) return null;
  return <Page url={url} go={openPage} close={() => (previewing.value = null)} />;
}

/** Where a browser pane was sent from here. The desktop's stays where it is. */
const sent = signal<Record<string, string>>({});

export function BrowserPane({ pane, url }: { pane: string; url: string }) {
  const go = (to: string): void => {
    if (isLocal(to)) sent.value = { ...sent.value, [pane]: to };
    else openPage(to);
  };
  return <Page url={sent.value[pane] ?? url} go={go} />;
}

type Shown =
  | { is: "asking" }
  | { is: "there"; address: string }
  | { is: "silent" }
  | { is: "refused"; why: string };

/** One page with its address above it. */
export function Page(props: { url: string; go(url: string): void; close?(): void }) {
  const { url, go, close } = props;
  const [typed, setTyped] = useState(url);
  const [shown, setShown] = useState<Shown>({ is: "asking" });
  const [again, setAgain] = useState(0);
  const online = connection.value?.link.value === "open";
  const local = isLocal(url);
  useEffect(() => setTyped(url), [url]);
  // The window that relays can have changed while the connection was gone.
  useEffect(() => {
    if (!local || !online) return;
    let over = false;
    setShown({ is: "asking" });
    relayed(url).then(
      ({ address, answers }) => over || setShown(answers ? { is: "there", address } : { is: "silent" }),
      (error: Error) => over || setShown({ is: "refused", why: error.message }),
    );
    return () => void (over = true);
  }, [url, local, online, again]);
  const enter = (): void => {
    const address = addressOf(typed);
    if (!address) return report(t("That isn't a web address"));
    if (address === url) setAgain((count) => count + 1);
    else go(address);
  };
  const reload = (): void => setAgain((count) => count + 1);
  const outside = shown.is === "there" ? shown.address : local ? null : url || null;
  return (
    <div class="flex h-full min-h-0 flex-col">
      <form
        class="flex h-9 flex-none items-center gap-1 border-b border-border bg-title-bar px-1"
        onSubmit={(event) => {
          event.preventDefault();
          enter();
        }}
      >
        <IconButton icon="refresh.svg" label={t("Reload")} onClick={reload} />
        <input
          class="min-w-0 flex-1 rounded bg-muted px-2 py-1 text-xs outline-none focus:ring-1 focus:ring-primary pointer-coarse:text-base"
          type="text"
          inputMode="url"
          autocapitalize="off"
          autocomplete="off"
          spellcheck={false}
          aria-label={t("Address")}
          value={typed}
          onInput={({ currentTarget }) => setTyped(currentTarget.value)}
          onKeyDown={(event) => event.stopPropagation()}
        />
        {outside && (
          <IconButton
            icon="external-link.svg"
            label={t("Open in a new tab")}
            onClick={() => openOutside(outside)}
          />
        )}
        {close && <IconButton icon="close.svg" label={t("Close")} onClick={close} />}
      </form>
      <div class="min-h-0 flex-1">
        {!url ? (
          <Notice title={t("Type an address above")}>
            {t("Pages of the computer muxel runs on show here. Other sites open in a new tab.")}
          </Notice>
        ) : !local ? (
          <Notice title={t("Other sites open in a tab of their own")}>
            <SmallButton primary onClick={() => openPage(url)}>
              {t("Open {site}", { site: hostOf(url) })}
            </SmallButton>
          </Notice>
        ) : shown.is === "there" ? (
          <iframe
            key={again}
            src={shown.address}
            title={url}
            class="size-full bg-white"
            // Neither it nor a tab that it opens may take the panel's place in this one.
            sandbox="allow-downloads allow-forms allow-modals allow-popups allow-same-origin allow-scripts"
            allow="clipboard-write; fullscreen"
            referrerpolicy="no-referrer"
          />
        ) : shown.is === "silent" ? (
          <Notice title={t("Nothing answers at {site}", { site: hostOf(url) })}>
            <p>{t("Start its server on the computer muxel runs on, then try again.")}</p>
            <SmallButton primary onClick={reload}>
              {t("Try again")}
            </SmallButton>
          </Notice>
        ) : (
          <Notice title={shown.is === "refused" ? shown.why : t("Loading…")} />
        )}
      </div>
    </div>
  );
}

function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}
