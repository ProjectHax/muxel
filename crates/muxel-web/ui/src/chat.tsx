// Chats with a model, answered by its CLI where muxel runs.

import { batch, computed, signal } from "@preact/signals";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { ageOf } from "./days";
import { askFor, confirm } from "./dialogs";
import { newId } from "./drafts";
import { Select, TextField } from "./forms";
import { t } from "./i18n";
import { look, lookAgain, upload, useFile, useLook } from "./look";
import { Markdown } from "./markdown";
import { type Item, openMenu } from "./menu";
import { Icon, IconButton } from "./parts";
import type { Attachment, ChatCli, ChatEntry, ChatMessage, ChatModel, ChatNow, ChatPicks, Chats, Harness } from "./proto";
import { narrow } from "./screen";
import { connection, report, run, touched } from "./session";
import { hasFiles } from "./upload";
import { MicButton } from "./voice-buttons";

/** A file for the next message. */
interface Draft {
  id: string;
  file: File;
  /** The browser it was uploaded as: muxel forgets those of one that left. */
  by: string | null;
}

/** The chat in front, `null` for a new one. */
const current = signal<string | null>(null);
/** On a phone the list and a chat take turns. */
const reading = signal(false);
/** What is chosen to answer, once something is. */
const chosen = signal<ChatPicks | null>(null);
const typed = signal("");
const files = signal<Draft[]>([]);
const wrong = signal<string | null>(null);

const levels: Record<string, () => string> = {
  none: () => t("Off"),
  off: () => t("Off"),
  minimal: () => t("Minimal"),
  low: () => t("Low"),
  medium: () => t("Medium"),
  high: () => t("High"),
  xhigh: () => t("Extra high"),
  max: () => t("Max"),
};
const levelOf = (effort: string): string => levels[effort]?.() ?? effort;

const reason = (error: unknown): string => (error instanceof Error ? error.message : String(error));

function open(chat: string | null): void {
  batch(() => {
    // A new chat goes on with what is chosen now, but without looking things up.
    if (chat === null && chosen.value) chosen.value = { ...chosen.value, web: false };
    if (chat !== null && chat !== current.value) chosen.value = null;
    current.value = chat;
    reading.value = true;
    wrong.value = null;
  });
}

/** While a reply is written, how often to look; and otherwise. */
const WRITING = 150;
const RESTING = 1500;

/** A chat as it changes. Only its last message does while a reply is written. */
function useChat(chat: string | null): { now: ChatNow | null; why: string | null } {
  const [seen, setSeen] = useState<{ of: string; now: ChatNow | null; why: string | null } | null>(null);
  const online = connection.value?.link.value === "open";
  useEffect(() => {
    if (!chat || !online) return;
    let over = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let now: ChatNow | null = null;
    let last: { from: number; tag: string | null } | null = null;
    const read = async (): Promise<void> => {
      let every = RESTING;
      if (document.visibilityState === "visible") {
        const from = now?.running ? Math.max(0, now.messages.length - 1) : 0;
        try {
          const answer = await lookAgain(
            { about: "chat", chat, from },
            last?.from === from ? last.tag : null,
          );
          if (over) return;
          if (answer) {
            last = { from, tag: answer.tag };
            const before = now?.messages.slice(0, answer.told.from) ?? [];
            // Something else was changed as well: the next look reads all of it.
            const whole = before.length === answer.told.from;
            now = whole ? { ...answer.told, messages: [...before, ...answer.told.messages] } : null;
            if (now) setSeen({ of: chat, now, why: null });
          }
          every = !now || now.running ? WRITING : RESTING;
        } catch (error) {
          if (over) return;
          setSeen({ of: chat, now, why: reason(error) });
        }
      }
      if (!over) timer = setTimeout(() => void read(), every);
    };
    void read();
    return () => {
      over = true;
      clearTimeout(timer);
    };
  }, [chat, online, touched.value]);
  return seen && seen.of === chat ? seen : { now: null, why: null };
}

