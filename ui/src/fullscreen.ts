type AppWindow = {
  setFullscreen: (fullscreen: boolean) => Promise<void>;
  isFullscreen: () => Promise<boolean>;
};

type FullscreenDeps = {
  fullscreenElement: () => Element | null;
  exitFullscreen: () => Promise<void>;
  requestFullscreen: (node: HTMLElement) => Promise<void>;
  currentWindow: () => Promise<AppWindow>;
  log: (message: string, error: unknown) => void;
  /** Browser previews have no desktop window. */
  skipNative: boolean;
  /** Schedule a check after GTK has handled Escape. Tests pass a stub. */
  later: (fn: () => void, ms: number) => void;
};

const live: FullscreenDeps = {
  fullscreenElement: () => document.fullscreenElement,
  exitFullscreen: () => document.exitFullscreen(),
  requestFullscreen: (node) => node.requestFullscreen(),
  currentWindow: async () => {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    return getCurrentWindow();
  },
  log: (message, error) => {
    console.error(message, error);
  },
  // Browser previews have no desktop window. The mock inside the real window still does.
  skipNative:
    import.meta.env.VITE_E2E === "1" &&
    (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)),
  later: (fn, ms) => {
    setTimeout(fn, ms);
  },
};

/** Ask the desktop window to leave full screen. Element fullscreen on Linux can leave it there. */
async function returnNativeWindow(deps: FullscreenDeps): Promise<void> {
  if (deps.skipNative) return;
  try {
    const win = await deps.currentWindow();
    await win.setFullscreen(false);
  } catch (error) {
    deps.log("Couldn't return the window from full screen.", error);
  }
}

/**
 * GTK leaves full screen when it sees Escape. Closing a viewer, dialog, or menu
 * should not. If the window was already full screen, put it back after that key.
 */
export async function holdWindowFullscreen(deps: FullscreenDeps = live): Promise<void> {
  if (deps.skipNative) return;
  try {
    const win = await deps.currentWindow();
    if (!(await win.isFullscreen())) return;
    const keep = async () => {
      try {
        if (!(await win.isFullscreen())) await win.setFullscreen(true);
      } catch (error) {
        deps.log("Couldn't keep the window full screen.", error);
      }
    };
    await keep();
    deps.later(() => {
      void keep();
    }, 0);
    deps.later(() => {
      void keep();
    }, 50);
  } catch (error) {
    deps.log("Couldn't read whether the window is full screen.", error);
  }
}

/** Close the viewer. Esc and the close button stop there; they do not shrink the window. */
export async function dismissViewer(close: () => void, deps: FullscreenDeps = live): Promise<void> {
  await holdWindowFullscreen(deps);
  try {
    if (deps.fullscreenElement()) await deps.exitFullscreen();
  } catch (error) {
    deps.log("Couldn't leave full screen.", error);
  }
  close();
}

/** Leave element fullscreen and return the app window to its previous size. */
export async function restoreAppWindow(deps: FullscreenDeps = live): Promise<void> {
  try {
    if (deps.fullscreenElement()) await deps.exitFullscreen();
  } catch (error) {
    deps.log("Couldn't leave full screen.", error);
  }
  await returnNativeWindow(deps);
}

/** Full screen for the video. On some desktops that also fullscreens the window. */
export async function enterVideoFullscreen(node: HTMLElement | null, deps: FullscreenDeps = live): Promise<void> {
  try {
    if (node && !deps.fullscreenElement()) await deps.requestFullscreen(node);
  } catch (error) {
    deps.log("Couldn't make the video full screen.", error);
  }
  if (deps.skipNative) return;
  try {
    const win = await deps.currentWindow();
    if (!deps.fullscreenElement() && !(await win.isFullscreen())) {
      await win.setFullscreen(true);
    }
  } catch (error) {
    deps.log("Couldn't make the window full screen.", error);
  }
}
