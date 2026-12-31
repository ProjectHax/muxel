// The forms of what Settings lists, one for each kind.

import type { ComponentChildren } from "preact";
import { content, drafts, edit, type ItemOf } from "./drafts";
import {
  Group,
  NumberField,
  Row,
  Segments,
  Select,
  Stepper,
  Switch,
  TextArea,
  TextField,
  useTyped,
} from "./forms";
import { t } from "./i18n";
import { look, useLook } from "./look";
import type { EnvVar, LoopSchedule, SavedItem, SavedKind, SshAuth } from "./proto";
import { projects } from "./store";
import { useState } from "preact/hooks";

export type Change<K extends SavedKind> = (change: Partial<ItemOf<K>>) => void;

export function changer<K extends SavedKind>(kind: K, item: ItemOf<K>): Change<K> {
  return (change) => edit({ kind, item: { ...item, ...change } } as SavedItem);
}

/** Text of which none is the same as nothing. */
const orNull = (text: string): string | null => text || null;

const presetOptions = (): [string, string][] => (content.value?.presets ?? []).map(({ id, name }) => [id, name]);

export const presetName = (id: string | null): string | null =>
  content.value?.presets.find((preset) => preset.id === id)?.name ?? null;

export function AutoMode({ presses, set }: { presses: number; set(presses: number): void }) {
  return (
    <Row label={t("Auto mode")} desc={t("How many times Shift+Tab is pressed at startup.")}>
      <Stepper value={presses} most={9} set={set} />
    </Row>
  );
}

const showEnv = (env: EnvVar[]): string => env.map(({ key, value }) => `${key}=${value}`).join("\n");

function readEnv(text: string): EnvVar[] {
  return text.split("\n").flatMap((line) => {
    const at = line.indexOf("=");
    return at > 0 && line.slice(0, at).trim() ? [{ key: line.slice(0, at).trim(), value: line.slice(at + 1) }] : [];
  });
}

const showMarkers = (markers: string[]): string => markers.join(", ");
const readMarkers = (text: string): string[] =>
  text
    .split(",")
    .map((marker) => marker.trim())
    .filter(Boolean);

export const showLines = (lines: string[]): string => lines.join("\n");
export const readLines = (text: string): string[] => text.split("\n").filter((line) => line.trim());

function Markers(props: { label: string; desc: string; markers: string[]; set(markers: string[]): void }) {
  const typed = useTyped(props.markers, showMarkers, readMarkers, props.set);
  return (
    <Row label={props.label} desc={props.desc}>
      <TextField hint={t("comma-separated; blank = default")} {...typed} />
    </Row>
  );
}

