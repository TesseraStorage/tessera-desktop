import { useRef, useState } from "react";
import { ChevronDown } from "lucide-react";
import { AnchoredMenu } from "./AnchoredMenu";

/** A menu that looks like the rest of the window, instead of a system dropdown. */
export function Choice({
  id,
  label,
  value,
  options,
  onChange,
}: {
  id?: string;
  label: string;
  value: string;
  options: { value: string; label: string }[];
  onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLButtonElement>(null);
  const current = options.find((option) => option.value === value)?.label ?? value;
  return (
    <>
      <button
        id={id}
        ref={anchor}
        type="button"
        className="choice"
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        <span>{current}</span>
        <ChevronDown size={14} aria-hidden="true" />
      </button>
      {open && (
        <AnchoredMenu anchor={anchor.current} onClose={() => setOpen(false)}>
          {options.map((option) => (
            <button
              key={option.value}
              type="button"
              role="menuitem"
              onClick={() => {
                onChange(option.value);
                setOpen(false);
              }}
            >
              {option.label}
            </button>
          ))}
        </AnchoredMenu>
      )}
    </>
  );
}
