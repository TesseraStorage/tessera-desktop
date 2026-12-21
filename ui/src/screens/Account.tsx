import { useCallback, useEffect, useReducer, useRef } from "react";
import { Info, Loader2, Pencil } from "lucide-react";
import { invoke } from "../api";
import { ExplainRow } from "../components/Explain";
import { Overlay } from "../components/Overlay";
import { formatBytes, formatDaysLeft, formatDaysLeftNote, formatUsd } from "../format";
import { costLine, monthlyLine, savedLine, spaceLine } from "../optimizeCopy";
import type { Account, OptimizePreview } from "../types";
import { reduceUsernameEdit, usernameEdit, usernameSaveError } from "../username";
import { accountStatus, plainGateBanner } from "../words";

function mentionsGoodStanding(text: string): boolean {
  return text.toLowerCase().includes("good standing");
}

/** Dollars from a balance such as "$99.16" or "$0.00". Missing text is not above zero. */
export function balanceAboveZero(display: string): boolean {
  const amount = Number(display.replace(/[^0-9.-]/g, ""));
  return Number.isFinite(amount) && amount > 0;
}

/** The server can call a $0, blocked account "in good standing". Show that note only when it is true. */
export function showGoodStandingNote(account: Account): boolean {
  const text = account.standing?.trim() ?? "";
  return (
    mentionsGoodStanding(text) &&
    account.gate.can_upload &&
    !account.gate.top_up_required &&
    balanceAboveZero(account.balance_display)
  );
}

/** A later account read with no name keeps the name already on screen.
 * A read that started before a username save also keeps the name just saved. */
export function mergeAccount(previous: Account | null, next: Account, keepSaved = false): Account {
  const known = previous?.username?.trim() ?? "";
  const incoming = next.username?.trim() ?? "";
  const sameAccount = !previous?.billing_id || !next.billing_id || previous.billing_id === next.billing_id;
  if (keepSaved && known && sameAccount) return { ...next, username: known };
  if (incoming || !known || !sameAccount) return next;
  return { ...next, username: known };
}

export function uploadStatus(canUpload: boolean): string {
  return canUpload ? "Allowed" : "Paused, top up to continue";
}

export function downloadStatus(account: Account): string {
  if (!account.gate.can_download) return "Paused, top up to continue";
  if (!account.gate.can_upload && account.gate.top_up_required) return "One download left";
  return "Allowed";
}

export function timeLeftValue(balance: string, days: number | null | undefined): string {
  if (!balanceAboveZero(balance)) return "None";
  return formatDaysLeft(days);
}

function bytes(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value) || value < 0) return "—";
  return formatBytes(value);
}

function UsernameField({
  billingId,
  shown,
  draft,
  onSaved,
}: {
  billingId: string;
  shown: string;
  draft: string;
  onSaved: (name: string, billingId: string) => void;
}) {
  const [edit, dispatch] = useReducer(reduceUsernameEdit, undefined, usernameEdit);
  const field = useRef<HTMLInputElement>(null);
  const saving = useRef(false);

  useEffect(() => {
    if (edit.open) field.current?.focus();
  }, [edit.open]);

  async function save() {
    const next = reduceUsernameEdit(edit, { type: "save" });
    if (!next.saving || saving.current) {
      if (!next.saving) dispatch({ type: "save" });
      return;
    }
    saving.current = true;
    const savedFor = billingId;
    dispatch({ type: "save" });
    try {
      const saved = await invoke<string>("update_username", { name: edit.draft });
      onSaved(saved, savedFor);
      dispatch({ type: "saved" });
    } catch (err) {
      dispatch({ type: "failed", message: usernameSaveError(err) });
    } finally {
      saving.current = false;
    }
  }

  if (!edit.open) {
    return (
      <span className="name-read">
        <span>{shown}</span>
        <button type="button" className="icon-btn name-edit-btn" aria-label="Edit username" title="Edit username" onClick={() => dispatch({ type: "start", current: draft })}>
          <Pencil size={14} aria-hidden="true" />
        </button>
      </span>
    );
  }

  return (
    <form
      className="name-edit"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape" && !edit.saving) {
          event.preventDefault();
          dispatch({ type: "cancel" });
        }
      }}
    >
      <input
        ref={field}
        type="text"
        aria-label="Username"
        aria-invalid={edit.error ? true : undefined}
        maxLength={64}
        value={edit.draft}
        disabled={edit.saving}
        onChange={(event) => dispatch({ type: "type", value: event.target.value })}
      />
      <button className="btn primary" type="submit" disabled={edit.saving}>Save</button>
      <button className="btn" type="button" disabled={edit.saving} onClick={() => dispatch({ type: "cancel" })}>Cancel</button>
      {edit.error && <p className="error">{edit.error}</p>}
    </form>
  );
}