export function PresetForm({ item }: { item: ItemOf<"preset"> }) {
  const set = changer("preset", item);
  const env = useTyped(item.env, showEnv, readEnv, (env) => set({ env }));
  const lost = env.value.split("\n").some((line) => line.trim() && !readEnv(line).length);
  const args = drafts.value[item.id]?.args ?? content.value?.args[item.id] ?? "";
  const { injection } = item;
  const muse = /(^|[\\/])muse(\.exe)?$/i.test(item.program ?? "");
  const deliveries: [typeof injection.mode, string][] = [
    ["none", t("None")],
    ["cli_flag", t("CLI flag")],
    ["type_in", t("Type-in")],
    ...(muse || injection.mode === "session_hook"
      ? [["session_hook", t("At session start")] as [typeof injection.mode, string]]
      : []),
  ];
  const delivery = {
    none: t("The prompt is kept here but not sent."),
    cli_flag: t("Passed on the command line with the flag below."),
    type_in: t("Typed into the agent once it has started."),
    session_hook: t("Handed to the agent when its session starts."),
  }[injection.mode];
  const kind = (
    <>
      <Row label={t("Type")}>
        <Segments
          value={item.kind}
          options={[
            ["Terminal", t("Agent")],
            ["Browser", t("Browser")],
          ]}
          set={(kind) => set({ kind })}
        />
      </Row>
      <Row label={t("Name")}>
        <TextField value={item.name} set={(name) => set({ name })} />
      </Row>
    </>
  );
  if (item.kind === "Browser") {
    return (
      <Group title={t("Launch")}>
        {kind}
        <Row label={t("Homepage URL")}>
          <TextField value={item.url} hint="https://duckduckgo.com" set={(url) => set({ url })} />
        </Row>
      </Group>
    );
  }
  return (
    <>
      <Group title={t("Launch")}>
        {kind}
        <Row label={t("Program")} desc={t("Blank runs your default shell.")}>
          <TextField value={item.program ?? ""} set={(program) => set({ program: orNull(program) })} />
        </Row>
        <Row label={t("Model")} desc={t("A value, and the flag that passes it.")}>
          <TextField value={item.model ?? ""} set={(model) => set({ model: orNull(model) })} />
          <TextField
            label={t("Model flag")}
            hint="--model"
            value={item.model_flag ?? ""}
            set={(flag) => set({ model_flag: orNull(flag) })}
          />
        </Row>
        <Row label={t("Effort")}>
          <TextField value={item.effort ?? ""} set={(effort) => set({ effort: orNull(effort) })} />
          <TextField
            label={t("Effort flag")}
            hint={t("Effort flag")}
            value={item.effort_flag ?? ""}
            set={(flag) => set({ effort_flag: orNull(flag) })}
          />
        </Row>
        <Row label={t("Extra arguments")} desc={t("Quotes group words.")}>
          <TextField value={args} set={(args) => edit({ kind: "preset", item }, { args })} />
        </Row>
      </Group>
      <Group title={t("System prompt")}>
        <Row label={t("Prompt")} desc={t("Instructions every session of this agent starts with.")} stacked>
          <TextArea
            rows={4}
            value={item.system_prompt ?? ""}
            set={(prompt) => set({ system_prompt: orNull(prompt) })}
          />
        </Row>
        <Row label={t("Delivered by")} desc={delivery} stacked>
          <Segments
            value={injection.mode}
            options={deliveries}
            set={(mode) => set({ injection: mode === "cli_flag" ? { mode, flag: "" } : { mode } })}
          />
        </Row>
        {injection.mode === "cli_flag" && (
          <Row label={t("Flag")}>
            <TextField
              hint="--append-system-prompt"
              value={injection.flag}
              set={(flag) => set({ injection: { mode: "cli_flag", flag } })}
            />
          </Row>
        )}
      </Group>
      <details>
        <summary class="cursor-pointer px-1 py-1 text-xs text-muted-foreground">
          <span class="font-semibold">{t("Advanced")}</span> ·{" "}
          {t("Environment, status markers, runner startup delay")}
        </summary>
        <Group>
          <Row
            label={t("Environment")}
            desc={t("One KEY=VALUE per line.")}
            warn={lost ? t("A line without a name and = is left out.") : null}
            stacked
          >
            <TextArea rows={3} code {...env} />
          </Row>
          <Markers
            label={t("Working markers")}
            desc={t("Text that means the agent is busy. Comma-separated; blank uses the built-in detection.")}
            markers={item.working_markers}
            set={(markers) => set({ working_markers: markers })}
          />
          <Markers
            label={t("Blocked markers")}
            desc={t("Text that means it is waiting on you. Comma-separated; blank uses the built-in detection.")}
            markers={item.blocked_markers}
            set={(markers) => set({ blocked_markers: markers })}
          />
          <Row
            label={t("Runner startup delay")}
            desc={t(
              "Milliseconds to wait after the first output before a runner types. 0 waits for the output to go quiet.",
            )}
          >
            <NumberField
              value={item.startup_delay_ms || null}
              hint="0"
              most={600_000}
              set={(delay) => set({ startup_delay_ms: delay ?? 0 })}
            />
          </Row>
          <Row
            label={t("Forward agent editing shortcuts")}
            desc={t(
              "For panes on a Mac: sends Cmd+A as Shift+F1 and Cmd+C as Ctrl+Insert. Turn on only for a compatible agent.",
            )}
          >
            <Switch
              on={item.forward_macos_agent_edit_keys}
              set={(on) => set({ forward_macos_agent_edit_keys: on })}
            />
          </Row>
        </Group>
      </details>
    </>
  );
}