export function ChatView() {
  const using = chosen.value?.harness ?? null;
  const { told } = useLook({ about: "chats", using }, 1500);
  const { now, why } = useChat(current.value);
  const picks = chosen.value ?? now?.picks ?? (current.value ? null : (told?.start ?? null));
  const cli = told?.clis.find(({ harness }) => harness === picks?.harness) ?? null;
  // The models of what answers are only listed when they are asked for.
  useEffect(() => {
    if (picks && !chosen.value) chosen.value = picks;
  }, [picks]);
  const list = <History all={told} />;
  const conversation = (
    <div class="flex h-full min-w-0 flex-1 flex-col">
      <header class="flex min-h-10 flex-none items-center gap-2 border-b border-border px-3">
        {narrow.value && (
          <IconButton
            icon="chevron-left.svg"
            label={t("Chats")}
            class="size-9"
            onClick={() => (reading.value = false)}
          />
        )}
        <h1 class="min-w-0 flex-1 truncate font-semibold">{now?.title || t("New chat")}</h1>
        {narrow.value && <IconButton icon="plus.svg" label={t("New chat")} class="size-9" onClick={() => open(null)} />}
      </header>
      {why && !now ? (
        <p class="flex-1 p-4 text-danger" role="alert">
          {why}
        </p>
      ) : (
        <Conversation key={current.value} chat={current.value} now={now} all={told} picks={picks} />
      )}
      {told && picks && cli && (
        <Composer all={told} cli={cli} picks={picks} running={now?.running ?? false} />
      )}
    </div>
  );
  return (
    <section
      class="flex h-full overflow-hidden rounded-md border border-border bg-background"
      aria-label={t("Chat")}
    >
      {narrow.value ? (reading.value ? conversation : list) : [list, conversation]}
    </section>
  );
}

function History({ all }: { all: Chats | null }) {
  const [wanted, setWanted] = useState("");
  const [found, setFound] = useState<ReadonlySet<string> | null>(null);
  useEffect(() => {
    const text = wanted.trim();
    if (!text) return setFound(null);
    let over = false;
    const timer = setTimeout(() => {
      look({ about: "findChats", text })
        .then(({ chats }) => over || setFound(new Set(chats)))
        .catch(report);
    }, 200);
    return () => {
      over = true;
      clearTimeout(timer);
    };
  }, [wanted]);
  const chats = (all?.chats ?? []).filter(({ id }) => !found || found.has(id));
  const icons = new Map((all?.clis ?? []).map(({ harness, icon }) => [harness, icon]));
  let last = "";
  return (
    <aside
      key="history"
      class={`flex h-full flex-none flex-col border-border bg-sidebar text-sidebar-foreground ${narrow.value ? "w-full" : "w-64 border-r"}`}
    >
      <div class="flex flex-none items-center gap-2 p-2">
        <TextField value={wanted} set={setWanted} hint={t("Search chats")} label={t("Search chats")} />
        <IconButton icon="plus.svg" label={t("New chat")} class="pointer-coarse:size-9" onClick={() => open(null)} />
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        {all?.listed && !chats.length && (
          <p class="p-1 text-muted-foreground">
            {found ? t("No chats match.") : t("Your chats will be listed here.")}
          </p>
        )}
        {chats.map((chat) => {
          const age = ageOf(chat.updated);
          const heading = age !== last;
          last = age;
          return (
            <div key={chat.id}>
              {heading && <h2 class="px-2 pt-2 pb-1 text-xs text-muted-foreground">{age}</h2>}
              <Row chat={chat} icon={icons.get(chat.harness)} />
            </div>
          );
        })}
      </div>
    </aside>
  );
}

function Row({ chat, icon }: { chat: ChatEntry; icon: string | undefined }) {
  const { id, title, running } = chat;
  const menu = (): Item[][] => [
    [
      {
        label: t("Rename"),
        icon: "pencil.svg",
        act: () =>
          askFor({
            title: t("Rename the chat"),
            value: title,
            go: t("Rename"),
            done: (to) => run({ name: "renameChat", chat: id, to }),
          }),
      },
      {
        label: t("Delete"),
        icon: "delete.svg",
        danger: true,
        act: () =>
          confirm({
            title: t("Delete this chat?"),
            text: t("Deletes muxel's copy. The CLI that answered may keep its own."),
            go: t("Delete"),
            done: () => {
              if (current.value === id) {
                open(null);
                reading.value = false;
              }
              run({ name: "deleteChat", chat: id });
            },
          }),
      },
    ],
  ];
  const shown = title || t("Untitled");
  return (
    <div
      class={`group flex items-center rounded ${current.value === id ? "bg-sidebar-accent text-sidebar-accent-foreground" : "hover:bg-sidebar-accent/50"}`}
      onContextMenu={(event) => openMenu(event, menu(), shown)}
    >
      <button
        type="button"
        aria-current={current.value === id}
        class="flex min-w-0 flex-1 items-center gap-2 px-2 py-1.5 text-left pointer-coarse:py-3"
        onClick={() => open(id)}
      >
        {icon && <Icon name={icon} class="text-sm text-muted-foreground" />}
        <span class="min-w-0 flex-1 truncate">{shown}</span>
        {running && <span class="size-1.5 flex-none rounded-full bg-primary" title={t("Being answered")} />}
      </button>
      <IconButton
        icon="ellipsis-vertical.svg"
        label={t("Chat menu")}
        class="opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:size-9 pointer-coarse:opacity-100"
        onClick={(event) => openMenu(event, menu(), shown)}
      />
    </div>
  );
}

