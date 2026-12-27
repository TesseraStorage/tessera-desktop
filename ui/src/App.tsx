import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { FolderSync, HardDrive, LogOut, Settings as SettingsIcon, Trash2, UserRound, X } from "lucide-react";
import { account, invoke, loadSettings, sessionState } from "./api";
import { FolderTree } from "./components/FolderTree";
import { Lockup } from "./components/Lockup";
import { Overlay } from "./components/Overlay";
import { AccountScreen, mergeAccount, type OptimizeUi } from "./screens/Account";
import { AuthScreen } from "./screens/Auth";
import { DriveScreen } from "./screens/Drive";
import { FilesScreen } from "./screens/Files";
import { SettingsScreen } from "./screens/Settings";
import { SyncScreen } from "./screens/Sync";
import { TrashScreen } from "./screens/Trash";
import { shown } from "./plain";
import type { Account, Phase, Settings } from "./types";
import { APP_VERSION } from "./version";

type View = "files" | "drive" | "sync" | "trash" | "account" | "settings";

export function Notice({ text, onDismiss }: { text: string; onDismiss: () => void }) {
  const [bottom, setBottom] = useState(16);
  useLayoutEffect(() => {
    const watched: Element[] = [];
    const holder: { resize: ResizeObserver | null } = { resize: null };
    const place = () => {
      const nodes = [".queue", ".selection-bar"]
        .map((selector) => document.querySelector(selector))
        .filter((node): node is Element => node !== null);
      let next = 16;
      for (const node of nodes) {
        const above = window.innerHeight - node.getBoundingClientRect().top + 8;
        if (above > next) next = above;
      }
      setBottom(Math.min(next, Math.max(16, window.innerHeight - 56)));
      const same = nodes.length === watched.length && nodes.every((node, index) => node === watched[index]);
      if (!same) {
        watched.splice(0, watched.length, ...nodes);
        holder.resize?.disconnect();
        for (const node of nodes) holder.resize?.observe(node);
      }
    };
    holder.resize = new ResizeObserver(place);
    place();
    const mutations = new MutationObserver(place);
    mutations.observe(document.body, { childList: true, subtree: true });
    window.addEventListener("resize", place);
    return () => {
      mutations.disconnect();
      holder.resize?.disconnect();
      window.removeEventListener("resize", place);
    };
  }, [text]);
  return (
    <div className="toast" role="status" style={{ bottom }}>
      <span>{text}</span>
      <button className="icon-btn" aria-label="Dismiss" onClick={onDismiss}><X size={14} /></button>
    </div>
  );
}

