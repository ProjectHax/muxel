import { useState } from "preact/hooks";
import { ask, keep } from "./ask";
import { t } from "./i18n";
import type { SignedIn } from "./proto";

export function SignIn({ done }: { done(): void }) {
  const [password, setPassword] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (event: Event): Promise<void> => {
    event.preventDefault();
    setBusy(true);
    setProblem(null);
    try {
      const answer = await ask("/api/sign-in", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ password }),
      });
      if (answer.ok) {
        keep((await answer.json()) as SignedIn);
        return done();
      }
      setProblem(reason(answer));
    } catch {
      setProblem(t("muxel can't be reached"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <main class="grid h-full place-items-center p-6">
      <form class="w-full max-w-72 space-y-4" onSubmit={submit}>
        <img src="/muxel.svg" alt="" class="mx-auto size-14" />
        <h1 class="text-center text-lg font-semibold">{t("Sign in to muxel")}</h1>
        {/* For password managers, which want to know whose password it is. */}
        <input type="text" name="username" value="muxel" autocomplete="username" hidden readOnly />
        <input
          type="password"
          name="password"
          autocomplete="current-password"
          autofocus
          required
          aria-label={t("Password")}
          placeholder={t("Password")}
          class="w-full rounded border border-border bg-secondary px-3 py-2 text-base"
          value={password}
          onInput={(event) => setPassword(event.currentTarget.value)}
        />
        {problem && (
          <p class="text-danger" role="alert">
            {problem}
          </p>
        )}
        <button
          type="submit"
          disabled={busy}
          class="w-full rounded bg-primary py-2 font-medium text-primary-foreground disabled:opacity-60"
        >
          {t("Sign in")}
        </button>
      </form>
    </main>
  );
}

function reason(answer: Response): string {
  if (answer.status === 401) return t("That password isn't right");
  if (answer.status === 429) {
    const seconds = answer.headers.get("Retry-After") ?? "60";
    return t("Too many wrong passwords. Try again in {seconds} seconds.").replace("{seconds}", seconds);
  }
  return t("muxel couldn't check the password");
}
