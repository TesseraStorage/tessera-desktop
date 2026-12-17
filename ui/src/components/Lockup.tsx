import horizontalDark from "../brand/tessera-horizontal-on-dark.svg";
import horizontalLight from "../brand/tessera-horizontal-on-light.svg";
import markDark from "../brand/tessera-mark-on-dark.svg";
import markLight from "../brand/tessera-mark-on-light.svg";

export function Lockup({ variant = "horizontal" }: { variant?: "horizontal" | "mark" }) {
  const light = variant === "mark" ? markLight : horizontalLight;
  const dark = variant === "mark" ? markDark : horizontalDark;
  return (
    <span className={`brand ${variant}`} role="img" aria-label="Tessera">
      <img className="for-light" src={light} alt="" />
      <img className="for-dark" src={dark} alt="" />
    </span>
  );
}
