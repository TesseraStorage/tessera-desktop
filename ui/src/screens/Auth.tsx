import { useState, type FormEvent } from "react";
import { invoke } from "../api";
import { shown } from "../plain";
import { Lockup } from "../components/Lockup";
import type { Phase } from "../types";

export function AuthScreen({
  onSignedIn,
  notice,
}: {
  onSignedIn: (phase: Phase) => void;
  notice?: string;
}) {
  const [mode, setMode] = useState<"login" | "signup" | "confirm">("login");
  const [phrase, setPhrase] = useState("");
  const [name, setName] = useState("");
  const [words, setWords] = useState<string[]>([]);
  const [typed, setTyped] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [saved, setSaved] = useState(false);

  async function login(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onSignedIn(await invoke("login", { phrase }));
    } catch (err) {
      setError(shown(err));
    } finally {
      setBusy(false);
    }
  }

  async function startSignup() {
    setTyped("");
    setSaved(false);
    setBusy(true);
    setError(null);
    try {
      const phase = await invoke<Phase>("begin_signup");
      if (phase.kind === "confirming") {
        setWords(phase.words);
        setMode("confirm");
      }
    } catch (err) {
      setError(shown(err));
    } finally {
      setBusy(false);
    }
  }

  async function confirm(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onSignedIn(await invoke("confirm_signup", { typed, name }));
    } catch (err) {
      setError(shown(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <main className="auth">
      <section className="card">
        <Lockup />
        {mode === "login" && (
          <form onSubmit={login}>
            <h1>Sign in</h1>
            {notice && <p className="error">{notice}</p>}
            <p className="lede">Use the 12-word recovery phrase for your account.</p>
            {busy && <p className="lede" role="status">Connecting to Tessera…</p>}
            <label htmlFor="phrase">Recovery phrase</label>
            <textarea id="phrase" value={phrase} onChange={(e) => setPhrase(e.target.value)} autoComplete="off" spellCheck={false} />
            {error && <p className="error">{error}</p>}
            <div className="actions">
              <button className="btn primary" disabled={busy || phrase.trim().split(/\s+/).length < 12}>Sign in</button>
              <button type="button" className="btn" onClick={startSignup}>Create account</button>
            </div>
          </form>
        )}
        {mode === "signup" && (
          <form onSubmit={(e) => { e.preventDefault(); startSignup(); }}>
            <h1>Create an account</h1>
            <label htmlFor="name">Username (optional)</label>
            <input id="name" type="text" value={name} onChange={(e) => setName(e.target.value)} />
            <div className="actions">
              <button className="btn primary" disabled={busy}>Continue</button>
              <button type="button" className="btn" onClick={() => setMode("login")}>Back</button>
            </div>
          </form>
        )}
        {mode === "confirm" && (
          <form onSubmit={confirm}>
            <h1>Save your recovery phrase</h1>
            <p className="lede">Tessera cannot show this again. Write it down, then type it back to confirm.</p>
            <div className="words" role="list">
              {words.map((word, index) => (
                <div className="word" role="listitem" key={`${word}-${index}`}>
                  <span className="num">{index + 1}</span>
                  <span className="token">{word}</span>
                </div>
              ))}
            </div>
            <div className="actions">
              <button
                type="button"
                className="btn"
                onClick={() => {
                  void navigator.clipboard.writeText(words.join(" ")).then(() => {
                    setCopied(true);
                    window.setTimeout(() => setCopied(false), 1600);
                  });
                }}
              >
                {copied ? "Copied" : "Copy phrase"}
              </button>
            </div>
            <label className="check" htmlFor="saved">
              <input id="saved" type="checkbox" checked={saved} onChange={(e) => setSaved(e.target.checked)} />
              I’ve saved this phrase somewhere I can find it
            </label>
            <label htmlFor="name2">Username (optional)</label>
            <input id="name2" type="text" value={name} onChange={(e) => setName(e.target.value)} />
            {busy && <p className="lede" role="status">Connecting to Tessera…</p>}
            <label htmlFor="typed">Type the 12 words</label>
            <textarea id="typed" value={typed} onChange={(e) => setTyped(e.target.value)} autoComplete="off" spellCheck={false} />
            {error && <p className="error">{error}</p>}
            <div className="actions">
              <button className="btn primary" disabled={busy || !saved || typed.trim().split(/\s+/).length < 12}>Create account</button>
              <button type="button" className="btn" onClick={() => {
                setTyped("");
                setSaved(false);
                void invoke("cancel_signup").then(() => setMode("login")).catch((err) => setError(shown(err)));
              }}>Cancel</button>
            </div>
            <p className="legal">
              Creating an account agrees to the <a href="https://tessera.storage/legal/terms" target="_blank" rel="noreferrer">Terms</a> and <a href="https://tessera.storage/legal/privacy" target="_blank" rel="noreferrer">Privacy notice</a>.
            </p>
          </form>
        )}
        {mode === "login" && (
          <p className="legal">New here? Create an account to get a recovery phrase on this computer.</p>
        )}
      </section>
    </main>
  );
}