function Conversation(props: {
  chat: string | null;
  now: ChatNow | null;
  all: Chats | null;
  picks: ChatPicks | null;
}) {
  const { chat, now, all, picks } = props;
  const box = useRef<HTMLDivElement>(null);
  /** It stays at the end for as long as the user does. */
  const following = useRef(true);
  const messages = now?.messages ?? [];
  useLayoutEffect(() => {
    const area = box.current;
    if (area && following.current) area.scrollTop = area.scrollHeight;
  });
  useEffect(() => {
    // One that the user just wrote is always shown.
    if (messages.at(-1)?.outcome === "running" && box.current) {
      following.current = true;
      box.current.scrollTop = box.current.scrollHeight;
    }
  }, [messages.length]);
  if (!chat) {
    return (
      <div class="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 p-4 text-center text-muted-foreground">
        <Icon name="message-square.svg" class="text-3xl" />
        <p class="text-lg text-foreground">{t("Ask anything")}</p>
        <p class="max-w-md">
          {t("Chats can't see your files or run commands. Attach what a model should read.")}
        </p>
      </div>
    );
  }
  return (
    <div
      ref={box}
      class="min-h-0 flex-1 overflow-y-auto"
      onScroll={({ currentTarget }) => {
        const { scrollTop, scrollHeight, clientHeight } = currentTarget;
        following.current = scrollHeight - scrollTop - clientHeight < 40;
      }}
    >
      <div class="mx-auto max-w-3xl space-y-5 px-4 py-4">
        {messages.map((message, index) =>
          message.role === "user" ? (
            <Mine key={message.id} chat={chat} message={message} />
          ) : (
            <Reply
              key={message.id}
              message={message}
              now={now}
              clis={all?.clis ?? []}
              last={index === messages.length - 1}
              again={() => picks && run({ name: "retryChat", chat, picks })}
            />
          ),
        )}
      </div>
    </div>
  );
}

function Mine({ chat, message }: { chat: string; message: ChatMessage }) {
  return (
    <article class="group flex flex-col items-end gap-1">
      {message.attachments.length > 0 && (
        <div class="flex flex-wrap justify-end gap-1.5">
          {message.attachments.map((sent) => (
            <Sent key={sent.file} chat={chat} sent={sent} />
          ))}
        </div>
      )}
      {message.text && (
        <p class="max-w-[85%] rounded-lg bg-secondary px-3 py-2 break-words whitespace-pre-wrap">{message.text}</p>
      )}
      {message.text && <Copy text={message.text} />}
    </article>
  );
}

function Sent({ chat, sent }: { chat: string; sent: Attachment }) {
  const isImage = sent.kind === "image";
  // Only a picture is shown: whatever else it says it is, it is text.
  const type = isImage && /^image\/(png|jpeg|gif|webp)$/.test(sent.mime) ? sent.mime : null;
  const { address } = useFile(type ? { chat, path: sent.file } : null, type ?? "");
  if (address) {
    return (
      <a href={address} target="_blank" rel="noreferrer" title={sent.name}>
        <img src={address} alt={sent.name} class="max-h-40 max-w-60 rounded border border-border" />
      </a>
    );
  }
  return <Chip name={sent.name} image={isImage} />;
}

function Chip({ name, image, remove }: { name: string; image: boolean; remove?(): void }) {
  return (
    <span class="flex max-w-60 items-center gap-1.5 rounded border border-border bg-secondary px-2 py-1 text-xs">
      <Icon name={image ? "eye.svg" : "file.svg"} />
      <span class="min-w-0 truncate">{name}</span>
      {remove && <IconButton icon="close.svg" label={t("Remove")} class="size-5 pointer-coarse:size-8" onClick={remove} />}
    </span>
  );
}

