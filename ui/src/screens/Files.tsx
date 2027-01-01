import { useCallback, useEffect, useLayoutEffect, useRef, useState, type DragEvent, type FormEvent, type KeyboardEvent as ReactKeyboardEvent, type MouseEvent } from "react";
import { ChevronDown, ChevronLeft, ChevronRight, Download, FolderInput, FolderPlus, LayoutGrid, List, Loader2, PanelRight, Play, Search, Trash2, X } from "lucide-react";
import { browse, invoke, listenBulk, play, transfers, versions } from "../api";
import { beginInternalDrag, endInternalDrag, internalDragBlocksUpload, INTERNAL_DRAG, MOVE_EVENT, pathsToMove, readDragPaths } from "../drag";
import { collisionBody, collisionTitle, type MoveConflict } from "../moveCopy";
import { FolderGlyph } from "../components/FolderGlyph";
import { canGoBack, canGoForward, currentFolder, goBack, goForward, libraryChanged, openFolder, watchFolder } from "../library";
import { Overlay } from "../components/Overlay";
import { holdWindowFullscreen } from "../fullscreen";
import { foldersAboveFiles, listFolders, prefixAfterMove, prefixAfterRemoval } from "../folders";
import { activityLabel, mergeBack, moveResult, plainNotice, trashResult, withoutPaths, type BulkReport } from "../bulk";
import { AnchoredMenu } from "../components/AnchoredMenu";
import { ContextMenu } from "../components/ContextMenu";
import { Choice } from "../components/Choice";
import { Tip } from "../components/Tip";
import { shortPlace } from "../place";
import { Crumbs } from "../components/Crumbs";
import { Lockup } from "../components/Lockup";
import { Queue } from "../components/Queue";
import { Viewer } from "../components/Viewer";
import { acceptFileDrop, dropClientPoint, dropPlatform, externalDropAllowed, readDropFolder, uploadFolderForDrop, type RecentDrop } from "../drop";
import { formatBytes, formatDay, formatRelative, formatWhen } from "../format";
import { UPLOADS_PAUSED, plainGateBanner } from "../words";
import { plainTransferError, shown } from "../plain";
import { browseResultIsCurrent, entriesAfterFailure, filesHeaderSync, filesLoadError, filesLoadingCopy, keepRefreshError, shouldRefreshOnFocus, SLOW_REFRESH_MS } from "../filesLoad";
import { parentFolderLabel } from "../searchPlace";
import { destPathForRename, renameNameError, renameSelection } from "../rename";
import { nextFocusIndex } from "../virtual";
import { readFilesSort, readFilesView, saveFilesSort, saveFilesView } from "../filesPrefs";
import { rectsIntersect } from "../marquee";
import { useVirtualFiles } from "../useVirtualFiles";
import type { Account, Entry, Job, Settings, Version } from "../types";

function detailsShown(settings: Settings): boolean {
  return settings.details !== false;
}

