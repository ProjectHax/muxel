import type { ComponentType } from "preact";
import { useEffect, useState } from "preact/hooks";
import { t } from "./i18n";
import { Notice } from "./parts";

/** A part of the page that is only fetched once it is shown. */
export function later<P extends object>(load: () => Promise<ComponentType<P>>): ComponentType<P> {
  let loaded: ComponentType<P> | null = null;
  return function Later(props: P) {
    const [state, setState] = useState<"loading" | "there" | "gone">(loaded ? "there" : "loading");
    useEffect(() => {
      if (loaded) return;
      load().then(
        (part) => {
          loaded = part;
          setState("there");
        },
        () => setState("gone"),
      );
    }, []);
    if (loaded) {
      const Part = loaded;
      return <Part {...props} />;
    }
    // Another version of muxel has parts with other names.
    return state === "gone" ? <Notice title={t("muxel was updated")}>{t("Reload the page to go on.")}</Notice> : null;
  };
}