export function App() {
  const [phase, setPhase] = useState<Phase | null>(null);
  const [view, setView] = useState<View>("files");
  const [acct, setAcct] = useState<Account | null>(null);
  const [settings, setSettings] = useState<Settings>({ theme: "system", thumbnails: "remote", parallel: 3, details: true, keep_running: false, start_at_login: false });
  const [notice, setNotice] = useState<string | null>(null);
  const [version, setVersion] = useState(APP_VERSION);
  const [updates, setUpdates] = useState(false);
  const [offer, setOffer] = useState<{ current: string; latest: string } | null>(null);
  const dismissedUpdate = useRef(false);
  const nameSave = useRef(0);
  const signedInNow = useRef("");
  const accountBilling = useRef("");
  const [optimize, setOptimize] = useState<OptimizeUi>({
    preview: null,
    checking: false,
    running: false,
    error: null,
    doneMessage: null,
  });
  const [accountError, setAccountError] = useState<string | null>(null);
  const [confirmSignOut, setConfirmSignOut] = useState(false);
  const onOptimize = useCallback((next: OptimizeUi) => setOptimize(next), []);

  const refreshAccount = useCallback(async () => {
    const started = nameSave.current;
    try {
      const next = await account();
      setAccountError(null);
      let shownAccount = next;
      setAcct((current) => {
        const signedIn = signedInNow.current;
        if (!signedIn) return current;
        if (next.billing_id && next.billing_id !== signedIn) return current;
        shownAccount = mergeAccount(current, next, nameSave.current !== started);
        return shownAccount;
      });
      return shownAccount;
    } catch (err) {
      const text = shown(err);
      setAccountError(text);
      setNotice(text);
      return null;
    }
  }, []);

  useEffect(() => {
    void invoke<{ version: string; updates: boolean }>("app_info")
      .then(async (info) => {
        setVersion(info.version);
        setUpdates(info.updates);
        if (!info.updates || dismissedUpdate.current) return;
        const result = await invoke<{ enabled: boolean; current: string; latest: string; available: boolean }>("check_update");
        if (!dismissedUpdate.current && result.enabled && result.available) {
          setOffer({ current: result.current, latest: result.latest });
        }
      })
      .catch(() => undefined);
  }, []);

  async function lookForUpdate() {
    try {
      const result = await invoke<{ enabled: boolean; current: string; latest: string; available: boolean }>("check_update");
      if (!result.enabled) return;
      if (result.available) {
        dismissedUpdate.current = false;
        setOffer({ current: result.current, latest: result.latest });
      }
      else setNotice("You're up to date.");
    } catch (err) {
      setNotice(shown(err));
    }
  }

  useEffect(() => {
    sessionState()
      .then(setPhase)
      .catch(() =>
        setPhase({
          kind: "signed_out",
          notice: "The saved sign-in could not be read. Sign in again.",
        }),
      );
    loadSettings().then(setSettings).catch(() => undefined);
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = settings.theme;
  }, [settings.theme]);

  const signedInId = phase?.kind === "signed_in" ? phase.account_id : "";
  signedInNow.current = signedInId;
  accountBilling.current = acct?.billing_id ?? "";
  useEffect(() => {
    nameSave.current = 0;
    setAcct((current) => {
      if (!signedInId) return null;
      if (current?.billing_id && current.billing_id !== signedInId) return null;
      return current;
    });
    setOptimize({
      preview: null,
      checking: false,
      running: false,
      error: null,
      doneMessage: null,
    });
    setAccountError(null);
  }, [signedInId]);

  useEffect(() => {
    if (phase?.kind === "signed_in") {
      if (phase.notice) setNotice(phase.notice);
      void refreshAccount();
    }
  }, [phase, refreshAccount]);

  useEffect(() => {
    if (phase?.kind !== "signed_in") return;
    const onFocus = () => {
      void refreshAccount();
    };
    window.addEventListener("focus", onFocus);
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    if (import.meta.env.VITE_E2E !== "1") {
      void import("@tauri-apps/api/window")
        .then(({ getCurrentWindow }) => getCurrentWindow().onFocusChanged(({ payload }) => {
          if (payload) void refreshAccount();
        }))
        .then((stop) => {
          if (cancelled) stop();
          else unlisten = stop;
        })
        .catch(() => undefined);
    }
    return () => {
      cancelled = true;
      window.removeEventListener("focus", onFocus);
      unlisten?.();
    };
  }, [phase, refreshAccount]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(null), 4200);
    return () => window.clearTimeout(timer);
  }, [notice]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key === ",") {
        event.preventDefault();
        setView("settings");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  useEffect(() => {
    if (import.meta.env.VITE_E2E === "1") return;
    let stop: (() => void) | undefined;
    let cancelled = false;
    void import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen<string>("menu-action", (event) => {
          const action = event.payload;
          if (action === "settings") setView("settings");
          else if (action === "sign-out") setConfirmSignOut(true);
          else window.dispatchEvent(new CustomEvent("tessera-menu", { detail: action }));
        }),
      )
      .then((unlisten) => {
        if (cancelled) unlisten();
        else stop = unlisten;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      stop?.();
    };
  }, []);

  if (!phase) return <div className="frame"><main className="auth"><p className="lede" role="status">Connecting to Tessera…</p></main></div>;
  if (phase.kind !== "signed_in") {
    const notice = phase.kind === "signed_out" ? phase.notice : undefined;
    return <div className="frame"><AuthScreen onSignedIn={setPhase} notice={notice} /></div>;
  }

  return (
    <div className="frame">
    <div className="shell">
      <nav className="nav">
        <Lockup />
        <FolderTree view={view} onView={setView} />
        <div className="nav-rest">
          <button className="nav-item" aria-current={view === "drive" ? "page" : undefined} onClick={() => setView("drive")}><HardDrive size={16} /> Drive</button>
          <button className="nav-item" aria-current={view === "sync" ? "page" : undefined} onClick={() => setView("sync")}><FolderSync size={16} /> Sync</button>
          <button className="nav-item" aria-current={view === "trash" ? "page" : undefined} onClick={() => setView("trash")}><Trash2 size={16} /> Trash</button>
          <button className="nav-item" aria-current={view === "account" ? "page" : undefined} onClick={() => setView("account")}><UserRound size={16} /> Account</button>
        </div>
        <div className="nav-foot">
          <button className="nav-item" aria-current={view === "settings" ? "page" : undefined} onClick={() => setView("settings")}><SettingsIcon size={16} /> Settings</button>
          <button className="nav-item" onClick={() => setConfirmSignOut(true)}><LogOut size={16} /> Sign out</button>
        </div>
      </nav>
      <main className="main">
        {view === "files" && (
          <FilesScreen
            account={acct}
            settings={settings}
            onSettings={async (next) => setSettings(await invoke("settings_set", { settings: next }))}
            onNotice={setNotice}
            onAccountRefresh={refreshAccount}
          />
        )}
        {view === "drive" && <DriveScreen account={acct} onNotice={setNotice} />}
        {view === "sync" && <SyncScreen account={acct} onNotice={setNotice} />}
        {view === "trash" && <TrashScreen onNotice={setNotice} />}
        {view === "account" && !acct && !accountError && <p className="lede" role="status">Loading your account…</p>}
        {view === "account" && !acct && accountError && (
          <div className="content">
            <h1>Account</h1>
            <p className="error" role="alert">{accountError}</p>
            <button className="btn primary" type="button" onClick={() => { setAccountError(null); void refreshAccount(); }}>
              Retry
            </button>
          </div>
        )}
        {view === "account" && acct && (
          <AccountScreen
            account={acct}
            version={version}
            updates={updates}
            onRefresh={refreshAccount}
            onCheckUpdates={() => void lookForUpdate()}
            onUsername={(name, billingId) => {
              if (accountBilling.current !== billingId) return;
              nameSave.current += 1;
              setAcct((current) =>
                current && current.billing_id === billingId ? { ...current, username: name } : current,
              );
            }}
            optimize={optimize}
            onOptimize={onOptimize}
          />
        )}
        {view === "settings" && (
          <SettingsScreen
            settings={settings}
            onChange={async (next) => setSettings(await invoke("settings_set", { settings: next }))}
          />
        )}
      </main>
    </div>
    {notice && <Notice text={notice} onDismiss={() => setNotice(null)} />}
    {confirmSignOut && (
      <Overlay labelledBy="sign-out-title" onClose={() => setConfirmSignOut(false)}>
        <div className="prompt">
          <h2 id="sign-out-title">Sign out</h2>
          <p className="lede">Sign out of Tessera on this computer?</p>
          <div className="actions">
            <button className="btn" type="button" autoFocus onClick={() => setConfirmSignOut(false)}>Cancel</button>
            <button
              className="btn danger"
              type="button"
              onClick={() => {
                setConfirmSignOut(false);
                void invoke<Phase>("logout").then(setPhase).catch((err) => setNotice(shown(err)));
              }}
            >
              Sign out
            </button>
          </div>
        </div>
      </Overlay>
    )}
    {offer && (
      <Overlay label="A newer version is available" onClose={() => { dismissedUpdate.current = true; setOffer(null); }}>
        <form className="prompt update-prompt" onSubmit={(event) => {
          event.preventDefault();
          void invoke("open_release").catch((err) => setNotice(shown(err)));
          setOffer(null);
        }}>
          <h2>A newer version is available</h2>
          <p className="lede">You have {offer.current}. The latest is {offer.latest}.</p>
          <div className="actions">
            <button className="btn primary" type="submit">See what's new</button>
            <button className="btn" type="button" onClick={() => { dismissedUpdate.current = true; setOffer(null); }}>Not now</button>
          </div>
        </form>
      </Overlay>
    )}
    </div>
  );
}