export function FilesScreen({ account, settings, onSettings, onNotice, onAccountRefresh }: {
  account: Account | null;
  settings: Settings;
  onSettings: (next: Settings) => void;
  onNotice: (message: string) => void;
  onAccountRefresh: () => Promise<Account | null>;
}) {
  const [prefix, setPrefixState] = useState(currentFolder);
  const [query, setQuery] = useState("");
  const setPrefix = useCallback((next: string) => {
    setQuery("");
    openFolder(next);
    setSelected([]);
  }, []);
  useEffect(() => watchFolder(() => {
    setQuery("");
    setPrefixState(currentFolder());
    setSelected([]);
    setHistoryTick((value) => value + 1);
  }), []);
  const [sort, setSort] = useState(readFilesSort);
  const [view, setView] = useState<"grid" | "list">(readFilesView);
  const [mod, setMod] = useState("Ctrl");
  const [mac, setMac] = useState(false);
  const [historyTick, setHistoryTick] = useState(0);
  useEffect(() => {
    saveFilesView(view);
  }, [view]);
  useEffect(() => {
    saveFilesSort(sort);
  }, [sort]);
  useEffect(() => {
    void invoke<string>("host_os").then((os) => {
      const apple = os === "macos";
      setMac(apple);
      setMod(apple ? "⌘" : "Ctrl");
    }).catch(() => undefined);
  }, []);
  const [entries, setEntries] = useState<Entry[] | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [jobs, setJobs] = useState<Job[]>([]);
  const [viewer, setViewer] = useState<number | null>(null);
  const [dropping, setDropping] = useState(false);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const [moving, setMoving] = useState(false);
  const [collision, setCollision] = useState<{ paths: string[]; dest: string; conflicts: MoveConflict[] } | null>(null);
  const [destPath, setDestPath] = useState("");
  const [moveFolders, setMoveFolders] = useState<string[]>([]);
  const anchor = useRef<string | null>(null);
  const recentDrop = useRef<RecentDrop | null>(null);
  const prefixRef = useRef(prefix);
  prefixRef.current = prefix;
  const uploadRef = useRef<(paths: string[], dest?: string) => void>(() => undefined);
  const internalDrag = useRef(false);
  const [thumbs, setThumbs] = useState<Record<string, string>>({});
  const [naming, setNaming] = useState(false);
  const [folderName, setFolderName] = useState("");
  const [renaming, setRenaming] = useState<Entry | null>(null);
  const [renameName, setRenameName] = useState("");
  const [renameBusy, setRenameBusy] = useState(false);
  const renameInput = useRef<HTMLInputElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const paneRef = useRef<HTMLDivElement>(null);
  const [focusIndex, setFocusIndex] = useState(0);
  const pendingFocus = useRef<number | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; path: string | null } | null>(null);
  const [uploadOpen, setUploadOpen] = useState(false);
  const uploadMenuAnchor = useRef<HTMLButtonElement>(null);
  const [narrow, setNarrow] = useState(() => typeof window !== "undefined" && window.matchMedia("(max-width: 899px)").matches);
  const [marquee, setMarquee] = useState<{ x1: number; y1: number; x2: number; y2: number } | null>(null);
  const marqueeStart = useRef<{ x: number; y: number; active: boolean } | null>(null);
  const marqueeDragged = useRef(false);
  const [activity, setActivity] = useState<{ label: string; done: number; total: number } | null>(null);
  const [syncing, setSyncing] = useState(false);
  const [refreshSlow, setRefreshSlow] = useState(false);
  const [catalogLoaded, setCatalogLoaded] = useState(0);
  const [catalogReady, setCatalogReady] = useState(false);
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const [browseError, setBrowseError] = useState<string | null>(null);
  const pendingHide = useRef<Set<string>>(new Set());
  const busy = useRef(false);
  const catchUpBusy = useRef(false);
  const lastRefreshAt = useRef(0);
  const slowRefreshTimer = useRef<number | undefined>(undefined);
  const loadBusy = useRef(false);
  const loadQueued = useRef(false);
  const loadSeq = useRef(0);
  const loadRef = useRef<() => Promise<void>>(async () => undefined);
  const error = keepRefreshError(refreshError, browseError);
  const searching = query.trim().length > 0;
  const virtual = useVirtualFiles({
    scrollerRef: contentRef,
    count: entries?.length ?? 0,
    view,
    searching,
  });
  const fileColumns = virtual.columns;

  const load = useCallback(async () => {
    const requestId = ++loadSeq.current;
    const requestPrefix = prefix;
    if (loadBusy.current) {
      loadQueued.current = true;
      return;
    }
    loadBusy.current = true;
    try {
      const next = await browse(prefix, query, sort);
      if (!browseResultIsCurrent(requestId, loadSeq.current, requestPrefix, prefixRef.current)) {
        return;
      }
      const hidden = pendingHide.current;
      const visible = hidden.size ? next.filter((entry) => !hidden.has(entry.path)) : next;
      setEntries(foldersAboveFiles(visible));
      setBrowseError(null);
    } catch (err) {
      if (!browseResultIsCurrent(requestId, loadSeq.current, requestPrefix, prefixRef.current)) {
        return;
      }
      setEntries((current) => entriesAfterFailure(current));
      setBrowseError(filesLoadError(err));
    } finally {
      loadBusy.current = false;
      if (loadQueued.current) {
        loadQueued.current = false;
        void loadRef.current();
      }
    }
  }, [prefix, query, sort]);

  useEffect(() => { load(); }, [load]);

  const moveToRef = useRef<(paths: string[], dest: string) => void>(() => undefined);
  useEffect(() => {
    const onMove = (event: Event) => {
      const detail = (event as CustomEvent<{ paths: string[]; dest: string }>).detail;
      if (!detail?.paths?.length) return;
      moveToRef.current(detail.paths, detail.dest);
    };
    window.addEventListener(MOVE_EVENT, onMove);
    return () => window.removeEventListener(MOVE_EVENT, onMove);
  }, []);

  loadRef.current = load;
  const catchUp = useCallback(async () => {
    if (catchUpBusy.current) return;
    catchUpBusy.current = true;
    lastRefreshAt.current = Date.now();
    setSyncing(true);
    if (slowRefreshTimer.current) window.clearTimeout(slowRefreshTimer.current);
    slowRefreshTimer.current = window.setTimeout(() => setRefreshSlow(true), SLOW_REFRESH_MS);
    try {
      await invoke("refresh");
      setRefreshError(null);
    } catch (err) {
      setEntries((current) => entriesAfterFailure(current));
      setRefreshError(filesLoadError(err));
    } finally {
      if (slowRefreshTimer.current) {
        window.clearTimeout(slowRefreshTimer.current);
        slowRefreshTimer.current = undefined;
      }
      setRefreshSlow(false);
      setSyncing(false);
      setCatalogReady(true);
      catchUpBusy.current = false;
      lastRefreshAt.current = Date.now();
    }
    await loadRef.current();
    libraryChanged();
  }, []);

  const refreshOnFocus = useCallback(() => {
    if (document.visibilityState === "hidden") return;
    if (!shouldRefreshOnFocus(lastRefreshAt.current)) return;
    void catchUp();
  }, [catchUp]);

  const retryLoad = useCallback(() => {
    setRefreshError(null);
    setBrowseError(null);
    void catchUp();
  }, [catchUp]);

  useEffect(() => {
    void catchUp();
    return () => {
      if (slowRefreshTimer.current) window.clearTimeout(slowRefreshTimer.current);
    };
  }, [catchUp]);

  useEffect(() => {
    const tick = () => {
      if (document.visibilityState === "hidden") return;
      void catchUp();
    };
    const timer = window.setInterval(tick, 45_000);
    window.addEventListener("focus", refreshOnFocus);
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    if (import.meta.env.VITE_E2E !== "1") {
      void import("@tauri-apps/api/window")
        .then(({ getCurrentWindow }) => getCurrentWindow().onFocusChanged(({ payload }) => {
          if (payload) refreshOnFocus();
        }))
        .then((stop) => {
          if (cancelled) stop();
          else unlisten = stop;
        })
        .catch(() => undefined);
    }
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      window.removeEventListener("focus", refreshOnFocus);
      unlisten?.();
    };
  }, [catchUp, refreshOnFocus]);

  useEffect(() => {
    if (import.meta.env.VITE_E2E === "1") return;
    let stop = false;
    let unlisten: (() => void) | undefined;
    import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen<{ sha256: string; url: string | null }>("thumb-ready", (event) => {
          const url = event.payload.url;
          if (!url) return;
          setThumbs((current) => (current[event.payload.sha256] === url ? current : { ...current, [event.payload.sha256]: url }));
        }),
      )
      .then((fn) => {
        if (stop) fn();
        else unlisten = fn;
      })
      .catch(() => undefined);
    return () => {
      stop = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (import.meta.env.VITE_E2E === "1") return;
    let stop = false;
    let unlisten: (() => void) | undefined;
    let timer: number | undefined;
    const reload = () => {
      if (timer) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        void loadRef.current();
      }, 120);
    };
    import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen<{ loaded: number; page: number; done: boolean }>("catalog-progress", (event) => {
          setCatalogLoaded(event.payload.loaded);
          reload();
        }),
      )
      .then((fn) => {
        if (stop) fn();
        else unlisten = fn;
      })
      .catch(() => undefined);
    return () => {
      stop = true;
      if (timer) window.clearTimeout(timer);
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    const items = (entries ?? []).filter((entry) => entry.sha256 && (entry.media === "image" || entry.media === "video_native" || entry.media === "video_remux"));
    if (items.length === 0) return;
    let cancel = false;
    const paint = (hits: Array<{ sha256: string; url: string | null }> | null | undefined) => {
      if (cancel || !hits) return;
      setThumbs((current) => {
        const next = { ...current };
        for (const hit of hits) {
          if (hit.url) next[hit.sha256] = hit.url;
        }
        return next;
      });
    };
    invoke<Array<{ sha256: string; url: string | null }>>("ensure_thumbs", {
      items: items.map((entry) => ({
        sha256: entry.sha256,
        objectId: entry.object_id,
        logicalPath: entry.path,
        localPath: entry.local_path,
        media: entry.media,
      })),
    }).then(paint).catch(() => undefined);
    return () => { cancel = true; };
  }, [entries]);
  useEffect(() => {
    const timer = window.setInterval(() => {
      transfers().then((next) => {
        setJobs((current) => {
          const finished = next.filter((job) => job.status === "done" && current.some((prev) => prev.id === job.id && prev.status !== "done"));
          const failed = next.filter((job) => job.status === "failed" && current.some((prev) => prev.id === job.id && prev.status !== "failed"));
          if (finished.length) {
            load();
            libraryChanged();
            onNotice(finished.length === 1 ? "Transfer finished" : `${finished.length} transfers finished`);
          }
          if (failed.length) {
            onNotice(plainTransferError(failed[0].error));
            void onAccountRefresh();
          }
          return next;
        });
      }).catch(() => undefined);
    }, 700);
    return () => window.clearInterval(timer);
  }, [load, onNotice, onAccountRefresh]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const target = event.target instanceof Element ? event.target : document.body;
      if (event.key === "Escape") {
        const openLayer = document.querySelector(".menu-backdrop, .overlay, .viewer-backdrop");
        const busy = menu !== null || naming || moving || uploadOpen || viewer !== null || renaming !== null || openLayer !== null;
        const closeDetails = !busy && detailsShown(settings) && selected.length === 1;
        if (busy || closeDetails) {
          event.preventDefault();
          void holdWindowFullscreen();
        }
        setMenu(null);
        setNaming(false);
        setRenaming(null);
        setRenameBusy(false);
        setMoving(false);
        setCollision(null);
        setUploadOpen(false);
        if (closeDetails) setDetails(false);
        return;
      }
      if (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT") return;
      if (viewer !== null) return;
      const modalOpen = menu !== null || naming || moving || uploadOpen || viewer !== null
        || collision !== null
        || renaming !== null
        || document.querySelector(".menu-backdrop, .overlay, .viewer-backdrop") !== null;
      if (modalOpen) return;
      const historyBack = mac ? event.metaKey && event.key === "[" : event.altKey && event.key === "ArrowLeft";
      const historyForward = mac ? event.metaKey && event.key === "]" : event.altKey && event.key === "ArrowRight";
      if (historyBack) {
        event.preventDefault();
        goBack();
        return;
      }
      if (historyForward) {
        event.preventDefault();
        goForward();
        return;
      }
      if (event.key === "F2" && selected.length === 1 && selectedEntry) {
        event.preventDefault();
        beginRename(selectedEntry);
        return;
      }
      if ((event.key === " " || event.code === "Space") && !event.metaKey && !event.ctrlKey && !event.altKey) {
        const onControl = Boolean(target.closest("button, a, [role='menuitem']")) && !target.closest(".tile, .list-row");
        if (onControl) return;
        const entry = selectedEntry ?? (selected.length === 0 && entries ? entries[focusIndex] : undefined);
        if (!entry || (selected.length > 1)) return;
        event.preventDefault();
        if (isMedia(entry)) void openEntry(entry);
        else setDetails(!detailsShown(settings));
        return;
      }
      if (entries && entries.length > 0 && ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) {
        if (!fileAreaFocused()) return;
        if (view === "list" && (event.key === "ArrowLeft" || event.key === "ArrowRight")) return;
        event.preventDefault();
        const next = nextFocusIndex({
          index: focusIndex,
          count: entries.length,
          columns: fileColumns,
          key: event.key,
          view,
        });
        if (event.shiftKey && (event.key.startsWith("Arrow") || event.key === "Home" || event.key === "End")) {
          moveFocusRange(next);
        } else {
          moveFocus(next);
        }
        return;
      }
      if (event.key === "/" || ((event.metaKey || event.ctrlKey) && (event.key === "f" || event.key === "k"))) {
        event.preventDefault();
        document.getElementById("search")?.focus();
      }
      if ((event.metaKey || event.ctrlKey) && event.key === "a" && entries) {
        event.preventDefault();
        setSelected(entries.map((entry) => entry.path));
      }
      const trashKey = event.key === "Delete" || (mac && event.metaKey && event.key === "Backspace");
      if (trashKey) {
        if (selected.length) {
          event.preventDefault();
          trash(selected);
        }
      }
      if ((event.metaKey || event.ctrlKey) && event.key === "1") setView("list");
      if ((event.metaKey || event.ctrlKey) && event.key === "2") setView("grid");
      if ((event.metaKey || event.ctrlKey) && event.shiftKey && event.key.toLowerCase() === "n") {
        event.preventDefault();
        setNaming(true);
      }
      if ((event.key === "Enter" || event.code === "Enter") && selectedEntry) {
        event.preventDefault();
        openEntry(selectedEntry);
      }
      if (event.key.toLowerCase() === "i" && !event.metaKey && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        setDetails(!detailsShown(settings));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  async function upload(paths: string[], dest = prefix) {
    const latest = (await onAccountRefresh()) ?? account;
    if (latest && !latest.gate.can_upload) {
      onNotice("Uploads are paused until you top up.");
      return;
    }
    try {
      await invoke("upload_paths", { paths, prefix: dest });
      await load();
    } catch (err) {
      onNotice(shown(err));
    }
  }

  function takeFileDrop(paths: string[], dest: string) {
    const decision = acceptFileDrop(paths, Date.now(), recentDrop.current);
    recentDrop.current = decision.recent;
    if (decision.accept) void upload(paths, dest);
  }

  function osFilePaths(event: DragEvent): string[] {
    return [...event.dataTransfer.files]
      .map((file) => (file as File & { path?: string }).path)
      .filter((path): path is string => !!path);
  }

  uploadRef.current = upload;

  useEffect(() => {
    if (import.meta.env.VITE_E2E === "1") return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void import("@tauri-apps/api/webview")
      .then(({ getCurrentWebview }) => getCurrentWebview().onDragDropEvent((event) => {
        const payload = event.payload;
        if (!externalDropAllowed(internalDragBlocksUpload())) {
          setDropping(false);
          setDropTarget(null);
          return;
        }
        if (payload.type === "leave") {
          setDropping(false);
          setDropTarget(null);
          return;
        }
        const point = dropClientPoint(payload.position, window.devicePixelRatio || 1, dropPlatform(navigator.userAgent));
        const hovered = readDropFolder(document.elementFromPoint(point.x, point.y));
        if (payload.type === "drop") {
          setDropping(false);
          setDropTarget(null);
          if (!externalDropAllowed(internalDragBlocksUpload())) return;
          const decision = acceptFileDrop(payload.paths, Date.now(), recentDrop.current);
          recentDrop.current = decision.recent;
          if (decision.accept) uploadRef.current(payload.paths, uploadFolderForDrop(hovered, prefixRef.current));
          return;
        }
        setDropping(true);
        setDropTarget(hovered);
      }))
      .then((stop) => {
        if (cancelled) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  async function download(paths: string[]) {
    if (account && !account.gate.can_download) {
      onNotice(account.gate.summary || "Downloads are blocked until you top up.");
      return;
    }
    try {
      const chosen = await invoke<string>("download_selection", { paths });
      const place = shortPlace(chosen ?? "");
      if (place) onNotice(`Downloads go to: ${place}`);
    } catch (err) {
      onNotice(shown(err));
    }
  }

  async function runBulk(
    paths: string[],
    label: string,
    event: string,
    call: () => Promise<BulkReport | null | undefined>,
    notice: (failed: number, total: number) => string,
    thrown: string,
  ): Promise<string[] | null> {
    if (busy.current || paths.length === 0) return null;
    busy.current = true;
    const snapshot = entries ?? [];
    const chosen = snapshot.filter((entry) => paths.includes(entry.path));
    for (const path of paths) pendingHide.current.add(path);
    setEntries(withoutPaths(snapshot, paths));
    setSelected([]);
    setMenu(null);
    setMoving(false);
    setDropTarget(null);
    setActivity({ label, done: 0, total: paths.length });
    const stop = await listenBulk(event, (tick) => {
      setActivity({ label, done: tick.done, total: tick.total || paths.length });
    });
    try {
      const report = await call();
      const failed = report?.failed ?? [];
      for (const path of paths) pendingHide.current.delete(path);
      if (failed.length) setEntries((current) => mergeBack(current ?? [], chosen, failed));
      await load();
      onNotice(notice(failed.length, chosen.length || paths.length));
      return failed;
    } catch (err) {
      for (const path of paths) pendingHide.current.delete(path);
      setEntries((current) => mergeBack(current ?? [], chosen, paths));
      onNotice(plainNotice(shown(err), thrown));
      await load();
      return null;
    } finally {
      stop();
      setActivity(null);
      busy.current = false;
      libraryChanged();
    }
  }

  async function trash(paths: string[]) {
    const snapshot = entries ?? [];
    const chosen = snapshot.filter((entry) => paths.includes(entry.path));
    const folders = chosen.filter((entry) => entry.entry_kind === "folder").map((entry) => entry.path);
    const files = chosen.filter((entry) => entry.entry_kind !== "folder").map((entry) => entry.path);
    const total = chosen.length;
    const failed = await runBulk(
      chosen.map((entry) => entry.path),
      "Moving to Trash",
      "discard-progress",
      () => invoke<BulkReport>("trash_paths", { paths: files, folders }),
      trashResult,
      trashResult(total, total),
    );
    if (!failed) return;
    const removed = [...files, ...folders].filter((path) => !failed.includes(path));
    const next = prefixAfterRemoval(prefixRef.current, removed);
    if (next !== prefixRef.current) setPrefix(next);
  }

  async function createFolder(event: FormEvent) {
    event.preventDefault();
    if (folderName.includes("/") || folderName.includes("\\")) {
      onNotice("Folder names can't contain / or \\.");
      return;
    }
    try {
      await invoke("create_folder", { parent: prefix, name: folderName });
      setNaming(false);
      setFolderName("");
      await load();
      libraryChanged();
    } catch (err) {
      onNotice(shown(err));
    }
  }

  function isMedia(entry: Entry) {
    return entry.media === "image" || entry.media === "video_native" || entry.media === "video_remux";
  }

  const mediaItems = (entries ?? []).filter(isMedia);
  useEffect(() => {
    if (viewer === null) return;
    if (!mediaItems[viewer]) setViewer(null);
  }, [viewer, mediaItems]);
  const openMedia = useCallback(async (entry: Entry) => play(entry.object_id || ""), []);

  async function openEntry(entry: Entry) {
    if (entry.entry_kind === "folder") {
      setPrefix(entry.path);
      return;
    }
    if (!isMedia(entry)) return;
    if (account && !account.gate.can_download) {
      onNotice(account.gate.summary || "Downloads are blocked until you top up.");
      return;
    }
    const index = mediaItems.findIndex((item) => item.path === entry.path);
    setViewer(index >= 0 ? index : 0);
  }

  function beginRename(entry: Entry) {
    setMenu(null);
    setRenaming(entry);
    setRenameName(entry.name);
    setRenameBusy(false);
  }

  async function submitRename(event: FormEvent) {
    event.preventDefault();
    if (!renaming || renameBusy) return;
    const problem = renameNameError(renaming.name, renameName);
    if (problem) {
      onNotice(problem);
      return;
    }
    const to = destPathForRename(renaming.path, renameName);
    setRenameBusy(true);
    try {
      await invoke("rename_path", { from: renaming.path, to });
      setRenaming(null);
      setSelected([to]);
      await load();
      libraryChanged();
    } catch (err) {
      onNotice(shown(err));
    } finally {
      setRenameBusy(false);
    }
  }

  function moveFocus(next: number) {
    const list = entries ?? [];
    if (!list[next]) return;
    setFocusIndex(next);
    setSelected([list[next].path]);
    anchor.current = list[next].path;
    pendingFocus.current = next;
    virtual.scrollToIndex(next);
  }

  function moveFocusRange(next: number) {
    const list = entries ?? [];
    if (!list[next]) return;
    const startPath = anchor.current ?? list[focusIndex]?.path ?? list[next].path;
    const start = list.findIndex((entry) => entry.path === startPath);
    const from = start >= 0 ? start : next;
    const [lo, hi] = from < next ? [from, next] : [next, from];
    setFocusIndex(next);
    setSelected(list.slice(lo, hi + 1).map((entry) => entry.path));
    pendingFocus.current = next;
    virtual.scrollToIndex(next);
  }

  function selectAt(path: string, event: MouseEvent) {
    if (event.button !== 0) return;
    const paths = (entries ?? []).map((entry) => entry.path);
    const index = paths.indexOf(path);
    if (index >= 0) setFocusIndex(index);
    if (event.shiftKey && anchor.current) {
      const start = paths.indexOf(anchor.current);
      const end = paths.indexOf(path);
      if (start >= 0 && end >= 0) {
        const [lo, hi] = start < end ? [start, end] : [end, start];
        setSelected(paths.slice(lo, hi + 1));
        return;
      }
    }
    if (event.metaKey || event.ctrlKey) {
      setSelected((current) => current.includes(path) ? current.filter((item) => item !== path) : [...current, path]);
    } else {
      setSelected([path]);
    }
    anchor.current = path;
  }

  function toggleCheck(path: string, event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    setSelected((current) => current.includes(path) ? current.filter((item) => item !== path) : [...current, path]);
    anchor.current = path;
  }

  function isInternalDrag(event: DragEvent) {
    return internalDrag.current || internalDragBlocksUpload() || Array.from(event.dataTransfer.types).includes(INTERNAL_DRAG);
  }

  function isOsFileDrag(event: DragEvent) {
    if (isInternalDrag(event)) return false;
    return Array.from(event.dataTransfer.types).includes("Files");
  }

  function onItemDragStart(event: DragEvent, path: string) {
    internalDrag.current = true;
    const paths = selected.includes(path) ? selected : [path];
    if (!selected.includes(path)) setSelected(paths);
    beginInternalDrag(paths);
    event.dataTransfer.setData(INTERNAL_DRAG, JSON.stringify(paths));
    event.dataTransfer.effectAllowed = "move";
  }

  function onItemDragEnd() {
    internalDrag.current = false;
    endInternalDrag();
    setDropTarget(null);
    setDropping(false);
  }

  function onFolderDrop(event: DragEvent, folder: string) {
    if (isInternalDrag(event)) {
      event.preventDefault();
      event.stopPropagation();
      void moveTo(readInternalPaths(event, folder), folder);
      return;
    }
    if (!isOsFileDrag(event)) return;
    event.preventDefault();
    event.stopPropagation();
    setDropping(false);
    setDropTarget(null);
    takeFileDrop(osFilePaths(event), folder);
  }

  async function moveTo(paths: string[], dest: string) {
    const movingPaths = pathsToMove(paths, dest);
    if (movingPaths.length === 0) return;
    try {
      const conflicts = await invoke<MoveConflict[]>("move_conflicts", { paths: movingPaths, dest });
      if (conflicts.length > 0) {
        setMoving(false);
        setCollision({ paths: movingPaths, dest, conflicts });
        return;
      }
    } catch (err) {
      onNotice(shown(err));
      return;
    }
    await finishMove(movingPaths, dest, "replace");
  }

  async function finishMove(paths: string[], dest: string, mode: "replace" | "keep_both") {
    const movingPaths = paths;
    setCollision(null);
    const failed = await runBulk(
      movingPaths,
      "Moving",
      "move-progress",
      () => invoke<BulkReport>("move_into", { paths: movingPaths, dest, mode }),
      moveResult,
      "Couldn't move those items. Try again.",
    );
    if (!failed) return;
    const moved = movingPaths.filter((path) => !failed.includes(path));
    const next = prefixAfterMove(prefixRef.current, moved, dest);
    if (next !== prefixRef.current) setPrefix(next);
  }

  moveToRef.current = (paths, dest) => {
    void moveTo(paths, dest);
  };

  function readInternalPaths(event: DragEvent, fallback: string) {
    const parsed = readDragPaths(event.dataTransfer.getData(INTERNAL_DRAG));
    if (parsed.length > 0) return parsed;
    return selected.includes(fallback) ? selected : [fallback];
  }

  const crumbs = prefix ? prefix.split("/") : [];
  const loadingCopy = filesLoadingCopy({ entries, syncing, loaded: catalogLoaded, initial: !catalogReady });
  const headerSync = filesHeaderSync({
    entries,
    syncing,
    loaded: catalogLoaded,
    initial: !catalogReady,
    slow: refreshSlow,
  });
  const selectedEntry = selected.length === 1 ? entries?.find((entry) => entry.path === selected[0]) : undefined;
  const menuPaths = menu?.path ? (selected.includes(menu.path) ? selected : [menu.path]) : [];
  const showDetails = detailsShown(settings);
  const showPanel = showDetails && (!narrow || selected.length === 1);
  const picked = (entries ?? []).filter((entry) => selected.includes(entry.path));
  const pickedFiles = picked.filter((entry) => entry.entry_kind === "file").length;
  const pickedFolders = picked.filter((entry) => entry.entry_kind === "folder").length;
  const pickedBytes = picked.reduce((sum, entry) => sum + Math.max(0, entry.size), 0);
  const uploadsBlocked = !!account && !account.gate.can_upload;
  const gateText = account ? plainGateBanner(account.gate.summary, account.gate.can_upload, account.gate.can_download) : null;

  function setDetails(open: boolean) {
    if (detailsShown(settings) === open) return;
    onSettings({ ...settings, details: open });
  }

  useEffect(() => {
    if (!moving) return;
    let cancel = false;
    listFolders(selected)
      .then((paths) => {
        if (!cancel) setMoveFolders(paths);
      })
      .catch(() => {
        if (!cancel) setMoveFolders([]);
      });
    return () => {
      cancel = true;
    };
  }, [moving, selected]);

  useEffect(() => {
    const stop = () => {
      marqueeStart.current = null;
      setMarquee(null);
    };
    window.addEventListener("mouseup", stop);
    const clearDrag = () => {
      window.setTimeout(() => {
        marqueeDragged.current = false;
      }, 0);
    };
    window.addEventListener("mouseup", clearDrag);
    return () => {
      window.removeEventListener("mouseup", stop);
      window.removeEventListener("mouseup", clearDrag);
    };
  }, []);

  useLayoutEffect(() => {
    const pane = paneRef.current;
    const content = contentRef.current;
    if (!pane || !content) return;
    const apply = () => {
      const overlays = [".pane-status", ".selection-bar", ".queue"]
        .map((selector) => pane.querySelector(selector))
        .filter((node): node is Element => node !== null);
      let pad = 24;
      const paneBottom = pane.getBoundingClientRect().bottom;
      for (const node of overlays) {
        pad = Math.max(pad, paneBottom - node.getBoundingClientRect().top + 12);
      }
      content.style.paddingBottom = `${Math.ceil(pad)}px`;
      const queue = pane.querySelector<HTMLElement>(".queue");
      const banner = pane.querySelector<HTMLElement>(".pane-status");
      const selection = pane.querySelector<HTMLElement>(".selection-bar");
      if (selection) selection.style.bottom = "8px";
      if (banner) {
        const bannerBottom = selection ? paneBottom - selection.getBoundingClientRect().top + 6 : 16;
        banner.style.bottom = `${Math.ceil(bannerBottom)}px`;
      }
      if (queue) {
        let bottom = 16;
        if (selection) bottom = Math.max(bottom, paneBottom - selection.getBoundingClientRect().top + 6);
        if (banner) bottom = Math.max(bottom, paneBottom - banner.getBoundingClientRect().top + 6);
        queue.style.bottom = `${Math.ceil(bottom)}px`;
        const expanded = queue.querySelector(".collapse")?.getAttribute("aria-expanded") === "true";
        if (!expanded) {
          queue.style.maxHeight = "";
        } else {
          const first = content.querySelector<HTMLElement>(".tile, .list-row");
          const ceiling = first ? first.getBoundingClientRect().bottom + 8 : pane.getBoundingClientRect().top + 16;
          const available = Math.floor(paneBottom - bottom - ceiling);
          const explicit = queue.dataset.userExpanded === "true";
          const floor = explicit ? 148 : 80;
          const room = Math.max(floor, pane.clientHeight - bottom - 16);
          queue.style.maxHeight = `${Math.min(Math.max(floor, available), room)}px`;
          const list = queue.querySelector<HTMLElement>(".queue-list");
          const row = list?.querySelector<HTMLElement>(".job");
          if (list && row) {
            list.style.maxHeight = "";
            const rowHeight = row.getBoundingClientRect().height;
            const visible = list.clientHeight;
            if (rowHeight > 0 && visible > rowHeight) {
              const whole = Math.floor(visible / rowHeight) * rowHeight;
              if (whole >= rowHeight && whole < visible) list.style.maxHeight = `${whole}px`;
            }
          }
        }
      }
    };
    apply();
    const observer = new ResizeObserver(apply);
    observer.observe(pane);
    observer.observe(content);
    const mutations = new MutationObserver(apply);
    mutations.observe(pane, { childList: true, subtree: true });
    return () => {
      observer.disconnect();
      mutations.disconnect();
    };
  }, [selected.length, jobs.length, gateText, activity, error, showPanel]);

  useEffect(() => {
    const onMenu = (event: Event) => {
      const action = (event as CustomEvent<string>).detail;
      if (action === "search") document.getElementById("search")?.focus();
      if (action === "list") setView("list");
      if (action === "grid") setView("grid");
      if (action === "new-folder") {
        setFolderName("");
        setNaming(true);
      }
      if (action === "details") setDetails(!detailsShown(settings));
      if (action === "upload") void invoke<string[]>("pick_upload").then(upload);
    };
    window.addEventListener("tessera-menu", onMenu);
    return () => window.removeEventListener("tessera-menu", onMenu);
  });

  useEffect(() => {
    const query = window.matchMedia("(max-width: 899px)");
    const apply = () => setNarrow(query.matches);
    apply();
    query.addEventListener("change", apply);
    return () => query.removeEventListener("change", apply);
  }, []);
  const menuEntry = menu?.path ? entries?.find((entry) => entry.path === menu.path) : undefined;
  const visibleEntries = (entries ?? []).slice(virtual.range.start, virtual.range.end);
  const activeIndex = Math.min(focusIndex, Math.max(0, (entries?.length ?? 1) - 1));
  const tabStopIndex = activeIndex >= virtual.range.start && activeIndex < virtual.range.end
    ? activeIndex
    : virtual.range.start;
  const virtualized = virtual.range.end - virtual.range.start < (entries?.length ?? 0);
  const visibleRows = Math.ceil(visibleEntries.length / Math.max(1, fileColumns));
  const visibleGridHeight = visibleRows === 0 ? 0 : visibleRows * virtual.rowHeight + Math.max(0, visibleRows - 1) * virtual.gap;
  const gridPadTop = virtualized ? virtual.range.startRow * (virtual.rowHeight + virtual.gap) : 0;
  const gridPadBottom = virtualized ? Math.max(0, virtual.range.totalHeight - gridPadTop - visibleGridHeight) : 0;

  useEffect(() => {
    if (!renaming) return;
    const input = renameInput.current;
    if (!input) return;
    input.focus();
    const range = renameSelection(renaming.name, renaming.entry_kind);
    input.setSelectionRange(range.start, range.end);
  }, [renaming]);

  useEffect(() => {
    const count = entries?.length ?? 0;
    if (count === 0) {
      setFocusIndex(0);
      return;
    }
    setFocusIndex((current) => Math.min(current, count - 1));
  }, [entries]);

  useEffect(() => {
    const index = pendingFocus.current;
    if (index === null) return;
    const node = contentRef.current?.querySelector<HTMLElement>(`[data-file-index="${index}"]`);
    if (!node) return;
    pendingFocus.current = null;
    node.focus();
  }, [entries, virtual.range.start, virtual.range.end, focusIndex]);

  return (
    <>
      <div className="toolbar">
        <div className="toolbar-lead">
          <div className="history-nav" data-history={historyTick}>
            <button type="button" className="icon-btn" aria-label="Back" title="Back" disabled={!canGoBack()} onClick={() => goBack()}>
              <ChevronLeft size={16} />
            </button>
            <button type="button" className="icon-btn" aria-label="Forward" title="Forward" disabled={!canGoForward()} onClick={() => goForward()}>
              <ChevronRight size={16} />
            </button>
          </div>
          <Crumbs
            crumbs={[{ label: "Files", path: "" }, ...crumbs.map((part, index) => ({ label: part, path: crumbs.slice(0, index + 1).join("/") }))]}
            dropTarget={dropTarget}
            onOpen={setPrefix}
            onDragOver={(event, path) => {
              if (!isInternalDrag(event) && !isOsFileDrag(event)) return;
              event.preventDefault();
              event.stopPropagation();
              setDropTarget(path);
            }}
            onDrop={(event, path) => onFolderDrop(event, path)}
          />
          {(headerSync || loadingCopy) && (
            <span className="header-sync" role="status">
              <Loader2 size={12} className="spin" />
              <span>{headerSync ?? loadingCopy}</span>
            </span>
          )}
        </div>
        <label className="search-field">
          <Search size={14} />
          <input id="search" className="search" type="search" placeholder="Search" value={query} onChange={(e) => setQuery(e.target.value)} />
          <kbd>{mod} K</kbd>
        </label>
        <button className="icon-btn" title={view === "grid" ? "List" : "Grid"} aria-label={view === "grid" ? "List" : "Grid"} onClick={() => setView(view === "grid" ? "list" : "grid")}>
          {view === "grid" ? <List size={16} /> : <LayoutGrid size={16} />}
        </button>
        <Choice
          label="Sort"
          value={sort}
          options={[
            { value: "name", label: "Name" },
            { value: "size", label: "Size" },
            { value: "updated", label: "Date" },
          ]}
          onChange={(value) => {
            if (value === "name" || value === "size" || value === "updated") setSort(value);
          }}
        />
        <Tip text={narrow && selected.length !== 1 ? "Select one item to see details." : "Details"}>
          <button
            type="button"
            className="icon-btn"
            aria-label="Details"
            aria-pressed={showPanel}
            onClick={() => {
              if (narrow && selected.length !== 1) {
                setDetails(true);
                return;
              }
              setDetails(!detailsShown(settings));
            }}
          >
            <PanelRight size={16} />
          </button>
        </Tip>
        <button className="icon-btn" title="New folder" aria-label="New folder" onClick={() => { setFolderName(""); setNaming(true); }}><FolderPlus size={16} /></button>
        <div className={uploadsBlocked ? "split paused" : "split"}>
          <button
            className="btn primary"
            disabled={uploadsBlocked}
            title={uploadsBlocked ? UPLOADS_PAUSED : "Upload"}
            onClick={() => invoke<string[]>("pick_upload").then(upload)}
          >
            Upload
          </button>
          <Tip text={uploadsBlocked ? UPLOADS_PAUSED : "Upload options"}>
            <button
              ref={uploadMenuAnchor}
              className="btn primary caret"
              aria-label="Upload options"
              aria-expanded={uploadOpen}
              onClick={() => setUploadOpen((open) => !open)}
            >
              <ChevronDown size={14} />
            </button>
          </Tip>
          {uploadOpen && (
            <AnchoredMenu anchor={uploadMenuAnchor.current} align="right" onClose={() => setUploadOpen(false)}>
              {uploadsBlocked ? (
                <>
                  <button role="menuitem" disabled>Files</button>
                  <button role="menuitem" disabled>Folder</button>
                  <p className="menu-note">Top up to upload</p>
                </>
              ) : (
                <>
                  <button role="menuitem" onClick={() => { setUploadOpen(false); invoke<string[]>("pick_upload").then(upload); }}>Files</button>
                  <button role="menuitem" onClick={() => { setUploadOpen(false); invoke<string[]>("pick_folder_upload").then(upload); }}>Folder</button>
                </>
              )}
            </AnchoredMenu>
          )}
        </div>
      </div>
      <div className={`browser${showPanel ? " details-open" : ""}${narrow ? " narrow" : ""}`}>
      <div className="pane" ref={paneRef}>
      {(gateText || activity || error) && (
        <div className="pane-status">
          {gateText && (
            <div className="banner" role="status">
              <p>{gateText}</p>
              <button className="btn" onClick={() => invoke("open_dashboard")}>Top up</button>
            </div>
          )}
          {activity && (
            <div className="banner progress" role="status">
              <Loader2 size={16} className="spin" />
              <p>{activityLabel(activity.label, activity.done, activity.total)}</p>
            </div>
          )}
          {error && (
            <div className="banner" role="alert">
              <p>{error}</p>
              <button className="btn" type="button" onClick={retryLoad}>Retry</button>
            </div>
          )}
        </div>
      )}
      <div
        ref={contentRef}
        className={dropping ? "content drop" : "content"}
        onContextMenu={(event) => { event.preventDefault(); setMenu({ x: event.clientX, y: event.clientY, path: null }); }}
        onDragOver={(event) => { if (!isOsFileDrag(event)) return; event.preventDefault(); setDropping(true); setDropTarget(readDropFolder(event.target as Element)); }}
        onDragLeave={(event) => { if (!event.currentTarget.contains(event.relatedTarget as Node)) setDropping(false); }}
        onMouseDown={(event) => {
          if (event.button !== 0) return;
          const el = event.target as HTMLElement;
          if (el.closest(".tile, .list-row, button, a, input, select, .banner, .pane-status")) return;
          marqueeDragged.current = false;
          marqueeStart.current = { x: event.clientX, y: event.clientY, active: false };
        }}
        onMouseMove={(event) => {
          const start = marqueeStart.current;
          const scroller = contentRef.current;
          if (!start || !scroller) return;
          if (!start.active && Math.hypot(event.clientX - start.x, event.clientY - start.y) < 4) return;
          start.active = true;
          marqueeDragged.current = true;
          const rect = scroller.getBoundingClientRect();
          setMarquee({
            x1: start.x - rect.left + scroller.scrollLeft,
            y1: start.y - rect.top + scroller.scrollTop,
            x2: event.clientX - rect.left + scroller.scrollLeft,
            y2: event.clientY - rect.top + scroller.scrollTop,
          });
          const box = {
            left: Math.min(start.x, event.clientX),
            top: Math.min(start.y, event.clientY),
            right: Math.max(start.x, event.clientX),
            bottom: Math.max(start.y, event.clientY),
          };
          const hits = [...scroller.querySelectorAll<HTMLElement>(".tile, .list-row")]
            .filter((node) => {
              const item = node.getBoundingClientRect();
              return rectsIntersect(box, { left: item.left, top: item.top, right: item.right, bottom: item.bottom });
            })
            .map((node) => Number(node.getAttribute("data-file-index")))
            .filter((index) => Number.isInteger(index) && index >= 0);
          setSelected(hits.map((index) => entries?.[index]?.path).filter((path): path is string => !!path));
        }}
        onMouseUp={() => {
          marqueeStart.current = null;
          setMarquee(null);
        }}
        onClick={(event) => {
          if (marqueeDragged.current) {
            marqueeDragged.current = false;
            return;
          }
          const el = event.target as HTMLElement;
          if (!el.closest(".tile, .list-row, button, a, input, select")) setSelected([]);
        }}
        onDrop={(event) => {
          if (isInternalDrag(event)) {
            event.preventDefault();
            setDropping(false);
            return;
          }
          if (!isOsFileDrag(event)) return;
          event.preventDefault();
          setDropping(false);
          setDropTarget(null);
          const hovered = readDropFolder(event.target as Element);
          takeFileDrop(osFilePaths(event), uploadFolderForDrop(hovered, prefix));
        }}
      >
        {marquee && (
          <div
            className="marquee"
            style={{
              left: Math.min(marquee.x1, marquee.x2),
              top: Math.min(marquee.y1, marquee.y2),
              width: Math.abs(marquee.x2 - marquee.x1),
              height: Math.abs(marquee.y2 - marquee.y1),
            }}
          />
        )}
        {entries?.length === 0 && !activity && !loadingCopy && !error && (
          <div className="empty">
            <div>
              {!query && <Lockup variant="mark" />}
              <h2>{query ? "No matches" : "This folder is empty"}</h2>
              <p>Drop files here, or upload a folder. Video plays from here without downloading the whole file.</p>
            </div>
          </div>
        )}
        {view === "grid" ? (
          <div
            className="grid"
            role="grid"
            aria-label="Files"
            style={virtualized ? {
              gridTemplateColumns: `repeat(${fileColumns}, minmax(0, 1fr))`,
              paddingTop: gridPadTop,
              paddingBottom: gridPadBottom,
            } : undefined}
          >
            {visibleEntries.map((entry, offset) => {
              const index = virtual.range.start + offset;
              return (
              <button key={entry.path} type="button" draggable data-file-index={index} tabIndex={index === tabStopIndex ? 0 : -1} aria-label={entry.name} className={`${selected.includes(entry.path) ? "tile selected" : "tile"}${dropTarget === entry.path ? " drop-target" : ""}`} onClick={(event) => selectAt(entry.path, event)} onDoubleClick={() => openEntry(entry)} onFocus={() => setFocusIndex(index)} onDragStart={(event) => onItemDragStart(event, entry.path)} onDragEnd={onItemDragEnd} onDragOver={(event) => { if (entry.entry_kind !== "folder" || (!isInternalDrag(event) && !isOsFileDrag(event))) return; event.preventDefault(); event.stopPropagation(); setDropTarget(entry.path); }} data-drop-folder={entry.entry_kind === "folder" ? entry.path : undefined} onDrop={(event) => { if (entry.entry_kind === "folder") onFolderDrop(event, entry.path); }} onContextMenu={(event) => { event.preventDefault(); event.stopPropagation(); setSelected((current) => current.includes(entry.path) ? current : [entry.path]); setFocusIndex(index); setMenu({ x: event.clientX, y: event.clientY, path: entry.path }); }}>
                <span className={selected.includes(entry.path) ? "tick on" : "tick"} role="checkbox" tabIndex={-1} aria-checked={selected.includes(entry.path)} aria-label={`Select ${entry.name}`} onClick={(event) => toggleCheck(entry.path, event)} onKeyDown={(event) => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); event.stopPropagation(); toggleCheck(entry.path, event as unknown as MouseEvent); } }} />
                <div className={entry.entry_kind === "folder" ? "thumb folder-mark" : "thumb"}>
                  {entry.sha256 && thumbs[entry.sha256] ? <img src={thumbs[entry.sha256]} alt="" /> : <Glyph entry={entry} />}
                  {(entry.media === "video_native" || entry.media === "video_remux") && (
                    <span className="play-badge" role="button" tabIndex={-1} aria-label="Play" onClick={(event) => { event.stopPropagation(); openEntry(entry); }} onKeyDown={(event) => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); event.stopPropagation(); openEntry(entry); } }}><Play size={16} /></span>
                  )}
                  {entry.entry_kind !== "folder" && <span className="type-badge">{typeLabel(entry)}</span>}
                </div>
                <strong title={entry.name}>{entry.name}</strong>
                {searching && <SearchPlace path={entry.path} />}
                <span className="meta">{entry.entry_kind === "folder" ? (entry.size > 0 ? formatBytes(entry.size) : "Empty") : formatBytes(entry.size)} · {formatDay(entry.updated)}</span>
              </button>
              );
            })}
          </div>
        ) : (
          <div className="list" role="grid" aria-label="Files">
            <div className="list-head"><span /><span /><span>Name</span><span>Size</span><span>Date</span></div>
            <div className="list-body" style={{ height: virtual.range.totalHeight || undefined, position: "relative" }}>
            {visibleEntries.map((entry, offset) => {
              const index = virtual.range.start + offset;
              const top = index * (virtual.rowHeight + virtual.gap);
              return (
              <button key={entry.path} type="button" draggable data-file-index={index} tabIndex={index === tabStopIndex ? 0 : -1} aria-label={entry.name} className={`${selected.includes(entry.path) ? "list-row selected" : "list-row"}${dropTarget === entry.path ? " drop-target" : ""}`} style={{ position: "absolute", top, left: 0, right: 0 }} onClick={(event) => selectAt(entry.path, event)} onDoubleClick={() => openEntry(entry)} onFocus={() => setFocusIndex(index)} onKeyDown={(event: ReactKeyboardEvent<HTMLButtonElement>) => { if (event.key === "Enter") openEntry(entry); }} onDragStart={(event) => onItemDragStart(event, entry.path)} onDragEnd={onItemDragEnd} onDragOver={(event) => { if (entry.entry_kind !== "folder" || (!isInternalDrag(event) && !isOsFileDrag(event))) return; event.preventDefault(); event.stopPropagation(); setDropTarget(entry.path); }} data-drop-folder={entry.entry_kind === "folder" ? entry.path : undefined} onDrop={(event) => { if (entry.entry_kind === "folder") onFolderDrop(event, entry.path); }} onContextMenu={(event) => { event.preventDefault(); event.stopPropagation(); setSelected((current) => current.includes(entry.path) ? current : [entry.path]); setFocusIndex(index); setMenu({ x: event.clientX, y: event.clientY, path: entry.path }); }}>
                <span className={selected.includes(entry.path) ? "tick on" : "tick"} role="checkbox" tabIndex={-1} aria-checked={selected.includes(entry.path)} aria-label={`Select ${entry.name}`} onClick={(event) => toggleCheck(entry.path, event)} onKeyDown={(event) => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); event.stopPropagation(); toggleCheck(entry.path, event as unknown as MouseEvent); } }} />
                <span className={entry.entry_kind === "folder" ? "list-thumb folder-mark" : "list-thumb"}>{entry.sha256 && thumbs[entry.sha256] ? <img src={thumbs[entry.sha256]} alt="" /> : <Glyph entry={entry} />}</span>
                <span className="list-name">
                  <strong title={entry.name}>{entry.name}</strong>
                  {searching && <SearchPlace path={entry.path} />}
                </span>
                <span className="meta">{entry.entry_kind === "folder" ? (entry.size > 0 ? formatBytes(entry.size) : "Empty") : formatBytes(entry.size)}</span>
                <span className="meta when">{formatWhen(entry.updated)}</span>
              </button>
              );
            })}
            </div>
          </div>
        )}
        {dropping && (
          <div className="drop-overlay" role="status">
            <strong>Drop to upload</strong>
            <p>Files are added to {(dropTarget ?? prefix) || "Files"}.</p>
          </div>
        )}
      </div>
      {selected.length > 0 && (
        <div className={`selection-bar${narrow ? " compact" : ""}`} role="toolbar" aria-label="Selection">
          <span>{selected.length} selected</span>
          <button className="btn" aria-label="Download" onClick={() => download(selected)}><Download size={14} /><span className="bar-label">Download</span></button>
          <button className="btn" aria-label="Move" onClick={() => { setDestPath(""); setMoving(true); }}><FolderInput size={14} /><span className="bar-label">Move</span></button>
          <button className="btn danger" aria-label="Move to Trash" onClick={() => trash(selected)}><Trash2 size={14} /><span className="bar-label">Move to Trash</span></button>
          <Tip text="Clear selection">
            <button type="button" className="icon-btn" aria-label="Clear selection" onClick={() => setSelected([])}><X size={14} /></button>
          </Tip>
        </div>
      )}
      <Queue jobs={jobs} onAction={(id, action) => invoke("transfer_action", { id, action }).then(() => transfers().then(setJobs))} />
      </div>
      {showPanel && (
        <aside className="inspector ready" id="inspector" aria-label="Details">
          <div className="inspector-head">
            <Tip text="Close">
            <button type="button" className="icon-btn" aria-label="Close details" onClick={() => setDetails(false)}>
              <X size={16} />
            </button>
            </Tip>
          </div>
          {selected.length === 0 && <p className="lede">Select a file to see details.</p>}
          {selected.length > 1 && (
            <>
              <h2>{selected.length} items selected</h2>
              <p className="lede">{formatBytes(pickedBytes)}</p>
              <p className="lede">{selectionSummary(pickedFiles, pickedFolders)}</p>
            </>
          )}
          {selectedEntry && (
            <>
          <div className={selectedEntry.entry_kind === "folder" ? "inspector-preview folder-mark" : "inspector-preview"}>
            {selectedEntry.sha256 && thumbs[selectedEntry.sha256] ? <img src={thumbs[selectedEntry.sha256]} alt="" /> : <Glyph entry={selectedEntry} />}
          </div>
          <h2 title={selectedEntry.name}>{selectedEntry.name}</h2>
          <dl>
            <dt>Size</dt><dd>{selectedEntry.entry_kind === "folder" ? (selectedEntry.size > 0 ? formatBytes(selectedEntry.size) : "Empty") : formatBytes(selectedEntry.size)}</dd>
            <dt>Type</dt><dd>{typeLabel(selectedEntry)}</dd>
            <dt>Modified</dt><dd>{formatRelative(selectedEntry.updated)} · {formatWhen(selectedEntry.updated)}</dd>
          </dl>
          {selectedEntry.entry_kind === "folder" && <p className="legal">Includes everything inside this folder.</p>}
          <div className="inspector-actions">
            <button type="button" className="btn" onClick={() => beginRename(selectedEntry)}>Rename</button>
          </div>
          {selectedEntry.entry_kind === "file" && (
            <Versions
              path={selectedEntry.path}
              current={selectedEntry}
              thumbs={thumbs}
              onRestored={async () => { await load(); }}
              onError={(message) => onNotice(message)}
            />
          )}
            </>
          )}
        </aside>
      )}
      </div>
      {viewer !== null && (
        <Viewer
          items={mediaItems}
          index={viewer}
          onIndex={setViewer}
          onClose={() => setViewer(null)}
          open={openMedia}
        />
      )}
      {menu && (
        <ContextMenu x={menu.x} y={menu.y} onClose={() => setMenu(null)}>
          {!menu.path && selected.length === 0 && <button role="menuitem" onClick={() => { setMenu(null); setFolderName(""); setNaming(true); }}>New folder</button>}
          {menuEntry?.entry_kind === "file" && (
            <button role="menuitem" onClick={() => { setSelected([menuEntry.path]); setDetails(true); setMenu(null); }}>Details</button>
          )}
          {menuEntry && menuPaths.length === 1 && (
            <button role="menuitem" onClick={() => beginRename(menuEntry)}>Rename</button>
          )}
          {menu.path && <button role="menuitem" onClick={() => download(menuPaths)}>Download</button>}
          {menu.path && <button role="menuitem" onClick={() => { setDestPath(""); setMoving(true); setMenu(null); }}>Move</button>}
          {menu.path && <button role="menuitem" onClick={() => trash(menuPaths)}>Move to Trash</button>}
        </ContextMenu>
      )}
      {collision && (
        <Overlay labelledBy="move-collision-title" onClose={() => setCollision(null)}>
          <div className="prompt">
            <h2 id="move-collision-title">{collisionTitle(collision.conflicts)}</h2>
            <p className="lede">{collisionBody(collision.conflicts, collision.dest)}</p>
            <div className="actions">
              <button className="btn primary" onClick={() => void finishMove(collision.paths, collision.dest, "replace")}>Replace</button>
              <button className="btn" onClick={() => void finishMove(collision.paths, collision.dest, "keep_both")}>Keep both</button>
              <button className="btn" autoFocus onClick={() => setCollision(null)}>Cancel</button>
            </div>
          </div>
        </Overlay>
      )}
      {moving && (
        <Overlay label="Move" onClose={() => setMoving(false)}>
          <form className="prompt" onSubmit={(event) => { event.preventDefault(); void moveTo(selected, destPath.trim()); }}>
            <h2>Move</h2>
            <p className="lede">Pick a folder, or leave the box empty for the top level.</p>
            <label htmlFor="move-dest">Destination folder</label>
            <input id="move-dest" type="text" autoFocus value={destPath} onChange={(event) => setDestPath(event.target.value)} placeholder="Type a folder, or pick one" />
            <div className="folder-picks" role="listbox" aria-label="Folders">
              <button type="button" className={destPath === "" ? "picked" : undefined} onClick={() => setDestPath("")}>Files</button>
              {moveFolders.map((folder) => (
                <button type="button" key={folder} className={destPath === folder ? "picked" : undefined} onClick={() => setDestPath(folder)}>{folder}</button>
              ))}
            </div>
            <div className="actions">
              <button className="btn primary">Move</button>
              <button type="button" className="btn" onClick={() => setMoving(false)}>Cancel</button>
            </div>
          </form>
        </Overlay>
      )}
      {renaming && (
        <Overlay label="Rename" onClose={() => { if (!renameBusy) setRenaming(null); }}>
          <form className="prompt" onSubmit={(event) => void submitRename(event)}>
            <h2>Rename</h2>
            <p className="lede">Choose a new name for this {renaming.entry_kind === "folder" ? "folder" : "file"}.</p>
            <label htmlFor="rename-name">Name</label>
            <input
              ref={renameInput}
              id="rename-name"
              type="text"
              value={renameName}
              disabled={renameBusy}
              onChange={(event) => setRenameName(event.target.value)}
            />
            <div className="actions">
              <button className="btn primary" disabled={renameBusy || !renameName.trim()}>{renameBusy ? "Saving…" : "Rename"}</button>
              <button type="button" className="btn" disabled={renameBusy} onClick={() => setRenaming(null)}>Cancel</button>
            </div>
          </form>
        </Overlay>
      )}
      {naming && (
        <Overlay label="New folder" onClose={() => setNaming(false)}>
          <form className="prompt" onSubmit={createFolder}>
            <h2>New folder</h2>
            <p className="lede">Creates an empty folder in the folder you are viewing.</p>
            <label htmlFor="folder-name">Name</label>
            <input id="folder-name" type="text" autoFocus value={folderName} onChange={(event) => setFolderName(event.target.value)} />
            <div className="actions">
              <button className="btn primary" disabled={!folderName.trim()}>Create</button>
              <button type="button" className="btn" onClick={() => setNaming(false)}>Cancel</button>
            </div>
          </form>
        </Overlay>
      )}
    </>
  );
}