/** Browsers let a page write to the clipboard over HTTPS, or on this computer. */
function Copy({ text }: { text: string }) {
  const [done, setDone] = useState(false);
  if (!navigator.clipboard) return null;
  return (
    <IconButton
      icon={done ? "check.svg" : "copy.svg"}
      label={t("Copy")}
      class="text-muted-foreground"
      onClick={() => {
        navigator.clipboard.writeText(text).then(() => {
          setDone(true);
          setTimeout(() => setDone(false), 1500);
        }, report);
      }}
    />
  );
}

function modelName(cli: ChatCli | undefined, model: string | null): string | null {
  if (!model) return cli?.models.find((one) => one.is_default)?.name ?? null;
  return cli?.models.find(({ id }) => id === model)?.name || model;
}

function Reply(props: {
  message: ChatMessage;
  now: ChatNow | null;
  clis: ChatCli[];
  last: boolean;
  again(): void;
}) {
  const { message, now, clis, last } = props;
  const { picks, text, thinking, lookups, outcome, error } = message;
  const [open, setOpen] = useState(false);
  const cli = clis.find(({ harness }) => harness === picks?.harness);
  const running = outcome === "running";
  const elsewhere = running && !now?.running;
  const by = [cli?.label, modelName(cli, picks?.model ?? null), picks?.effort && levelOf(picks.effort)];
  const dim = "text-xs text-muted-foreground";
  return (
    <article class="space-y-2" aria-busy={running}>
      <p class={`flex items-center gap-1.5 ${dim}`}>
        {cli && <Icon name={cli.icon} class="text-sm" />}
        {by.filter(Boolean).join(" · ")}
      </p>
      {thinking && (
        <div>
          <button
            type="button"
            aria-expanded={open}
            class={`flex items-center gap-1 rounded px-1 py-0.5 hover:bg-muted pointer-coarse:py-2 ${dim}`}
            onClick={() => setOpen(!open)}
          >
            <Icon name={open ? "chevron-down.svg" : "chevron-right.svg"} />
            {t("Thinking")}
          </button>
          {open && (
            <div class="mt-1 ml-2 border-l-2 border-border pl-3 text-muted-foreground">
              <Markdown text={thinking} from={nowhere} />
            </div>
          )}
        </div>
      )}
      {lookups.length > 0 && <p class={`break-words ${dim}`}>{t("Looked up: {what}", { what: lookups.join(" · ") })}</p>}
      {text && <Markdown text={text} from={nowhere} />}
      {running && !text && !elsewhere && <p class={dim}>{t("Waiting for the reply…")}</p>}
      {elsewhere && <p class={dim}>{t("Another muxel window is answering this.")}</p>}
      {running && last && now?.trouble && <p class={dim}>{now.trouble}</p>}
      {outcome === "stopped" && <p class={dim}>{t("Stopped.")}</p>}
      {outcome === "failed" && (
        <div class="space-y-1 rounded border border-danger p-2" role="alert">
          <p class="break-words whitespace-pre-wrap">{error}</p>
          {last && now?.signIn && (
            <p class="text-muted-foreground">
              {t("If {harness} isn't signed in, run \"{command}\" in a terminal pane, then try again.", {
                harness: cli?.label ?? "",
                command: now.signIn,
              })}
            </p>
          )}
        </div>
      )}
      {!running && (
        <div class="flex items-center gap-1">
          {text && <Copy text={text} />}
          {last && (
            <IconButton
              icon="rotate-ccw.svg"
              label={t("Answer again, with what is picked below")}
              class="text-muted-foreground"
              onClick={props.again}
            />
          )}
        </div>
      )}
    </article>
  );
}

/** A chat is in no project: only its links to the web lead anywhere. */
const nowhere = { project: "", path: null };

const effortsOf = (cli: ChatCli, model: ChatModel | undefined): string[] => model?.efforts ?? cli.efforts;

const modelOf = (cli: ChatCli, id: string | null): ChatModel | undefined =>
  cli.models.find((one) => (id === null ? one.is_default : one.id === id));

/** `picks` without what doesn't go together, as muxel has it too. */
function fitting(cli: ChatCli, picks: ChatPicks): ChatPicks {
  const efforts = effortsOf(cli, modelOf(cli, picks.model));
  const { effort } = picks;
  return { ...picks, effort: effort && efforts.includes(effort) ? effort : null, web: picks.web && cli.web };
}

