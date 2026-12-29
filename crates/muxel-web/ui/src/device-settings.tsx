// What this browser does by itself. Kept here, for each device has its own.

import { useState } from "preact/hooks";
import { allowNotes, canNotify, ring } from "./alerts";
import { isSecure, notes, readsNew, sounds } from "./device";
import { Group, Row, Segments, Stepper, Switch } from "./forms";
import { t } from "./i18n";
import { LARGEST, SMALLEST } from "./letters";
import { SmallButton } from "./parts";
import { chosenSize, resizeText, textSize, usualSize } from "./screen";

export function DeviceSettings() {
  const [refused, setRefused] = useState(() => canNotify() && Notification.permission === "denied");
  const allow = async (on: boolean): Promise<void> => {
    if (!on) return void (notes.value = "off");
    const allowed = await allowNotes();
    setRefused(!allowed);
    if (allowed) notes.value = "on";
  };
  const secure = !isSecure && t("Browsers only allow this over HTTPS, or on the computer muxel runs on.");
  return (
    <div class="max-w-2xl space-y-4">
      <p class="text-xs text-muted-foreground">
        {t("These are for this browser alone. What muxel alerts about, and how loudly, is set on the desktop.")}
      </p>
      <Group title={t("Text")}>
        <Row
          label={t("Terminals and code")}
          desc={t("How large the text is, on this device alone. Two fingers on a terminal change it too.")}
        >
          {chosenSize.value !== null && (
            <SmallButton onClick={() => resizeText(null)}>{t("Back to {size}", { size: String(usualSize.value) })}</SmallButton>
          )}
          <Stepper value={textSize.value} least={SMALLEST} most={LARGEST} set={resizeText} />
        </Row>
        <p
          class="overflow-hidden rounded-b-md bg-terminal px-3 py-2 font-mono text-(length:--code-size) leading-tight whitespace-pre"
          aria-hidden="true"
        >
          {"$ cargo test --workspace\ntest result: ok. 128 passed"}
        </p>
      </Group>
      <Group title={t("Alerts")}>
        <Row label={t("Sounds")} desc={t("Ring here when an agent finishes or waits for you, and for reminders.")}>
          <SmallButton onClick={() => void ring("done", true)}>{t("Play one")}</SmallButton>
          <Switch on={sounds.value === "on"} set={(on) => (sounds.value = on ? "on" : "off")} />
        </Row>
        <Row
          label={t("Notifications")}
          desc={t("Show them in the system's notifications while you look at something else.")}
          warn={secure || (refused ? t("They are blocked for this page in the browser's settings.") : null)}
        >
          <Switch
            disabled={!canNotify()}
            on={notes.value === "on" && canNotify() && Notification.permission === "granted"}
            set={(on) => void allow(on)}
          />
        </Row>
      </Group>
      <Group title={t("Speech")}>
        <Row
          label={t("Read replies aloud by themselves")}
          desc={t("From this browser's speakers, in the voice that is chosen on the desktop.")}
        >
          <Segments
            value={readsNew.value}
            options={[
              ["off", t("Off")],
              ["focused", t("The pane in front")],
              ["all", t("Every agent")],
            ]}
            set={(to) => (readsNew.value = to)}
          />
        </Row>
        <Row
          label={t("Dictation")}
          desc={t("The microphone button types what you say to the agent in front.")}
          warn={secure || null}
        />
      </Group>
    </div>
  );
}
