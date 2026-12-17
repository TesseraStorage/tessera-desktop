import { describe, expect, it, vi } from "vitest";
import {
  dismissViewer,
  enterVideoFullscreen,
  holdWindowFullscreen,
  restoreAppWindow,
} from "./fullscreen";

function harness() {
  const log = vi.fn();
  const setFullscreen = vi.fn(async () => undefined);
  const isFullscreen = vi.fn(async () => false);
  const exitFullscreen = vi.fn(async () => undefined);
  let element: Element | null = null;
  const requestFullscreen = vi.fn(async () => {
    element = {} as Element;
  });
  const api = {
    fullscreenElement: () => element,
    exitFullscreen,
    requestFullscreen,
    currentWindow: async () => ({ setFullscreen, isFullscreen }),
    log,
    skipNative: false,
    later: () => undefined,
  };
  return { log, setFullscreen, isFullscreen, exitFullscreen, requestFullscreen, api, element: () => element, clearElement: () => { element = null; } };
}

describe("restoreAppWindow", () => {
  it("asks the window to leave full screen and logs a denial", async () => {
    const h = harness();
    h.requestFullscreen.mockImplementation(async () => undefined);
    (h.api as { fullscreenElement: () => Element | null }).fullscreenElement = () => ({}) as Element;
    h.setFullscreen.mockRejectedValueOnce(new Error("window.set_fullscreen not allowed"));
    await restoreAppWindow(h.api);
    expect(h.exitFullscreen).toHaveBeenCalledOnce();
    expect(h.setFullscreen).toHaveBeenCalledWith(false);
    expect(h.log).toHaveBeenCalledWith(
      "Couldn't return the window from full screen.",
      expect.objectContaining({ message: "window.set_fullscreen not allowed" }),
    );
  });

  it("still returns the window when leaving the video fails", async () => {
    const h = harness();
    (h.api as { fullscreenElement: () => Element | null }).fullscreenElement = () => ({}) as Element;
    h.exitFullscreen.mockRejectedValueOnce(new Error("exit failed"));
    await restoreAppWindow(h.api);
    expect(h.setFullscreen).toHaveBeenCalledWith(false);
    expect(h.log).toHaveBeenCalledWith("Couldn't leave full screen.", expect.any(Error));
  });
});

describe("dismissViewer", () => {
  it("closes the viewer and does not shrink the window", async () => {
    const h = harness();
    const close = vi.fn();
    await dismissViewer(close, h.api);
    expect(h.setFullscreen).not.toHaveBeenCalled();
    expect(close).toHaveBeenCalledOnce();
  });

  it("leaves element full screen and still closes", async () => {
    const h = harness();
    const close = vi.fn();
    (h.api as { fullscreenElement: () => Element | null }).fullscreenElement = () => ({}) as Element;
    await dismissViewer(close, h.api);
    expect(h.exitFullscreen).toHaveBeenCalledOnce();
    expect(h.setFullscreen).not.toHaveBeenCalled();
    expect(close).toHaveBeenCalledOnce();
  });
});

describe("holdWindowFullscreen", () => {
  it("puts the window back when Escape has already left full screen", async () => {
    const h = harness();
    h.isFullscreen.mockResolvedValueOnce(true).mockResolvedValueOnce(false);
    await holdWindowFullscreen(h.api);
    expect(h.setFullscreen).toHaveBeenCalledWith(true);
    expect(h.setFullscreen).not.toHaveBeenCalledWith(false);
  });

  it("leaves a window that is still full screen alone", async () => {
    const h = harness();
    h.isFullscreen.mockResolvedValue(true);
    await dismissViewer(vi.fn(), h.api);
    expect(h.setFullscreen).not.toHaveBeenCalled();
  });
});

describe("enterVideoFullscreen", () => {
  it("does not fullscreen the window when the video itself did", async () => {
    const h = harness();
    await enterVideoFullscreen({} as HTMLElement, h.api);
    expect(h.requestFullscreen).toHaveBeenCalledOnce();
    expect(h.setFullscreen).not.toHaveBeenCalled();
  });

  it("fullscreens the window when the video request fails, and logs that failure", async () => {
    const h = harness();
    h.requestFullscreen.mockRejectedValueOnce(new Error("refused"));
    await enterVideoFullscreen({} as HTMLElement, h.api);
    expect(h.log).toHaveBeenCalledWith("Couldn't make the video full screen.", expect.any(Error));
    expect(h.setFullscreen).toHaveBeenCalledWith(true);
  });
});