const CUSTOM = "\0custom";
const uploading = computed(() => files.value.some(({ by }) => by === null));

async function attach(all: Iterable<File>): Promise<void> {
  wrong.value = null;
  for (const file of [...all]) {
    const draft: Draft = { id: newId(), file, by: null };
    files.value = [...files.value, draft];
    try {
      const by = connection.value?.browser.value ?? null;
      await upload({ chat: draft.id }, nameFor(file), file);
      files.value = files.value.map((one) => (one.id === draft.id ? { ...one, by } : one));
    } catch (error) {
      wrong.value = reason(error);
      files.value = files.value.filter(({ id }) => id !== draft.id);
    }
  }
}

/** A picture from the clipboard is always called the same. */
const nameFor = (file: File): string => file.name || t("Pasted image");

function pick(): void {
  const field = document.createElement("input");
  field.type = "file";
  field.multiple = true;
  field.onchange = () => void attach(field.files ?? []);
  field.click();
}

/** What was dictated goes after what is typed. */
const addWords = (words: string): void => void (typed.value = [typed.value.trimEnd(), words].filter(Boolean).join(" "));

function Composer(props: { all: Chats; cli: ChatCli; picks: ChatPicks; running: boolean }) {
  const { all, cli, picks, running } = props;
  const [sending, setSending] = useState(false);
  const chat = current.value;
  const model = modelOf(cli, picks.model);
  const efforts = effortsOf(cli, model);
  const images = cli.images && (model?.images ?? true);
  const ready = (typed.value.trim() !== "" || files.value.length > 0) && !uploading.value && !sending;
  const choose = (to: Partial<ChatPicks>): void => {
    const next = { ...picks, ...to };
    const now = all.clis.find(({ harness }) => harness === next.harness) ?? cli;
    chosen.value = fitting(now, next);
    wrong.value = null;
  };
  const send = async (): Promise<void> => {
    if (!ready || running) return;
    setSending(true);
    wrong.value = null;
    try {
      // The connection may have been a new one since.
      const by = connection.value?.browser.value ?? null;
      for (const one of files.value.filter((one) => one.by !== by)) {
        await upload({ chat: one.id }, nameFor(one.file), one.file);
      }
      const sent = await look({
        about: "sendChat",
        chat,
        picks,
        text: typed.value,
        files: files.value.map(({ id }) => id),
      });
      batch(() => {
        typed.value = "";
        files.value = [];
        if (current.value === chat) current.value = sent.chat;
      });
      touched.value++;
    } catch (error) {
      wrong.value = reason(error);
    }
    setSending(false);
  };
  const known = cli.models.filter(({ is_default }) => !is_default);
  const usual = cli.models.find(({ is_default }) => is_default);
  const options: [string, string][] = known.map(({ id, name }) => [id, name || id]);
  if (picks.model && !cli.models.some(({ id }) => id === picks.model)) options.unshift([picks.model, picks.model]);
  if (usual && picks.model === usual.id) options.unshift([usual.id, usual.name || usual.id]);
  options.push([CUSTOM, t("Custom model…")]);
  const warning = wrong.value ?? (all.unsaved && t("The chat couldn't be saved: {error}", { error: all.unsaved }));
  return (
    <div
      class="mx-auto w-full max-w-3xl flex-none space-y-2 px-3 pt-1 pb-3"
      onDragOver={(event) => hasFiles(event) && event.preventDefault()}
      onDrop={(event) => {
        if (!hasFiles(event)) return;
        event.preventDefault();
        void attach(event.dataTransfer?.files ?? []);
      }}
    >
      {warning && (
        <p class="break-words text-warning" role="alert">
          {warning}
        </p>
      )}
      <div class="space-y-1.5 rounded-lg border border-border bg-background p-2 focus-within:border-primary">
        {files.value.length > 0 && (
          <div class="flex flex-wrap gap-1">
            {files.value.map((one) => (
              <Chip
                key={one.id}
                name={one.by === null ? t("Sending {name}…", { name: nameFor(one.file) }) : nameFor(one.file)}
                image={one.file.type.startsWith("image/")}
                remove={() => {
                  files.value = files.value.filter(({ id }) => id !== one.id);
                  if (one.by !== null) run({ name: "dropChatFile", file: one.id });
                }}
              />
            ))}
          </div>
        )}
        <textarea
          class="block max-h-60 w-full resize-none bg-transparent px-1 outline-none [field-sizing:content] placeholder:text-muted-foreground/70 pointer-coarse:text-base"
          rows={2}
          aria-label={t("Message")}
          placeholder={t("Message")}
          value={typed.value}
          onInput={({ currentTarget }) => (typed.value = currentTarget.value)}
          onKeyDown={(event) => {
            // On a phone the key makes a new line, and the button sends.
            const coarse = matchMedia("(pointer: coarse)").matches;
            if (event.key !== "Enter" || event.shiftKey || event.isComposing || coarse) return;
            event.preventDefault();
            void send();
          }}
          onPaste={(event) => {
            const pasted = event.clipboardData?.files;
            if (!pasted?.length) return;
            event.preventDefault();
            void attach(pasted);
          }}
        />
        <div class="flex items-end gap-1.5">
          <div class="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
            <div class="w-28">
              <Select
                label={t("Which CLI answers")}
                value={picks.harness}
                options={all.clis.map(({ harness, label, installed }): [string, string] => [
                  harness,
                  installed ? label : t("{harness} (not installed)", { harness: label }),
                ])}
                set={(harness) =>
                  harness &&
                  harness !== picks.harness &&
                  choose({ harness: harness as Harness, model: null, effort: null })
                }
              />
            </div>
            <div class="w-44">
              <Select
                // What is shown goes back if a custom model isn't given after all.
                key={`${picks.harness} ${picks.model}`}
                label={t("Model")}
                value={picks.model}
                none={usual?.name ? t("Default ({model})", { model: usual.name }) : t("Default model")}
                options={options}
                set={(to) => {
                  if (to !== CUSTOM) return choose({ model: to });
                  chosen.value = { ...picks };
                  askFor({
                    title: t("Custom model"),
                    value: picks.model ?? "",
                    hint: t("Model name"),
                    go: t("Choose"),
                    done: (name) => choose({ model: name.trim() || null }),
                  });
                }}
              />
            </div>
            {efforts.length > 0 && (
              <div class="w-40" title={t("How much the model thinks before it answers")}>
                <Select
                  label={t("Thinking")}
                  value={picks.effort}
                  none={t("Thinking: default")}
                  options={efforts.map((one): [string, string] => [one, levelOf(one)])}
                  set={(effort) => choose({ effort })}
                />
              </div>
            )}
            <button
              type="button"
              aria-pressed={picks.web}
              disabled={!cli.web}
              title={picks.web ? t("Web search is on for this chat") : t("Let the model search the web in this chat")}
              class={`flex flex-none items-center gap-1 rounded border px-2 py-1.5 disabled:opacity-50 pointer-coarse:py-2 ${picks.web ? "border-primary text-primary" : "border-border enabled:hover:bg-muted"}`}
              onClick={() => choose({ web: !picks.web })}
            >
              <Icon name="globe.svg" />
              {t("Web")}
            </button>
            <IconButton
              icon="paperclip.svg"
              label={images ? t("Attach images or text files") : t("Attach text files")}
              class="pointer-coarse:size-9"
              onClick={pick}
            />
            <MicButton to={{ take: addWords }} class="pointer-coarse:size-9" />
            <IconButton
              icon="refresh.svg"
              label={cli.error ? t("The models couldn't be listed: {error}", { error: cli.error }) : t("List the models again")}
              class={`pointer-coarse:size-9 ${cli.error ? "text-warning" : "text-muted-foreground"} ${cli.loading ? "animate-spin" : ""}`}
              onClick={() => run({ name: "listChatModels", harness: picks.harness })}
            />
          </div>
          {running ? (
            <button
              type="button"
              class="grid size-8 flex-none place-items-center rounded bg-muted hover:opacity-90 pointer-coarse:size-10"
              title={t("Stop")}
              aria-label={t("Stop")}
              onClick={() => chat && run({ name: "stopChat", chat })}
            >
              <Icon name="circle-stop.svg" class="text-base" />
            </button>
          ) : (
            <button
              type="button"
              disabled={!ready}
              class="grid size-8 flex-none place-items-center rounded bg-primary text-primary-foreground enabled:hover:opacity-90 disabled:opacity-50 pointer-coarse:size-10"
              title={t("Send")}
              aria-label={t("Send")}
              onClick={() => void send()}
            >
              <Icon name="arrow-up.svg" class="text-base" />
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