export function RunnerForm({ item }: { item: ItemOf<"runner"> }) {
  const set = changer("runner", item);
  return (
    <Group>
      <Row label={t("Name")}>
        <TextField value={item.name} set={(name) => set({ name })} />
      </Row>
      <Row label={t("Agent")}>
        <Select
          value={item.preset_id}
          options={presetOptions()}
          none={t("Current/default")}
          set={(preset) => set({ preset_id: preset })}
        />
      </Row>
      <Row label={t("Open in")} desc={t("Where the task's agent opens relative to the focused pane.")}>
        <Segments
          value={item.placement}
          options={[
            ["tab", t("New tab")],
            ["left_pane", t("Left pane")],
            ["right_pane", t("Right pane")],
          ]}
          set={(placement) => set({ placement })}
        />
      </Row>
      <AutoMode presses={item.auto_mode_presses} set={(presses) => set({ auto_mode_presses: presses })} />
      <Row
        label={t("Require input")}
        desc={t("Ask for run-time details and require text before launching.")}
      >
        <Switch on={item.require_input} set={(require_input) => set({ require_input })} />
      </Row>
      <Row
        label={t("Prompt")}
        desc={t("{input} is replaced with what you type when you run it.", { input: "{{input}}" })}
        stacked
      >
        <TextArea rows={8} value={item.prompt} set={(prompt) => set({ prompt })} />
      </Row>
    </Group>
  );
}

export function SnippetForm({ item }: { item: ItemOf<"snippet"> }) {
  const set = changer("snippet", item);
  return (
    <Group>
      <Row label={t("Name")}>
        <TextField value={item.name} set={(name) => set({ name })} />
      </Row>
      <Row label={t("Text")} desc={t("Typed into the focused pane.")} stacked>
        <TextArea rows={8} value={item.text} set={(text) => set({ text })} />
      </Row>
      <Row label={t("Press Enter after typing")} desc={t("Runs it, rather than leaving it at the prompt.")}>
        <Switch on={item.submit} set={(submit) => set({ submit })} />
      </Row>
    </Group>
  );
}

const twoDigits = (value: number): string => String(value).padStart(2, "0");

/** When a loop runs, in words. */
export function scheduleText(schedule: LoopSchedule): string {
  switch (schedule.kind) {
    case "every_minutes":
      return schedule.minutes === 1 ? t("Every minute") : t("Every {n} minutes", { n: String(schedule.minutes) });
    case "every_hours":
      return schedule.hours === 1 ? t("Every hour") : t("Every {n} hours", { n: String(schedule.hours) });
    case "daily_at":
      return t("Daily at {time}", { time: `${twoDigits(schedule.hour)}:${twoDigits(schedule.minute)}` });
  }
}

/** A time of day, as `<input type="time">` has it. */
export function TimeField(props: { hour: number; minute: number; set(hour: number, minute: number): void }) {
  return (
    <input
      type="time"
      aria-label={t("At")}
      class="rounded border border-border bg-background px-2 py-1.5 pointer-coarse:text-base"
      value={`${twoDigits(props.hour)}:${twoDigits(props.minute)}`}
      onInput={({ currentTarget }) => {
        const [hour, minute] = currentTarget.value.split(":").map(Number);
        if (hour !== undefined && minute !== undefined && currentTarget.value) props.set(hour, minute);
      }}
    />
  );
}

export function LoopForm({ item, saved }: { item: ItemOf<"loop">; saved: ItemOf<"loop"> | null }) {
  const set = changer("loop", item);
  const { schedule } = item;
  const kinds: [LoopSchedule["kind"], string][] = [
    ["every_minutes", t("Minutes")],
    ["every_hours", t("Hours")],
    ["daily_at", t("Daily")],
  ];
  const start: Record<LoopSchedule["kind"], LoopSchedule> = {
    every_minutes: { kind: "every_minutes", minutes: 30 },
    every_hours: { kind: "every_hours", hours: 1 },
    daily_at: { kind: "daily_at", hour: 9, minute: 0 },
  };
  return (
    <>
      <Group>
        <Row label={t("Name")}>
          <TextField value={item.name} set={(name) => set({ name })} />
        </Row>
        <Row label={t("Enabled")}>
          <Switch on={item.enabled} set={(enabled) => set({ enabled })} />
        </Row>
        <Row label={t("Agent")}>
          <Select value={item.preset_id} options={presetOptions()} set={(preset) => set({ preset_id: preset })} />
        </Row>
        <Row label={t("Project")}>
          <Select
            value={item.project_id}
            options={(projects.value ?? []).map(({ id, name }) => [id, name])}
            missing={t("In another workspace")}
            set={(project) => project && set({ project_id: project })}
          />
        </Row>
      </Group>
      <Group title={t("Schedule")}>
        <Row label={t("Repeat")}>
          <Segments
            value={schedule.kind}
            options={kinds}
            set={(kind) => set({ schedule: saved?.schedule.kind === kind ? saved.schedule : start[kind] })}
          />
        </Row>
        {schedule.kind === "daily_at" ? (
          <Row label={t("At")} desc={t("In the time zone of the computer muxel runs on.")}>
            <TimeField
              hour={schedule.hour}
              minute={schedule.minute}
              set={(hour, minute) => set({ schedule: { kind: "daily_at", hour, minute } })}
            />
          </Row>
        ) : (
          <Row label={t("Every")}>
            <NumberField
              value={schedule.kind === "every_minutes" ? schedule.minutes : schedule.hours}
              most={100_000}
              set={(every) =>
                set({
                  schedule:
                    schedule.kind === "every_minutes"
                      ? { kind: "every_minutes", minutes: every ?? 1 }
                      : { kind: "every_hours", hours: every ?? 1 },
                })
              }
            />
            <span class="text-muted-foreground">
              {schedule.kind === "every_minutes" ? t("minutes") : t("hours")}
            </span>
          </Row>
        )}
      </Group>
      <Group title={t("Each run")}>
        <Row label={t("Prompt")} stacked>
          <TextArea
            rows={8}
            hint={t("Prompt to run each time")}
            value={item.prompt}
            set={(prompt) => set({ prompt })}
          />
        </Row>
        <AutoMode presses={item.auto_mode_presses} set={(presses) => set({ auto_mode_presses: presses })} />
        <Row label={t("Exit the agent after each run")} desc={t("Closes the pane once it finishes.")}>
          <Switch on={item.post_run === "exit"} set={(on) => set({ post_run: on ? "exit" : "leave" })} />
        </Row>
      </Group>
    </>
  );
}