function fileAreaFocused(): boolean {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || active === document.body) return true;
  return Boolean(active.closest(".content, .tile, .list-row, .grid, .list"));
}

function SearchPlace({ path }: { path: string }) {
  const label = parentFolderLabel(path);
  return <span className="place" title={label}>{label}</span>;
}

function selectionSummary(files: number, folders: number): string {
  const parts: string[] = [];
  if (files === 1) parts.push("1 file");
  else if (files > 1) parts.push(`${files} files`);
  if (folders === 1) parts.push("1 folder");
  else if (folders > 1) parts.push(`${folders} folders`);
  return parts.join(", ");
}

function typeLabel(entry: Entry): string {
  if (entry.entry_kind === "folder") return "Folder";
  if (entry.media === "image") return "Image";
  if (entry.media === "video_native" || entry.media === "video_remux") return "Video";
  const ext = entry.name.includes(".") ? entry.name.split(".").pop() : "";
  return ext ? ext.toUpperCase() : "File";
}

function Glyph({ entry }: { entry: Entry }) {
  if (entry.entry_kind === "folder") return <FolderGlyph />;
  if (entry.media === "image") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <path d="M5 4.5h14A1.5 1.5 0 0 1 20.5 6v12a1.5 1.5 0 0 1-1.5 1.5H5A1.5 1.5 0 0 1 3.5 18V6A1.5 1.5 0 0 1 5 4.5Zm3.2 4.1a1.6 1.6 0 1 0 0-3.2 1.6 1.6 0 0 0 0 3.2ZM5.2 17.2h13.6l-4.3-5.4-2.6 3.1-1.8-1.8-4.9 4.1Z" />
      </svg>
    );
  }
  if (entry.media === "video_native" || entry.media === "video_remux") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <path d="M4 6.5A2.5 2.5 0 0 1 6.5 4h7A2.5 2.5 0 0 1 16 6.5v11A2.5 2.5 0 0 1 13.5 20h-7A2.5 2.5 0 0 1 4 17.5v-11Zm12.2 2.1 3.1-1.6c.5-.2 1.2.1 1.2.7v8.6c0 .6-.7.9-1.2.7l-3.1-1.6v-6.8Z" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M7 3.5h7.2L20 9.2V19a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 6 19V5A1.5 1.5 0 0 1 7.5 3.5H7Zm6.5 1.2V9H18" />
    </svg>
  );
}

