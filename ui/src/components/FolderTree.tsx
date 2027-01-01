import { useEffect, useState, type DragEvent } from "react";
import { ChevronRight } from "lucide-react";
import { invoke } from "../api";
import {
  draggedPaths,
  endInternalDrag,
  INTERNAL_DRAG,
  internalDragActive,
  pathsToMove,
  readDragPaths,
  requestMove,
} from "../drag";
import { ancestorFolders, buildFolderTree, type FolderNode } from "../folders";
import { readDropFolder } from "../drop";
import {
  readFilesTreeExpanded,
  readFilesTreeOpen,
  saveFilesTreeExpanded,
  saveFilesTreeOpen,
} from "../filesTreePrefs";
import { currentFolder, openFolder, watchFolder, watchLibrary } from "../library";
import { FolderGlyph } from "./FolderGlyph";

type View = "files" | "drive" | "sync" | "trash" | "account" | "settings";

function dragPaths(event: DragEvent): string[] {
  const fromEvent = readDragPaths(event.dataTransfer.getData(INTERNAL_DRAG));
  return fromEvent.length > 0 ? fromEvent : draggedPaths();
}

function acceptsDrop(dest: string): boolean {
  if (!internalDragActive()) return false;
  return pathsToMove(draggedPaths(), dest).length > 0;
}

function initialOpen(): boolean {
  const saved = readFilesTreeOpen();
  if (saved !== null) return saved;
  if (currentFolder()) return true;
  return readFilesTreeOpen() === true;
}

export function FolderTree({ view, onView }: { view: View; onView: (next: View) => void }) {
  const [open, setOpen] = useState(initialOpen);
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set([...readFilesTreeExpanded(), ...ancestorFolders(currentFolder())]),
  );
  const [prefix, setPrefix] = useState(currentFolder);
  const [roots, setRoots] = useState<FolderNode[]>([]);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const hasFolders = roots.length > 0;

  useEffect(() => watchFolder(() => {
    const next = currentFolder();
    setPrefix(next);
    if (next) setOpen(true);
    else {
      const saved = readFilesTreeOpen();
      setOpen(saved === true);
    }
    setExpanded((current) => {
      const extra = ancestorFolders(next);
      if (extra.every((path) => current.has(path))) return current;
      const merged = new Set(current);
      for (const path of extra) merged.add(path);
      saveFilesTreeExpanded(merged);
      return merged;
    });
  }), []);

  useEffect(() => {
    let cancel = false;
    let ticket = 0;
    const load = () => {
      const mine = ++ticket;
      invoke<string[]>("folder_paths")
        .then((paths) => {
          if (!cancel && mine === ticket) setRoots(buildFolderTree(paths ?? []));
        })
        .catch(() => undefined);
    };
    load();
    const stop = watchLibrary(load);
    return () => {
      cancel = true;
      stop();
    };
  }, []);

  useEffect(() => {
    const clear = () => setDropTarget(null);
    window.addEventListener("dragend", clear);
    return () => window.removeEventListener("dragend", clear);
  }, []);

  function showFolder(path: string) {
    openFolder(path);
    onView("files");
  }

  function toggleTree() {
    setOpen((value) => {
      const next = !value;
      saveFilesTreeOpen(next);
      return next;
    });
  }

  function toggle(path: string) {
    setExpanded((current) => {
      const next = new Set(current);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      saveFilesTreeExpanded(next);
      return next;
    });
  }

  function onDragOver(event: DragEvent, dest: string) {
    if (!acceptsDrop(dest)) {
      setDropTarget(null);
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    event.dataTransfer.dropEffect = "move";
    setDropTarget(dest);
  }

  function leftRow(event: DragEvent, dest: string) {
    const next = event.relatedTarget;
    if (next instanceof Node && event.currentTarget.contains(next)) return;
    setDropTarget((current) => (current === dest ? null : current));
  }

  function onDrop(event: DragEvent, dest: string) {
    const types = Array.from(event.dataTransfer.types);
    if (!internalDragActive() && !types.includes(INTERNAL_DRAG)) return;
    event.preventDefault();
    event.stopPropagation();
    const paths = dragPaths(event);
    setDropTarget(null);
    endInternalDrag();
    requestMove(paths, dest);
  }

  const atRoot = view === "files" && prefix === "";

  function renderNode(node: FolderNode, depth: number) {
    const hasChildren = node.children.length > 0;
    const isOpen = expanded.has(node.path);
    const active = view === "files" && prefix === node.path;
    return (
      <div key={node.path}>
        <div
          className={`tree-row${active ? " active" : ""}${dropTarget === node.path ? " drop-target" : ""}`}
          style={{ paddingLeft: depth * 16 }}
          data-drop-folder={node.path}
          onDragOver={(event) => onDragOver(event, node.path)}
          onDragLeave={(event) => leftRow(event, node.path)}
          onDrop={(event) => onDrop(event, node.path)}
        >
          <span className="tree-chevron" aria-hidden={hasChildren ? undefined : true}>
            {hasChildren ? (
              <button
                type="button"
                className="tree-disclosure"
                aria-expanded={isOpen}
                aria-label={isOpen ? "Hide nested folders" : "Show nested folders"}
                title={isOpen ? `Hide folders inside ${node.name}` : `Show folders inside ${node.name}`}
                onClick={() => toggle(node.path)}
              >
                <ChevronRight size={12} strokeWidth={2.5} />
              </button>
            ) : null}
          </span>
          <button
            type="button"
            role="treeitem"
            aria-current={active ? "page" : undefined}
            aria-expanded={hasChildren ? isOpen : undefined}
            className="tree-item"
            title={node.name}
            onClick={() => showFolder(node.path)}
          >
            <FolderGlyph />
            <span className="tree-name">{node.name}</span>
          </button>
        </div>
        {hasChildren && isOpen && node.children.map((child) => renderNode(child, depth + 1))}
      </div>
    );
  }

  return (
    <>
      <div
        className={`tree-row nav-files${atRoot ? " current" : ""}${dropTarget === "" ? " drop-target" : ""}`}
        data-drop-folder=""
        onDragOver={(event) => onDragOver(event, "")}
        onDragLeave={(event) => leftRow(event, "")}
        onDrop={(event) => onDrop(event, "")}
      >
        <button
          type="button"
          className="nav-item tree-item"
          aria-current={atRoot ? "page" : undefined}
          onClick={() => showFolder("")}
        >
          <FolderGlyph />
          <span className="tree-name">Files</span>
        </button>
        {hasFolders ? (
          <button
            type="button"
            className="tree-disclosure"
            aria-expanded={open}
            aria-label={open ? "Hide folders" : "Show folders"}
            onClick={toggleTree}
          >
            <ChevronRight size={12} strokeWidth={2.5} />
          </button>
        ) : null}
      </div>
      {hasFolders && open && (
        <div
          className="folder-tree"
          role="tree"
          aria-label="Folders"
          onDragOver={(event) => {
            const dest = readDropFolder(event.target as Element);
            if (dest === null) setDropTarget(null);
          }}
        >
          {roots.map((node) => renderNode(node, 1))}
        </div>
      )}
    </>
  );
}