const authentication = (): [SshAuth, string][] => [
  ["Agent", "ssh-agent"],
  ["Key", t("Key file")],
  ["Password", t("Password")],
];

/** How to sign in: the same for a host by itself and for an identity. */
function Login(props: {
  item: SavedItem & { kind: "host" | "identity" };
  user: string;
  auth: SshAuth;
  file: string | null;
  set(change: { user?: string; auth?: SshAuth; identity_file?: string | null }): void;
}) {
  const { item, user, auth, file, set } = props;
  const { id } = item.item;
  const known = useLook(auth === "Password" ? { about: "password", of: { kind: item.kind, id } } : null);
  return (
    <>
      <Row label={t("User")}>
        <TextField value={user} hint={t("login user (optional)")} set={(user) => set({ user })} />
      </Row>
      <Row label={t("Authentication")}>
        <Segments value={auth} options={authentication()} set={(auth) => set({ auth })} />
      </Row>
      {auth === "Key" && (
        <Row label={t("Identity file")} desc={t("On the computer muxel runs on.")}>
          <TextField
            value={file ?? ""}
            hint="~/.ssh/id_ed25519"
            set={(file) => set({ identity_file: orNull(file) })}
          />
        </Row>
      )}
      {auth === "Password" && (
        <Row
          label={t("Password")}
          desc={
            known.told?.saved
              ? t("A password is saved in the OS keychain. Type a new one to replace it.")
              : t("Stored securely in the OS keychain — never in muxel's config.")
          }
        >
          <TextField
            secret
            value={drafts.value[id]?.password ?? ""}
            hint={known.told?.saved ? "••••••••" : undefined}
            set={(password) => edit(item, { password })}
          />
        </Row>
      )}
    </>
  );
}