function Versions({ path, current, thumbs, onRestored, onError }: {
  path: string;
  current: Entry | null;
  thumbs: Record<string, string>;
  onRestored: () => void;
  onError: (message: string) => void;
}) {
  const [rows, setRows] = useState<Version[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  useEffect(() => {
    versions(path).then((next) => {
      setRows(next);
      const visual = current && (current.media === "image" || current.media === "video_native" || current.media === "video_remux");
      if (!visual) return;
      invoke<Array<{ sha256: string; url: string | null }>>("ensure_thumbs", {
        items: next.map((row) => ({
          sha256: row.sha256,
          objectId: row.object_id,
          logicalPath: row.logical_path,
          media: current.media,
        })),
      }).catch(() => undefined);
    }).catch((err) => setLoadError(shown(err)));
  }, [path, current]);

  async function restore(objectId: string) {
    setBusy(objectId);
    try {
      await invoke("restore_version", { objectId });
      onRestored();
    } catch (err) {
      onError(shown(err));
    } finally {
      setBusy(null);
    }
  }

  return (
    <section className="versions embedded" aria-label={`Version history of ${path}`}>
        <h3>Version history</h3>
        <p className="lede">Earlier copies of this file, kept when you upload it again. Restore makes one the current copy.</p>
        {loadError && <p className="error">{loadError}</p>}
        {rows === null && !loadError && <p>Loading versions…</p>}
        {rows?.length === 0 && <p className="history-empty">No earlier versions of this file. Uploading it again keeps this copy.</p>}
        <ol className="version-list">
          {rows?.map((row, index) => (
            <li key={row.object_id}>
              {thumbs[row.sha256] ? <img className="version-preview" src={thumbs[row.sha256]} alt="" /> : null}
              <div>
                <strong>Version {index + 1}</strong>
                <span className="meta">{formatRelative(row.remote_updated)} · {formatWhen(row.remote_updated)} · {formatBytes(row.size)}</span>
              </div>
              <button className="btn" disabled={busy !== null} onClick={() => restore(row.object_id)}>{busy === row.object_id ? "Restoring…" : "Restore"}</button>
            </li>
          ))}
          {current && (
            <li className="current">
              <div>
                <strong>Current</strong>
                <span className="meta">{formatRelative(current.updated)} · {formatWhen(current.updated)} · {formatBytes(current.size)}</span>
              </div>
            </li>
          )}
        </ol>
    </section>
  );
}
