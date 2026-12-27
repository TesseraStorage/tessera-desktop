/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Queue } from "./Queue";
import type { Job } from "../types";

const invoke = vi.fn();

vi.mock("../api", () => ({
  invoke: (...args: unknown[]) => invoke(...args),
}));

vi.mock("../fullscreen", () => ({
  holdWindowFullscreen: async () => undefined,
}));

vi.mock("./WorldMap", () => ({
  WorldMap: () => <div>World map</div>,
}));

function uploadJob(overrides: Partial<Job> = {}): Job {
  return {
    id: "sync-docs-abc123",
    direction: "upload",
    remote_path: "Docs/notes.txt",
    bytes_done: 0,
    bytes_total: 12,
    status: "running",
    ...overrides,
  };
}

describe("Queue upload map", () => {
  beforeEach(() => {
    invoke.mockReset();
    invoke.mockResolvedValue([]);
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("shows Starting upload while an active upload has no places yet", async () => {
    render(<Queue jobs={[uploadJob()]} onAction={() => undefined} />);
    fireEvent.click(screen.getByRole("button", { name: "Where it's going" }));

    await waitFor(() => {
      expect(screen.getByText(/Starting upload/)).toBeTruthy();
    });
    expect(screen.queryByText("Location details are only shown for uploads from this session.")).toBeNull();
  });

  it("shows session-only copy for a finished upload with no places", async () => {
    render(
      <Queue
        jobs={[uploadJob({ status: "done", bytes_done: 12 })]}
        onAction={() => undefined}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Where it's going" }));

    await waitFor(() => {
      expect(screen.getByText("Location details are only shown for uploads from this session.")).toBeTruthy();
    });
    expect(screen.queryByText(/Starting upload/)).toBeNull();
    expect(screen.queryByText(/memory|cache|sqlite|job id/i)).toBeNull();
  });

  it("shows a clean file name and folder instead of a slash path", () => {
    render(<Queue jobs={[uploadJob({ remote_path: "holiday/clip2.webm" })]} onAction={() => undefined} />);
    expect(screen.getByText("clip2.webm")).toBeTruthy();
    expect(screen.getByText("holiday")).toBeTruthy();
    expect(screen.queryByText("holiday/clip2.webm")).toBeNull();
  });

  it("does not keep polling a finished upload that has no places", async () => {
    vi.useFakeTimers();
    render(
      <Queue
        jobs={[uploadJob({ status: "done", bytes_done: 12 })]}
        onAction={() => undefined}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Where it's going" }));

    await vi.waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("upload_places", { jobId: "sync-docs-abc123" });
    });
    const callsAfterOpen = invoke.mock.calls.length;
    await vi.advanceTimersByTimeAsync(3000);
    expect(invoke.mock.calls.length).toBe(callsAfterOpen);
  });
});