export function HostForm({ item }: { item: ItemOf<"host"> }) {
  const set = changer("host", item);
  const extra = useTyped(item.extra_options, showLines, readLines, (extra_options) => set({ extra_options }));
  const identities = content.value?.identities ?? [];
  const identity = identities.find(({ id }) => id === item.identity_id);
  let credentials: ComponentChildren;
  if (identity) {
    credentials = t("User, authentication & key/password come from the “{name}” identity.", { name: identity.name });
  } else if (item.identity_id) {
    credentials = t(
      "The selected identity no longer exists — this host falls back to ssh-agent until you pick another or switch to Inline.",
    );
  }
  const windows = item.os === "Windows";
  return (
    <>
      <Group title={t("Connection")}>
        <Row label={t("Name")}>
          <TextField value={item.name} set={(name) => set({ name })} />
        </Row>
        <Row label={t("Host")} desc={t("Or a ~/.ssh/config alias.")}>
          <TextField value={item.hostname} hint="host.example.com" set={(hostname) => set({ hostname })} />
        </Row>
        <Row label={t("Port")}>
          <NumberField value={item.port} hint="22" most={65535} set={(port) => set({ port: port || null })} />
        </Row>
        <Row label={t("Credentials")} desc={credentials}>
          <Select
            value={item.identity_id}
            options={identities.map(({ id, name }) => [id, name])}
            none={t("Inline")}
            set={(identity) => set({ identity_id: identity })}
          />
        </Row>
        {!item.identity_id && (
          <Login
            item={{ kind: "host", item }}
            user={item.user}
            auth={item.auth}
            file={item.identity_file}
            set={set}
          />
        )}
      </Group>
      <Group title={t("Remote system")}>
        <Row label={t("Operating system")}>
          <Segments
            value={item.os}
            options={[
              ["Unix", t("Linux / macOS")],
              ["Windows", "Windows"],
            ]}
            set={(os) => set({ os })}
          />
        </Row>
        {windows ? (
          <Row
            label={t("Pane shell")}
            desc={t(
              "Windows has no tmux, so a pane here lasts as long as its SSH connection. On reconnect muxel relaunches the pane and the agent resumes its saved conversation.",
            )}
          >
            <Segments
              value={item.windows_shell}
              options={[
                ["PowerShell", "PowerShell"],
                ["Pwsh", "pwsh"],
                ["Cmd", "cmd"],
              ]}
              set={(windows_shell) => set({ windows_shell })}
            />
          </Row>
        ) : (
          <Row
            label={t("Persistent tmux session")}
            desc={t("Remote panes run in tmux, so they survive a disconnect.")}
          >
            <Switch on={item.default_use_tmux} set={(on) => set({ default_use_tmux: on })} />
          </Row>
        )}
      </Group>
      <Group title={t("SSH options")}>
        <Row label={t("Jump host")} desc={t("ProxyJump. Optional.")}>
          <TextField value={item.jump_host ?? ""} set={(jump) => set({ jump_host: orNull(jump) })} />
        </Row>
        <Row label={t("Forward the ssh-agent")} desc="-A">
          <Switch on={item.forward_agent} set={(on) => set({ forward_agent: on })} />
        </Row>
        <Row label={t("Compression")} desc={t("-C. Helps on slow or high-latency links.")}>
          <Switch on={item.compression} set={(on) => set({ compression: on })} />
        </Row>
        <Row label="StrictHostKeyChecking" desc={t("Blank uses accept-new.")}>
          <TextField value={item.strict_host_key} hint="accept-new" set={(strict_host_key) => set({ strict_host_key })} />
        </Row>
        <Row label={t("Keepalive")} desc={t("ServerAliveInterval, in seconds. Blank uses 20; 0 turns it off.")}>
          <NumberField
            value={item.keepalive_secs}
            hint="20"
            most={86_400}
            set={(keepalive_secs) => set({ keepalive_secs })}
          />
        </Row>
        <Row label={t("Extra ssh -o options")} desc={t("One per line.")} stacked>
          <TextArea rows={2} code {...extra} />
        </Row>
      </Group>
    </>
  );
}

/** Signs in to a saved host once, with the password that is typed if there is one. */
export function TestHost({ host, password }: { host: string; password: string }) {
  const [said, setSaid] = useState<{ ok: boolean | null; text: string } | null>(null);
  const test = async (): Promise<void> => {
    setSaid({ ok: null, text: t("Connecting…") });
    try {
      await look({ about: "testHost", host, password: password || null });
      setSaid({ ok: true, text: t("Connected") });
    } catch (error) {
      setSaid({ ok: false, text: error instanceof Error ? error.message : String(error) });
    }
  };
  const color = said?.ok === null ? "text-muted-foreground" : said?.ok ? "text-success" : "text-danger";
  return (
    <>
      <button
        type="button"
        disabled={said?.ok === null}
        class="flex-none rounded border border-border px-2.5 py-1 text-xs enabled:hover:bg-muted disabled:opacity-50 pointer-coarse:py-2.5"
        onClick={() => void test()}
      >
        {t("Test connection")}
      </button>
      {said && (
        <p class={`order-last w-full text-xs whitespace-pre-wrap ${color}`} role="status">
          {said.text}
        </p>
      )}
    </>
  );
}

export function IdentityForm({ item }: { item: ItemOf<"identity"> }) {
  const set = changer("identity", item);
  return (
    <Group>
      <Row label={t("Name")}>
        <TextField value={item.name} set={(name) => set({ name })} />
      </Row>
      <Login
        item={{ kind: "identity", item }}
        user={item.user}
        auth={item.auth}
        file={item.identity_file}
        set={set}
      />
    </Group>
  );
}
