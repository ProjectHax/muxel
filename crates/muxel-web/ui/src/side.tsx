import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";

const LEAST = 180;
const most = (): number => Math.max(LEAST, innerWidth * 0.45);

function remembered(key: string): number | null {
  try {
    return Number(localStorage.getItem(key)) || null;
  } catch {
    return null;
  }
}

/** A panel beside the panes, whose width is dragged at its inner edge and stays. */
export function Side(props: { name: string; at: "left" | "right"; usual: number; children: ComponentChildren }) {
  const { name, at, usual, children } = props;
  const key = `muxel-width-${name}`;
  const [width, setWidth] = useState(() => remembered(key) ?? usual);
  const set = (to: number): void => {
    const next = Math.round(Math.min(Math.max(to, LEAST), most()));
    setWidth(next);
    try {
      localStorage.setItem(key, String(next));
    } catch {
      // It has this width for as long as the page is open.
    }
  };
  const grab = (event: PointerEvent): void => {
    const edge = event.currentTarget as HTMLElement;
    const from = { x: event.clientX, width };
    edge.setPointerCapture(event.pointerId);
    document.body.classList.add("dragging");
    edge.onpointermove = ({ clientX }) => set(from.width + (at === "left" ? clientX - from.x : from.x - clientX));
    edge.onlostpointercapture = () => {
      edge.onpointermove = null;
      document.body.classList.remove("dragging");
    };
  };
  return (
    <div class="relative flex-none" style={{ width: `${Math.min(width, most())}px` }}>
      <div class={`h-full ${at === "left" ? "border-r" : "border-l"} border-border`}>{children}</div>
      <div
        role="separator"
        aria-orientation="vertical"
        class={`absolute inset-y-0 z-10 w-1.5 cursor-col-resize touch-none hover:bg-primary/60 ${at === "left" ? "-right-0.5" : "-left-0.5"}`}
        onPointerDown={grab}
        onDblClick={() => set(usual)}
      />
    </div>
  );
}
