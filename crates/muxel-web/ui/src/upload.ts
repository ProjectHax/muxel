// Files from this device to muxel's.

import { sending } from "./feed";
import { upload } from "./look";
import { report, touched } from "./session";

type To = Parameters<typeof upload>[0];

/** One after the other, so that they arrive in order. */
export async function sendFiles(to: To, files: Iterable<File>): Promise<void> {
  const all = [...files];
  sending.value = [...sending.value, ...all.map(({ name }) => name)];
  for (const file of all) {
    try {
      // A picture from the clipboard is always called the same.
      await upload(to, file.name || "image.png", file);
    } catch (error) {
      report(error);
    }
    const at = sending.value.indexOf(file.name);
    sending.value = sending.value.filter((_, index) => index !== at);
  }
  touched.value++;
}

export function pickFiles(to: To): void {
  const field = document.createElement("input");
  field.type = "file";
  field.multiple = true;
  field.onchange = () => void sendFiles(to, field.files ?? []);
  field.click();
}

/** Whether what is dragged over the page is files from outside it. */
export const hasFiles = (event: DragEvent): boolean => event.dataTransfer?.types.includes("Files") ?? false;