export type OptimizeUi = {
  preview: OptimizePreview | null;
  checking: boolean;
  running: boolean;
  error: string | null;
  doneMessage: string | null;
};

export function AccountScreen({
  account,
  version,
  updates,
  onRefresh,
  onCheckUpdates,
  onUsername,
  optimize,
  onOptimize,
}: {
  account: Account;
  version: string;
  updates: boolean;
  onRefresh: () => void;
  onCheckUpdates: () => void;
  onUsername: (name: string, billingId: string) => void;
  optimize: OptimizeUi;
  onOptimize: (next: OptimizeUi) => void;
}) {
  const daily = formatUsd(account.storage_daily_usd);
  const broke = !balanceAboveZero(account.balance_display);
  const banner = plainGateBanner(account.gate.summary, account.gate.can_upload, account.gate.can_download);
  const { preview, checking, running, error: optimizeError, doneMessage } = optimize;

  async function openOptimize() {
    if (checking || running) return;
    onOptimize({ ...optimize, error: null, doneMessage: null, checking: true });
    try {
      const next = await invoke<OptimizePreview>("optimize_preview");
      onOptimize({ preview: next, checking: false, running: false, error: null, doneMessage: null });
    } catch {
      onOptimize({
        preview: null,
        checking: false,
        running: false,
        error: "Couldn't check your stored files. Try again.",
        doneMessage: null,
      });
    }
  }

  async function confirmOptimize() {
    if (!preview?.can_confirm || running) return;
    onOptimize({ ...optimize, running: true, error: null });
    try {
      const next = await invoke<OptimizePreview>("optimize_run");
      onOptimize({
        preview: null,
        checking: false,
        running: false,
        error: null,
        doneMessage: next.message || "Storage is optimized. Your files now use less space.",
      });
      onRefresh();
    } catch (err) {
      const text = typeof err === "string" ? err : "Couldn't optimize storage. Your files were left as they are.";
      onOptimize({ ...optimize, preview, running: false, error: text });
    }
  }

  const closeOptimize = useCallback(() => {
    if (running) {
      void invoke("optimize_cancel");
      return;
    }
    onOptimize({ ...optimize, preview: null });
  }, [running, optimize, onOptimize]);

  return (
    <div className="content account">
      <h1>Account</h1>
      {account.standing && !mentionsGoodStanding(account.standing) && (
        <div className="banner" role="status"><p>{account.standing}</p></div>
      )}
      {banner && (
        <div className="banner" role="status">
          <p>{banner}</p>
          <button className="btn" type="button" onClick={() => void invoke("open_dashboard")}>Top up</button>
        </div>
      )}
      <div className="stat-grid">
        <section>
          <p className="stat-label">Balance</p>
          <strong>{account.balance_display}</strong>
        </section>
        <section>
          <p className="stat-label">Daily storage cost</p>
          <strong>{daily}</strong>
        </section>
        <section>
          <p className="stat-label">Time left</p>
          <strong className="stat-value">{timeLeftValue(account.balance_display, account.days_left)}</strong>
          <span>{broke ? "Top up to keep your files" : formatDaysLeftNote(account.days_left)}</span>
        </section>
      </div>
      <h2>Storage</h2>
      <dl>
        <ExplainRow label="Your files" button="About your files" text="The total size of your files.">
          {bytes(account.raw_bytes)}
        </ExplainRow>
        <ExplainRow
          label="Stored"
          button="About stored"
          text="The size you pay for. Files are counted in whole 40 MB blocks, and the daily charge uses this size."
        >
          {bytes(account.stored_bytes)}
        </ExplainRow>
        <ExplainRow
          label="On the network"
          button="About the network"
          text="Everything held across storage providers, including the copies that protect your files. This is about three times Stored, and the storage rate already covers it."
        >
          {bytes(account.network_bytes)}
        </ExplainRow>
      </dl>
      <div className="actions">
        <button className="btn" onClick={() => void openOptimize()} disabled={checking || running}>
          {checking ? <><Loader2 size={14} className="spin" /> Checking storage…</> : "Optimize storage"}
        </button>
      </div>
      {doneMessage && <p className="note" role="status">{doneMessage}</p>}
      {optimizeError && !preview && <p className="error" role="status">{optimizeError}</p>}
      <h2>Details</h2>
      <dl>
        <dt>{account.username ? "Username" : "Account ID"}</dt>
        <dd className="name-cell">
          <UsernameField
            key={account.billing_id || "account"}
            billingId={account.billing_id}
            shown={account.username || account.billing_id || "—"}
            draft={account.username ?? ""}
            onSaved={onUsername}
          />
        </dd>
        {account.gate.can_upload && (
          <>
            <dt>Status</dt>
            <dd>{accountStatus(account.status, true)}</dd>
          </>
        )}
        <dt>Uploads</dt>
        <dd>{uploadStatus(account.gate.can_upload)}</dd>
        <dt>Downloads</dt>
        <dd>{downloadStatus(account)}</dd>
      </dl>
      {showGoodStandingNote(account) && (
        <div className="note" role="note">
          <Info size={16} aria-hidden="true" />
          <p>Your account is active and in good shape.</p>
        </div>
      )}
      <div className="actions">
        <button className="btn primary" onClick={() => void invoke("open_dashboard").catch(() => undefined)}>Top up</button>
        <button className="btn" onClick={() => void invoke("open_dashboard").catch(() => undefined)}>Open account page</button>
        <button className="btn" onClick={onRefresh}>Refresh</button>
        {updates && <button className="btn" onClick={onCheckUpdates}>Check for updates</button>}
      </div>
      {version && <p className="legal">Version {version}</p>}
      <p className="legal">Top up opens your account page in the browser, where you can add funds.</p>
      {preview && (
        <Overlay labelledBy="optimize-storage-title" onClose={closeOptimize}>
          <div className="prompt">
            <h2 id="optimize-storage-title">Optimize storage</h2>
            {preview.nothing_to_do ? (
              <p className="lede">{preview.message || "Your storage is already optimized."}</p>
            ) : (
              <>
                <p className="lede">Small files can share space so Stored goes down.</p>
                <dl className="optimize-summary">
                  <dt>Stored</dt>
                  <dd>{spaceLine(preview)}</dd>
                  <dt>Space saved</dt>
                  <dd>{savedLine(preview)}</dd>
                  <dt>One-off transfer cost</dt>
                  <dd>{costLine(preview)}</dd>
                  <dt>Monthly storage savings</dt>
                  <dd>{monthlyLine(preview)}</dd>
                  <dt>Payback</dt>
                  <dd>{preview.payback}</dd>
                </dl>
                {preview.funds_message && <p className="error" role="status">{preview.funds_message}</p>}
                {optimizeError && <p className="error" role="status">{optimizeError}</p>}
                {running && (
                  <p className="lede" role="status">
                    <Loader2 size={14} className="spin" /> Optimizing storage…
                  </p>
                )}
              </>
            )}
            <div className="actions">
              {!preview.nothing_to_do && (
                <button className="btn primary" disabled={!preview.can_confirm || running} onClick={() => void confirmOptimize()}>
                  Optimize storage
                </button>
              )}
              <button className="btn" onClick={closeOptimize}>
                {preview.nothing_to_do ? "Close" : running ? "Stop" : "Cancel"}
              </button>
            </div>
          </div>
        </Overlay>
      )}
    </div>
  );
}
