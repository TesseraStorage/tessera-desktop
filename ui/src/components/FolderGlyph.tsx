/** A folder mark, drawn as a folder rather than a file in a box. */
export function FolderGlyph() {
  return (
    <svg className="folder-glyph" viewBox="0 0 32 28" aria-hidden="true">
      <path className="folder-back" d="M3 10.2h26v12.4A2.6 2.6 0 0 1 26.4 25.2H5.6A2.6 2.6 0 0 1 3 22.6V10.2Z" />
      <path className="folder-tab" d="M3 8.4A2.4 2.4 0 0 1 5.4 6h6.6l2.2 2.3h12.4A2.4 2.4 0 0 1 29 10.7v1.1H3V8.4Z" />
      <path className="folder-front" d="M3 12.2h26v10.4A2.6 2.6 0 0 1 26.4 25.2H5.6A2.6 2.6 0 0 1 3 22.6V12.2Z" />
    </svg>
  );
}
