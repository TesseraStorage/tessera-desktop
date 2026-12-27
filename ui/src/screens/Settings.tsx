import { useEffect, useState } from "react";
import { invoke } from "../api";
import { Choice } from "../components/Choice";
import { shown } from "../plain";
import type { Settings } from "../types";

export function SettingsScreen({ settings, onChange }: { settings: Settings; onChange: (next: Settings) => void }) {
  const [note, setNote] = useState<string | null>(null);
  const [mod, setMod] = useState("Ctrl");
  useEffect(() => {
    void invoke<string>("host_os").then((os) => setMod(os === "macos" ? "⌘" : "Ctrl")).catch(() => undefined);
  }, []);
  return (
    <div className="content account form-stack">
      <h1>Settings</h1>
      <label htmlFor="theme">Appearance</label>
      <Choice
        id="theme"
        label="Appearance"
        value={settings.theme}
        options={[
          { value: "system", label: "System" },
          { value: "light", label: "Light" },
          { value: "dark", label: "Dark" },
        ]}
        onChange={(theme) => onChange({ ...settings, theme: theme as Settings["theme"] })}
      />
      <label htmlFor="thumbs">Thumbnails</label>
      <Choice
        id="thumbs"
        label="Thumbnails"
        value={settings.thumbnails}
        options={[
          { value: "remote", label: "Save on Tessera and sync to other computers" },
          { value: "local", label: "Keep only on this computer" },
        ]}
        onChange={(thumbnails) => onChange({ ...settings, thumbnails: thumbnails as Settings["thumbnails"] })}
      />
      <p className="lede">
        {settings.thumbnails === "local"
          ? "Thumbnails are stored only on this computer and are not uploaded."
          : "Thumbnails are saved with your files and show up on your other computers."}
      </p>
      <label htmlFor="parallel">Transfers at once</label>
      <input
        id="parallel"
        type="number"
        min={1}
        max={8}
        value={settings.parallel ?? 3}
        onChange={(e) => onChange({ ...settings, parallel: Math.min(8, Math.max(1, Number(e.target.value) || 1)) })}
      />
      <p className="lede">Uploads and downloads share one queue. This is how many of them run together.</p>
      <h2>This computer</h2>
      <label className="check">
        <input
          type="checkbox"
          checked={Boolean(settings.keep_running)}
          onChange={(event) => onChange({ ...settings, keep_running: event.target.checked })}
        />
        Keep Tessera running in the background
      </label>
      <p className="lede">Closing the window leaves folder sync running. Open Tessera again from the tray or menu bar.</p>
      <label className="check">
        <input
          type="checkbox"
          checked={Boolean(settings.start_at_login)}
          onChange={(event) => onChange({ ...settings, start_at_login: event.target.checked })}
        />
        Open Tessera when I sign in
      </label>
      <p className="lede">Tessera starts with this computer so synced folders stay up to date.</p>
      <h2>Shortcuts</h2>
      <p className="shortcuts">
        <span><kbd>/</kbd> or <kbd>{mod}</kbd> <kbd>K</kbd> search</span>
        <span><kbd>{mod}</kbd> <kbd>1</kbd> list</span>
        <span><kbd>{mod}</kbd> <kbd>2</kbd> grid</span>
        <span><kbd>F2</kbd> rename</span>
        <span><kbd>Delete</kbd> move to Trash</span>
        <span><kbd>I</kbd> details</span>
        <span><kbd>Esc</kbd> close what is open</span>
        <span><kbd>{mod}</kbd> <kbd>,</kbd> settings</span>
        <span><kbd>{mod}</kbd> <kbd>Shift</kbd> <kbd>N</kbd> new folder</span>
      </p>
      <h2>Save a problem report</h2>
      <p className="lede help">
        A note of recent transfer problems. It does not include your sign-in or your files.
      </p>
      <button
        type="button"
        className="btn"
        onClick={() => {
          void invoke<string>("save_diagnostics")
            .then((message) => setNote(message || null))
            .catch((err: unknown) => setNote(shown(err)));
        }}
      >
        Save a problem report
      </button>
      {note ? <p className="lede">{note}</p> : null}
    </div>
  );
}
