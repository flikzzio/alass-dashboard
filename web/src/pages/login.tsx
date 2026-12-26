import { useState } from "react";
import { loadSession, send } from "../api";
import { Button, Notice } from "../ui";

export function Login() {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  async function submit(e: React.FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const form = new FormData(e.currentTarget);
    setBusy(true);
    try {
      await send("POST", "/login", { username: form.get("username"), password: form.get("password") });
      await loadSession();
    } catch (e) {
      setError((e as Error).message);
      setBusy(false);
    }
  }
  return (
    <main className="alone alone-small">
      <form className="card form" onSubmit={submit}>
        <h1>Sign in</h1>
        {error && <Notice kind="error">{error}</Notice>}
        <label className="field">Name<input name="username" autoComplete="username" autoCapitalize="none" required autoFocus /></label>
        <label className="field">Password<input name="password" type="password" autoComplete="current-password" required /></label>
        <Button type="submit" look="main" disabled={busy}>Sign in</Button>
      </form>
    </main>
  );
}
