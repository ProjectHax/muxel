import headless from "@xterm/headless";
import { expect, test } from "vitest";
import { answerNothing } from "../src/answers";

test("programs get no second answer from the page", async () => {
  const terminal = new headless.Terminal({ allowProposedApi: true });
  answerNothing(terminal);
  let said = "";
  terminal.onData((data) => (said += data));
  const questions = [
    "\x1b[c", "\x1b[>c", "\x1b[=c", "\x1b[5n", "\x1b[6n", "\x1b[?6n", "\x1b[?996n",
    "\x1b[14t", "\x1b[18t", "\x1b[>q", "\x1b[?u", "\x1b[4$p", "\x1b[?2026$p",
    "\x1b]4;1;?\x07", "\x1b]10;?\x07", "\x1b]11;?\x1b\\", "\x1b]12;?\x07", "\x1b]52;c;?\x07",
    "\x1bP$qm\x1b\\", "\x1bP+q544e\x1b\\", "\x1bZ", "\x05",
  ];
  await new Promise<void>((done) => terminal.write(questions.join(""), done));
  expect(JSON.stringify(said)).toBe('""');
  // None of them were drawn instead.
  expect(terminal.buffer.active.getLine(0)?.translateToString(true)).toBe("");
});
