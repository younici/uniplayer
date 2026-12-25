import { STUDIO_ICONS } from "./studio-icons";

export type IconName = keyof typeof STUDIO_ICONS;

/** Crisp 24×24 geometric Studio icon with consistent 1.6px strokes and round caps. */
export default function Icon({ name, size = 20, filled = false, className = "" }: { name: IconName; size?: number; filled?: boolean; className?: string }) {
  const icon: { fill?: string; stroke?: string } = STUDIO_ICONS[name];
  return (
    <svg viewBox="0 0 24 24" width={size} height={size} aria-hidden="true" focusable="false" className={className} style={{ overflow: "visible" }}>
      {icon.fill && <path d={icon.fill} fill="currentColor" stroke="none" />}
      {icon.stroke && <path d={icon.stroke} fill={filled ? "currentColor" : "none"} stroke="currentColor" strokeWidth={1.6} strokeLinecap="round" strokeLinejoin="round" />}
    </svg>
  );
}
