// Markdown on the page. Everything shown is made here, from a list of what may be:
// nothing in a document gets into the page by itself.

import { LanguageDescription } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { classHighlighter, highlightCode } from "@lezer/highlight";
import { marked } from "marked";
import { type ComponentChildren, h } from "preact";
import { useEffect, useMemo, useState } from "preact/hooks";
import { headingId, targetOf } from "./links";
import { useFile } from "./look";
import { isLocal } from "./local";
import { openFile } from "./open";
import { openPage } from "./preview";

const plain = new Set(
  ("abbr b blockquote br caption cite code dd del details dfn div dl dt em figcaption figure h1 h2 h3 h4 h5 h6 hr i ins " +
    "kbd li mark ol p q s samp small span strike strong sub summary sup table tbody td tfoot th thead tr tt u ul var").split(" "),
);
/** These go with all that is in them. */
const dropped = new Set(["head", "iframe", "math", "noscript", "object", "script", "style", "svg", "template", "title"]);
const attributes = ["align", "colspan", "height", "open", "rowspan", "start", "title", "width"];

/** Where the document is. Without a folder only its links to the web lead anywhere. */
interface From {
  project: string;
  path: string | null;
}

export function Markdown({ text, from }: { text: string; from: From }) {
  const { project, path } = from;
  const shown = useMemo(() => {
    const html = marked.parse(text, { async: false, gfm: true });
    const { body } = new DOMParser().parseFromString(html, "text/html");
    return inside(body, { project, path });
  }, [text, project, path]);
  return <div class="markdown">{shown}</div>;
}

const inside = (node: Node, from: From): ComponentChildren[] =>
  [...node.childNodes].map((child, index) => copyOf(child, from, index));

function copyOf(node: Node, from: From, key: number): ComponentChildren {
  if (node.nodeType === Node.TEXT_NODE) return node.nodeValue;
  if (!(node instanceof Element) || dropped.has(node.localName)) return null;
  const tag = node.localName;
  if (tag === "a") {
    return (
      <Link key={key} href={node.getAttribute("href") ?? ""} title={node.getAttribute("title")} from={from}>
        {inside(node, from)}
      </Link>
    );
  }
  if (tag === "img") {
    const size = { width: node.getAttribute("width"), height: node.getAttribute("height") };
    return <Picture key={key} source={node.getAttribute("src") ?? ""} alt={node.getAttribute("alt") ?? ""} size={size} from={from} />;
  }
  if (tag === "pre") {
    const code = node.querySelector("code");
    const language = /(?:^|\s)language-(\S+)/.exec(code?.className ?? "")?.[1];
    return <CodeBlock key={key} text={(node.textContent ?? "").replace(/\n$/, "")} language={language ?? null} />;
  }
  if (tag === "input") {
    return <input key={key} type="checkbox" disabled checked={node.hasAttribute("checked")} class="mr-1 align-middle" />;
  }
  if (!plain.has(tag)) return inside(node, from);
  const given: Record<string, unknown> = { key };
  for (const name of attributes) if (node.hasAttribute(name)) given[name] = node.getAttribute(name);
  if (/^h[1-6]$/.test(tag)) given["data-heading"] = headingId(node.textContent ?? "");
  return h(tag, given, ...(tag === "br" || tag === "hr" ? [] : inside(node, from)));
}

function Link(props: { href: string; title: string | null; from: From; children: ComponentChildren }) {
  const { href, title, from, children } = props;
  const target = targetOf(href, from.path);
  if (!target) return <span title={href}>{children}</span>;
  if (target.kind === "web") {
    return (
      <a
        href={target.url}
        title={title ?? undefined}
        target="_blank"
        rel="noreferrer"
        onClick={(event) => {
          if (!isLocal(target.url)) return;
          event.preventDefault();
          openPage(target.url);
        }}
      >
        {children}
      </a>
    );
  }
  const go = (event: MouseEvent): void => {
    event.preventDefault();
    if (target.kind === "file") return openFile({ kind: "project", id: from.project }, target.path, target.line);
    const page = (event.currentTarget as Element).closest(".markdown");
    page?.querySelector(`[data-heading="${CSS.escape(target.id)}"]`)?.scrollIntoView();
  };
  return (
    <a href="#" title={title ?? href} onClick={go}>
      {children}
    </a>
  );
}

const types: Record<string, string> = {
  bmp: "image/bmp",
  gif: "image/gif",
  ico: "image/x-icon",
  jpeg: "image/jpeg",
  jpg: "image/jpeg",
  png: "image/png",
  svg: "image/svg+xml",
  webp: "image/webp",
};

/** What kind of picture a file is by its name, if it is one. */
export const pictureType = (path: string): string | null =>
  types[/\.([^./\\]+)$/.exec(path)?.[1]?.toLowerCase() ?? ""] ?? null;

/** A picture from the project. The page may fetch none from elsewhere: those are links. */
function Picture(props: {
  source: string;
  alt: string;
  size: { width: string | null; height: string | null };
  from: From;
}) {
  const { source, alt, size, from } = props;
  const target = targetOf(source, from.path);
  const type = target?.kind === "file" ? pictureType(target.path) : null;
  const file = target?.kind === "file" && type ? { project: from.project, path: target.path } : null;
  const { address } = useFile(file, type ?? "");
  if (address) return <img src={address} alt={alt} width={size.width ?? undefined} height={size.height ?? undefined} />;
  if (source.startsWith("data:image/")) return <img src={source} alt={alt} />;
  return <span title={source}>[{alt || source}]</span>;
}

function CodeBlock({ text, language }: { text: string; language: string | null }) {
  const [parts, setParts] = useState<{ of: string; all: [string, string][] } | null>(null);
  useEffect(() => {
    let over = false;
    const found = language && LanguageDescription.matchLanguageName(languages, language);
    if (!found) return;
    found.load().then(
      (support) => {
        const all: [string, string][] = [];
        highlightCode(
          text,
          support.language.parser.parse(text),
          classHighlighter,
          (part, classes) => all.push([part, classes]),
          () => all.push(["\n", ""]),
        );
        if (!over) setParts({ of: text, all });
      },
      () => {},
    );
    return () => {
      over = true;
    };
  }, [text, language]);
  return (
    <pre>
      <code>
        {parts?.of === text
          ? parts.all.map(([part, classes], index) => (classes ? <span key={index} class={classes}>{part}</span> : part))
          : text}
      </code>
    </pre>
  );
}
